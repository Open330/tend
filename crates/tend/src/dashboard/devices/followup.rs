//! Follow-ups: an `operate` device sends more work to one existing agent
//! session (`POST /api/device/followup`, `GET /api/device/followup/{id}`).
//!
//! Off unless `[dashboard] allow_session_followup = true`. Nothing here types
//! into a pane. A follow-up is handed to the target host's collaboration
//! mailbox as an operator-console message pinned to that exact session
//! (`session:<id>`, [`crate::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY`]):
//! the host's own waker delivers it when that session is idle, with the
//! idle gate, protected-pane rules and composer checks every operator
//! message gets. It never follows a pane to a new session.
//!
//! # States
//!
//! - `accepted`: stored, not yet delivered. `phase` says why:
//!   `queued_until_idle` (the session is working or waiting on a choice),
//!   `host_unreachable` (the host is offline), or `handed_off` (it is in the
//!   session's mailbox on its host, which delivers it at the next idle
//!   turn). Tend hands it off only once it sees the session idle.
//! - `delivered`: the host delivered it to that session (`delivered_at`).
//! - `failed`, with `reason`: `session_ended`, `session_replaced` (the pane
//!   now runs another session, named in `handoff`), `expired` (not handed
//!   off within [`TTL`]), `host_unsupported`, `host_refused`, `revoked` (the
//!   device lost `operate`, or follow-ups were turned off, before hand-off),
//!   `undeliverable` (the host's mailbox closed it unread) or
//!   `audit_unavailable`. A failed follow-up was delivered to nobody else;
//!   `handoff` says how to continue.
//!
//! The text is kept (in the owner-only device store) only until it is
//! handed off; the audit names its size, never the text.
use super::{storage::Storage, Device, DeviceAuth, Devices, Scope};
use crate::collaboration::{NewRequest, RequestKind, RequestStatus, WorkMode};
use crate::dashboard::server::AppState;
use crate::fleet::{FleetHostSnapshot, FleetHostState, FleetOperation, HostAccessMode};
use crate::topology::PaneKey;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    Extension,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

/// Longest follow-up text, in bytes, after cleaning.
pub(in crate::dashboard) const MAX_TEXT_BYTES: usize = 8 * 1024;
/// How long Tend holds a follow-up it has not handed off.
pub(in crate::dashboard) const TTL: i64 = 6 * 3600;
/// How long a settled follow-up is kept for `get_followup` and retries.
const SETTLED_KEPT: i64 = 7 * 24 * 3600;
/// Follow-ups a device may send per hour.
const MAX_PER_HOUR: usize = 30;
/// Follow-ups a device may have accepted and not yet settled.
const MAX_PENDING: usize = 10;
const SEND_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a send waits to see an idle session take its follow-up.
const DELIVERY_WAIT: Duration = Duration::from_secs(3);
/// How often queued follow-ups are looked at.
const TICK: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum FollowupState {
    Accepted,
    Delivered,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum Phase {
    QueuedUntilIdle,
    HostUnreachable,
    HandedOff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum Reason {
    SessionEnded,
    SessionReplaced,
    Expired,
    HostUnsupported,
    HostRefused,
    Revoked,
    Undeliverable,
    AuditUnavailable,
}

/// One follow-up. `Debug` leaves the text out.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::dashboard) struct Followup {
    /// A UUID minted here; also the host mailbox request's `dispatch_id`,
    /// so a hand-off retried after a lost answer is one request there.
    pub id: String,
    pub device: String,
    /// The device's idempotency key (a UUID, lower case).
    pub key: String,
    /// SHA-256 of host, session and text: the same key with another
    /// request is a conflict.
    pub fingerprint: String,
    pub host: String,
    pub session_id: String,
    /// The session's pane when it was accepted, to tell a replacement.
    #[serde(default)]
    pub pane: Option<String>,
    /// The session's folder, for the handoff guidance.
    #[serde(default)]
    pub project: Option<String>,
    pub state: FollowupState,
    #[serde(default)]
    pub phase: Option<Phase>,
    #[serde(default)]
    pub reason: Option<Reason>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub replacement_session_id: Option<String>,
    /// The pane the hand-off went through, to read the host request back.
    #[serde(default)]
    pub pane_key: Option<PaneKey>,
    /// The cleaned text, held only until it is handed off.
    #[serde(default)]
    pub text: Option<String>,
    pub text_bytes: usize,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub delivered_at: Option<i64>,
    pub expires_at: i64,
}

impl std::fmt::Debug for Followup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Followup")
            .field("id", &self.id)
            .field("device", &self.device)
            .field("host", &self.host)
            .field("session_id", &self.session_id)
            .field("state", &self.state)
            .field("phase", &self.phase)
            .field("reason", &self.reason)
            .field("text_bytes", &self.text_bytes)
            .finish_non_exhaustive()
    }
}

impl Followup {
    /// The host mailbox request this follow-up is (or will be).
    fn request_id(&self) -> String {
        format!("dispatch-{}", self.id)
    }

    fn settled(&self) -> bool {
        self.state != FollowupState::Accepted
    }

    fn handed_off(&self) -> bool {
        self.phase == Some(Phase::HandedOff)
    }

    fn fail(&mut self, reason: Reason, detail: impl Into<String>) {
        self.state = FollowupState::Failed;
        self.phase = None;
        self.reason = Some(reason);
        self.detail = Some(detail.into());
        self.text = None;
    }
}

/// What reserving a follow-up gave.
#[derive(Debug)]
pub(in crate::dashboard) enum Reserved {
    New(Followup),
    /// This key already has a follow-up for the same request.
    Replay(Followup),
    /// This key already has a follow-up for another request.
    Conflict,
    RateLimited,
}

fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// The stored follow-ups at open; rows whose device is gone (removed by an
/// older tendd) are deleted now.
pub(super) fn load(storage: &Storage, devices: &[Device]) -> std::io::Result<Vec<Followup>> {
    let (kept, orphans): (Vec<_>, Vec<_>) = storage
        .followups()?
        .into_iter()
        .partition(|f| devices.iter().any(|device| device.id == f.device));
    if !orphans.is_empty() {
        let ids: Vec<String> = orphans.into_iter().map(|f| f.id).collect();
        storage.remove_followups(&ids)?;
    }
    Ok(kept)
}

impl Devices {
    pub(super) fn followup_list(&self) -> std::sync::MutexGuard<'_, Vec<Followup>> {
        self.followups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Store a new follow-up before anything is sent, durably. The same key
    /// and fingerprint replay the first one; nothing is sent twice.
    pub(in crate::dashboard) fn reserve_followup(
        &self,
        followup: Followup,
    ) -> std::io::Result<Reserved> {
        let _transition = self.transition();
        let at = now_unix();
        if !self
            .registry()
            .devices
            .iter()
            .any(|d| d.id == followup.device)
        {
            return Ok(Reserved::Conflict);
        }
        let pruned: Vec<String> = {
            let mut list = self.followup_list();
            let (old, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *list)
                .into_iter()
                .partition(|f| f.settled() && at - f.updated_at >= SETTLED_KEPT);
            *list = kept;
            if let Some(found) = list
                .iter()
                .find(|f| f.device == followup.device && f.key == followup.key)
            {
                return Ok(if found.fingerprint == followup.fingerprint {
                    Reserved::Replay(found.clone())
                } else {
                    Reserved::Conflict
                });
            }
            let mine: Vec<_> = list
                .iter()
                .filter(|f| f.device == followup.device)
                .collect();
            if mine.iter().filter(|f| at - f.created_at < 3600).count() >= MAX_PER_HOUR
                || (followup.state == FollowupState::Accepted
                    && mine.iter().filter(|f| !f.settled()).count() >= MAX_PENDING)
            {
                return Ok(Reserved::RateLimited);
            }
            old.into_iter().map(|f| f.id).collect()
        };
        if let Some(storage) = self.storage()? {
            if !pruned.is_empty() {
                let _ = storage.remove_followups(&pruned);
            }
            storage.put_followup(&followup)?;
        }
        self.followup_list().push(followup.clone());
        Ok(Reserved::New(followup))
    }

    pub(in crate::dashboard) fn find_followup(&self, device: &str, key: &str) -> Option<Followup> {
        self.followup_list()
            .iter()
            .find(|f| f.device == device && f.key == key)
            .cloned()
    }

    pub(in crate::dashboard) fn followup(&self, id: &str) -> Option<Followup> {
        self.followup_list().iter().find(|f| f.id == id).cloned()
    }

    /// Record a follow-up as it is now. One whose device was removed
    /// meanwhile stays removed. A store that cannot be written keeps its
    /// last durable state (a hand-off is idempotent on the host).
    fn put_followup(&self, followup: &Followup) {
        let _transition = self.transition();
        let mut list = self.followup_list();
        let Some(slot) = list.iter_mut().find(|f| f.id == followup.id) else {
            return;
        };
        if let Ok(Some(storage)) = self.storage() {
            if let Err(error) = storage.put_followup(followup) {
                tracing::warn!(%error, followup = %followup.id, "could not record a follow-up");
            }
        }
        *slot = followup.clone();
    }

    /// Follow-ups still to deliver.
    fn open_followups(&self) -> Vec<Followup> {
        self.followup_list()
            .iter()
            .filter(|f| !f.settled())
            .cloned()
            .collect()
    }

    /// Take the right to advance this follow-up; `false` while another
    /// task holds it.
    fn begin_followup(&self, id: &str) -> bool {
        self.followups_busy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.to_owned())
    }

    fn end_followup(&self, id: &str) {
        self.followups_busy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn age_followups(&self, seconds: i64) {
        for followup in self.followup_list().iter_mut() {
            followup.created_at -= seconds;
            followup.expires_at -= seconds;
            followup.updated_at -= seconds;
        }
    }
}

/// Releases a follow-up's busy mark.
struct Busy<'a>(&'a Devices, String);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.end_followup(&self.1);
    }
}

fn busy<'a>(devices: &'a Devices, id: &str) -> Option<Busy<'a>> {
    devices
        .begin_followup(id)
        .then(|| Busy(devices, id.to_owned()))
}

// ---------------------------------------------------------------------------
// Text.

/// The text as it may reach a terminal: escape sequences removed, every
/// other control character removed except newline and tab, carriage returns
/// as newlines, bidirectional overrides removed, trimmed. `Err` when nothing
/// is left or it is longer than [`MAX_TEXT_BYTES`].
pub(in crate::dashboard) fn clean_text(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => skip_escape(&mut chars),
            // A C1 CSI or OSC introducer starts a sequence too.
            '\u{9b}' => skip_until_final(&mut chars),
            '\u{9d}' => skip_string(&mut chars),
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let cleaned = out.trim();
    if cleaned.is_empty() {
        return Err("text is empty".into());
    }
    if cleaned.len() > MAX_TEXT_BYTES {
        return Err(format!("text must be at most {MAX_TEXT_BYTES} bytes"));
    }
    Ok(cleaned.to_owned())
}

fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => skip_until_final(chars),
        Some(']' | 'P' | 'X' | '^' | '_') => skip_string(chars),
        _ => {}
    }
}

/// A CSI sequence's parameters and its final byte.
fn skip_until_final(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for c in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            break;
        }
    }
}

/// An OSC (or DCS, …) string up to BEL or ST.
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        match c {
            '\u{7}' | '\u{9c}' => break,
            '\u{1b}' if chars.peek() == Some(&'\\') => {
                chars.next();
                break;
            }
            _ => {}
        }
    }
}

fn fingerprint(host: &str, session: &str, text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [host, session, text] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().iter().fold(String::new(), |mut out, byte| {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
        out
    })
}

// ---------------------------------------------------------------------------
// Where the session is.

/// The named session on the named host, as the snapshot shows it.
enum Located {
    NoHost,
    /// A host neither local nor in control mode: no Fleet command reaches it.
    NotControl,
    /// The host is unreachable and Tend knows nothing about its sessions.
    Unknown,
    Live(Live),
    Gone {
        reason: Reason,
        replacement: Option<String>,
        project: Option<String>,
        pane: Option<String>,
    },
}

struct Live {
    reachable: bool,
    /// The host honours a session-pinned send.
    pinned: bool,
    idle: bool,
    pane: String,
    project: Option<String>,
    /// The pane to send through, when the snapshot can tell it apart.
    key: Option<PaneKey>,
}

fn locate(
    snapshot: &crate::fleet::FleetSnapshot,
    alias: &str,
    session: &str,
    known_pane: Option<&str>,
) -> Located {
    let Some(host) = snapshot.hosts.iter().find(|host| host.alias == alias) else {
        return Located::NoHost;
    };
    if !host.local && host.mode != HostAccessMode::Control {
        return Located::NotControl;
    }
    let reachable = host.local || host.state == FleetHostState::Online;
    let Some(remote) = &host.remote else {
        return if reachable {
            gone(Reason::SessionEnded, None, None, known_pane)
        } else {
            Located::Unknown
        };
    };
    let live =
        |agent: &&crate::Agent| agent.state != crate::AgentState::Stopped && agent.pane.is_some();
    if let Some(agent) = remote
        .agents
        .iter()
        .filter(live)
        .find(|agent| !session.is_empty() && agent.session_id == session)
    {
        let pane = agent.pane.clone().unwrap_or_default();
        let key = super::operate::agent_pane(&remote.panes, &pane, agent.tmux_socket.as_deref())
            .and_then(|info| {
                crate::backend::pane_id_host_kind(&info.pane_id)
                    .map(|kind| PaneKey::from_pane(kind, info))
            });
        return Located::Live(Live {
            reachable,
            pinned: host_pins_sessions(host),
            idle: agent.state == crate::AgentState::Idle,
            pane,
            project: agent.cwd.clone(),
            key,
        });
    }
    // Gone: replaced when its pane now runs another session.
    let row = remote
        .agents
        .iter()
        .find(|agent| !session.is_empty() && agent.session_id == session);
    let pane = row.and_then(|row| row.pane.as_deref()).or(known_pane);
    let project = row.and_then(|row| row.cwd.clone());
    let successor = pane.and_then(|pane| {
        remote
            .agents
            .iter()
            .filter(live)
            .find(|agent| agent.pane.as_deref() == Some(pane) && agent.session_id != session)
    });
    match successor {
        Some(next) => gone(
            Reason::SessionReplaced,
            Some(next.session_id.clone()),
            project,
            pane,
        ),
        None => gone(Reason::SessionEnded, None, project, pane),
    }
}

fn gone(
    reason: Reason,
    replacement: Option<String>,
    project: Option<String>,
    pane: Option<&str>,
) -> Located {
    Located::Gone {
        reason,
        replacement,
        project,
        pane: pane.map(str::to_owned),
    }
}

fn host_pins_sessions(host: &FleetHostSnapshot) -> bool {
    host.local
        || host
            .capabilities
            .iter()
            .any(|c| c == crate::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY)
}

fn gone_detail(reason: Reason, replacement: Option<&str>) -> String {
    match (reason, replacement) {
        (Reason::SessionReplaced, Some(next)) => {
            format!("that pane now runs another session ({next}); nothing was sent to it")
        }
        _ => "no live session with that id on that host; it ended or never existed".into(),
    }
}

// ---------------------------------------------------------------------------
// The answer.

fn rfc3339(at: i64) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp(at)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// How to continue after a follow-up could not reach its session: never by
/// sending it somewhere else on Tend's own choice.
fn handoff(followup: &Followup) -> Option<Value> {
    if !matches!(
        followup.reason,
        Some(Reason::SessionEnded | Reason::SessionReplaced)
    ) {
        return None;
    }
    let project = followup
        .project
        .as_deref()
        .unwrap_or("the session's folder");
    let mut options = vec![
        format!(
            "Start new work with start_work on host {} (project {project}, and one of the host's pipelines).",
            followup.host
        ),
        "Or ask the person what to do with it.".to_owned(),
    ];
    if let Some(next) = &followup.replacement_session_id {
        options.push(format!(
            "If the person wants it in the session that replaced it ({next}), call send_followup again naming that session_id, with a new idempotency_key."
        ));
    }
    Some(json!({
        "note": "Nothing was sent to any other session. Tend never re-routes a follow-up.",
        "host": followup.host,
        "project": followup.project,
        "replacement_session_id": followup.replacement_session_id,
        "options": options,
    }))
}

pub(in crate::dashboard) fn view(followup: &Followup) -> Value {
    let mut out = json!({
        "id": followup.id,
        "state": followup.state,
        "host": followup.host,
        "session_id": followup.session_id,
        "idempotency_key": followup.key,
        "text_bytes": followup.text_bytes,
        "accepted_at": rfc3339(followup.created_at),
        "updated_at": rfc3339(followup.updated_at),
    });
    if let Some(phase) = followup.phase {
        out["phase"] = json!(phase);
    }
    if followup.state == FollowupState::Accepted && !followup.handed_off() {
        out["expires_at"] = json!(rfc3339(followup.expires_at));
    }
    if followup.handed_off() || followup.state == FollowupState::Delivered {
        out["request_id"] = json!(followup.request_id());
    }
    if let Some(at) = followup.delivered_at {
        out["delivered_at"] = json!(rfc3339(at));
    }
    if let Some(reason) = followup.reason {
        out["reason"] = json!(reason);
    }
    if let Some(detail) = &followup.detail {
        out["detail"] = json!(detail);
    }
    if let Some(handoff) = handoff(followup) {
        out["handoff"] = handoff;
    }
    out
}

fn answer(followup: &Followup) -> Response {
    let status = match followup.state {
        FollowupState::Delivered => StatusCode::OK,
        FollowupState::Accepted => StatusCode::ACCEPTED,
        FollowupState::Failed => StatusCode::CONFLICT,
    };
    (status, Json(view(followup))).into_response()
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

// ---------------------------------------------------------------------------
// Audit.

/// Who a follow-up line names: the device as it is now, or its id alone
/// once it is gone.
fn actor(state: &AppState, device: &str) -> Value {
    match state.devices.list().into_iter().find(|d| d.id == device) {
        Some(d) => json!({
            "by": Device::label(&d.name, &d.id),
            "account": { "credential": "device", "device": d.id, "approved_by": d.approved_by },
            "scope": d.scope,
        }),
        None => json!({ "by": device, "account": { "credential": "device", "device": device } }),
    }
}

/// One state line: identifiers, state, phase, reason and the text's size,
/// never the text.
fn line(state: &AppState, action: &str, followup: &Followup) -> Value {
    let mut entry = actor(state, &followup.device);
    entry["action"] = json!(action);
    entry["followup"] = json!(followup.id);
    entry["idempotency_key"] = json!(followup.key);
    entry["host"] = json!(followup.host);
    entry["session_id"] = json!(followup.session_id);
    entry["state"] = json!(followup.state);
    entry["phase"] = json!(followup.phase);
    entry["reason"] = json!(followup.reason);
    entry["text_bytes"] = json!(followup.text_bytes);
    if followup.handed_off() || followup.state == FollowupState::Delivered {
        entry["request_id"] = json!(followup.request_id());
    }
    if let Some(next) = &followup.replacement_session_id {
        entry["replacement_session_id"] = json!(next);
    }
    entry
}

async fn record(state: &AppState, followup: &Followup) {
    let action = match followup.state {
        FollowupState::Accepted if followup.handed_off() => "device_followup_handed_off",
        FollowupState::Accepted => "device_followup_accepted",
        FollowupState::Delivered => "device_followup_delivered",
        FollowupState::Failed => "device_followup_failed",
    };
    super::routes::audit_entry(state, line(state, action, followup)).await;
}

/// Store and audit a change, if there was one.
async fn settle(state: &AppState, before: &Followup, mut after: Followup) -> Followup {
    if &after == before {
        return after;
    }
    after.updated_at = now_unix();
    state.devices.put_followup(&after);
    if (after.state, after.phase, after.reason) != (before.state, before.phase, before.reason) {
        record(state, &after).await;
    }
    after
}

// ---------------------------------------------------------------------------
// Sending.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FollowupBody {
    host: String,
    session_id: String,
    text: String,
    idempotency_key: String,
}

pub(super) async fn send(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    let refused = |status: StatusCode, message: &str, host: Option<&str>| {
        let mut entry = super::operate::device_actor(&device);
        entry["action"] = json!("device_followup_refused");
        entry["host"] = json!(host);
        entry["reason"] = json!(message);
        entry["status"] = json!(status.as_u16());
        entry
    };
    let parsed = match &body {
        Ok(bytes) => {
            serde_json::from_slice::<FollowupBody>(bytes).map_err(|_| StatusCode::BAD_REQUEST)
        }
        Err(rejection) => Err(rejection.status()),
    };
    let body = match parsed {
        Ok(body) => body,
        Err(status) => {
            let message = "expected {host, session_id, text, idempotency_key}";
            super::routes::audit_entry(&state, refused(status, message, None)).await;
            return refuse(status, message);
        }
    };
    match accept(&state, &device, &body).await {
        Ok(followup) => answer(&followup),
        Err((status, message)) => {
            super::routes::audit_entry(&state, refused(status, &message, Some(&body.host))).await;
            refuse(status, &message)
        }
    }
}

/// Every check, then the record, then (for an idle session) the hand-off.
async fn accept(
    state: &AppState,
    device: &DeviceAuth,
    body: &FollowupBody,
) -> Result<Followup, (StatusCode, String)> {
    let key = uuid::Uuid::parse_str(&body.idempotency_key)
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "idempotency_key must be a UUID".to_owned(),
            )
        })?
        .to_string();
    // A key already used answers with that follow-up as it is now, whatever
    // today's settings are: the caller needs the outcome most when unsure.
    let existing = state.devices.find_followup(&device.id, &key);
    if existing.is_none() && !state.config.allow_session_followup {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "follow-ups are disabled; the operator must set [dashboard] allow_session_followup = true"
                .into(),
        ));
    }
    let text = clean_text(&body.text).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let print = fingerprint(&body.host, &body.session_id, &text);
    if let Some(found) = existing {
        return if found.fingerprint == print {
            Ok(advance(state, &found.id, None).await.unwrap_or(found))
        } else {
            Err((
                StatusCode::CONFLICT,
                "this idempotency_key was used for another follow-up".into(),
            ))
        };
    }
    let Some(fleet) = &state.fleet else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "fleet manager is not enabled".into(),
        ));
    };
    let snapshot = fleet.store.snapshot_selected(None).await;
    let located = locate(&snapshot, &body.host, &body.session_id, None);
    let followup = new_followup(device, body, key, print, text, located)?;
    let followup = match state.devices.reserve_followup(followup) {
        Ok(Reserved::New(followup)) => followup,
        Ok(Reserved::Replay(found)) => return Ok(found),
        Ok(Reserved::Conflict) => {
            return Err((
                StatusCode::CONFLICT,
                "this idempotency_key was used for another follow-up".into(),
            ))
        }
        Ok(Reserved::RateLimited) => {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "this device has {MAX_PENDING} follow-ups waiting or sent {MAX_PER_HOUR} in the last hour"
                ),
            ))
        }
        Err(error) => {
            tracing::warn!(%error, "device follow-up could not be stored");
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "the device store is unavailable; nothing was sent".into(),
            ));
        }
    };
    // The accepted line is written before anything can be sent.
    let entry = line(
        state,
        if followup.settled() {
            "device_followup_failed"
        } else {
            "device_followup_accepted"
        },
        &followup,
    );
    if !crate::dashboard::decisions::try_audit(state.decision_audit.as_ref(), entry).await {
        let mut failed = followup.clone();
        failed.fail(
            Reason::AuditUnavailable,
            "the audit could not be written; nothing was sent",
        );
        failed.updated_at = now_unix();
        state.devices.put_followup(&failed);
        return Ok(failed);
    }
    if followup.settled() {
        return Ok(followup);
    }
    Ok(advance(state, &followup.id, Some(DELIVERY_WAIT))
        .await
        .unwrap_or(followup))
}

fn new_followup(
    device: &DeviceAuth,
    body: &FollowupBody,
    key: String,
    fingerprint: String,
    text: String,
    located: Located,
) -> Result<Followup, (StatusCode, String)> {
    let at = now_unix();
    let mut followup = Followup {
        id: uuid::Uuid::new_v4().to_string(),
        device: device.id.clone(),
        key,
        fingerprint,
        host: body.host.clone(),
        session_id: body.session_id.clone(),
        pane: None,
        project: None,
        state: FollowupState::Accepted,
        phase: None,
        reason: None,
        detail: None,
        replacement_session_id: None,
        pane_key: None,
        text_bytes: text.len(),
        text: Some(text),
        created_at: at,
        updated_at: at,
        delivered_at: None,
        expires_at: at + TTL,
    };
    match located {
        Located::NoHost => return Err((StatusCode::NOT_FOUND, "no such host".into())),
        Located::NotControl => {
            return Err((
                StatusCode::CONFLICT,
                "follow-ups reach only this host or a control-mode Fleet host".into(),
            ))
        }
        Located::Unknown => {
            return Err((
                StatusCode::CONFLICT,
                "that host is unreachable and Tend has no record of its sessions; try again when it is back".into(),
            ))
        }
        Located::Gone {
            reason,
            replacement,
            project,
            pane,
        } => {
            followup.pane = pane;
            followup.project = project;
            followup.fail(reason, gone_detail(reason, replacement.as_deref()));
            followup.replacement_session_id = replacement;
        }
        Located::Live(live) => {
            followup.pane = Some(live.pane);
            followup.project = live.project;
            if live.reachable && !live.pinned {
                followup.fail(
                    Reason::HostUnsupported,
                    "that host's tend cannot address one session; upgrade it",
                );
            } else {
                followup.phase = Some(if live.reachable {
                    Phase::QueuedUntilIdle
                } else {
                    Phase::HostUnreachable
                });
            }
        }
    }
    Ok(followup)
}

// ---------------------------------------------------------------------------
// Advancing: hand off, check delivery, expire.

/// Move one open follow-up as far as it can go now; `None` if another task
/// is on it or it is gone. `wait` (a send to an idle session) also waits
/// that long for the host to report delivery.
async fn advance(state: &AppState, id: &str, wait: Option<Duration>) -> Option<Followup> {
    let _busy = busy(&state.devices, id)?;
    let before = state.devices.followup(id)?;
    if before.settled() {
        return Some(before);
    }
    let fleet = state.fleet.as_ref()?;
    let mut after = before.clone();
    if after.handed_off() {
        check_delivery(fleet, &mut after).await;
    } else {
        let snapshot = fleet.store.snapshot_selected(None).await;
        let located = locate(
            &snapshot,
            &after.host,
            &after.session_id,
            after.pane.as_deref(),
        );
        if let Some(key) = ready(state, &mut after, located) {
            hand_off(state, fleet, &mut after, key).await;
        }
    }
    if after.handed_off() {
        if let Some(wait) = wait {
            let until = tokio::time::Instant::now() + wait;
            while after.handed_off() && tokio::time::Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(250)).await;
                check_delivery(fleet, &mut after).await;
            }
        }
    }
    Some(settle(state, &before, after).await)
}

/// Whether a follow-up not yet handed off may go now: the pane to send it
/// through, or `None` after setting why it waits or failed.
fn ready(state: &AppState, followup: &mut Followup, located: Located) -> Option<PaneKey> {
    let device = state
        .devices
        .list()
        .into_iter()
        .find(|d| d.id == followup.device);
    if !state.config.allow_session_followup || device.is_none_or(|d| d.scope != Scope::Operate) {
        followup.fail(
            Reason::Revoked,
            "the device lost operate access or follow-ups were turned off before it was sent",
        );
        return None;
    }
    if now_unix() >= followup.expires_at {
        followup.fail(
            Reason::Expired,
            format!(
                "the session did not become idle within {} hours; nothing was sent",
                TTL / 3600
            ),
        );
        return None;
    }
    match located {
        Located::Live(live) if !live.reachable => {
            followup.phase = Some(Phase::HostUnreachable);
            None
        }
        Located::Live(live) if !live.pinned => {
            followup.fail(
                Reason::HostUnsupported,
                "that host's tend cannot address one session; upgrade it",
            );
            None
        }
        Located::Live(live) => {
            followup.phase = Some(Phase::QueuedUntilIdle);
            live.idle.then_some(live.key).flatten()
        }
        Located::Gone {
            reason,
            replacement,
            project,
            ..
        } => {
            followup.project = followup.project.take().or(project);
            followup.fail(reason, gone_detail(reason, replacement.as_deref()));
            followup.replacement_session_id = replacement;
            None
        }
        Located::NoHost | Located::NotControl => {
            followup.fail(
                Reason::HostRefused,
                "that host is no longer a control-mode host of this dashboard; nothing was sent",
            );
            None
        }
        Located::Unknown => {
            followup.phase = Some(Phase::HostUnreachable);
            None
        }
    }
}

/// Put the follow-up in the session's mailbox on its host, pinned to that
/// session. A failed or lost answer leaves it queued: the next attempt
/// reuses the same `dispatch_id`, so the host keeps one request.
async fn hand_off(
    state: &AppState,
    fleet: &crate::fleet::FleetRuntime,
    followup: &mut Followup,
    key: PaneKey,
) {
    let Some(text) = followup.text.clone() else {
        return;
    };
    let mut intent = line(state, "device_followup_handoff", followup);
    intent["pane"] = json!(key.pane_id);
    if !crate::dashboard::decisions::try_audit(state.decision_audit.as_ref(), intent).await {
        followup.detail = Some("the audit could not be written; will retry".into());
        return;
    }
    let label = actor(state, &followup.device)["by"]
        .as_str()
        .unwrap_or("a paired device")
        .to_owned();
    let request = NewRequest {
        dispatch_id: Some(followup.id.clone()),
        kind: RequestKind::Task,
        body: format!("Follow-up from the person, sent through {label}:\n\n{text}"),
        expects_reply: false,
        notify: Some(true),
        work_mode: WorkMode::Execute,
        ..NewRequest::default()
    };
    let sent = fleet
        .execute(
            followup.host.clone(),
            FleetOperation::CollaborationSend {
                pane: key.clone(),
                request: Box::new(request),
                session: Some(followup.session_id.clone()),
            },
            SEND_TIMEOUT,
        )
        .await;
    match sent {
        Ok(result) if result.accepted => match result.collaboration_request {
            Some(request) if request.to.agent_session_id == followup.session_id => {
                followup.phase = Some(Phase::HandedOff);
                followup.pane_key = Some(key);
                followup.text = None;
                followup.detail = None;
                observe(followup, &request);
            }
            Some(request) => {
                // The host's pin should make this impossible; say so, and
                // keep the text from going anywhere else.
                followup.fail(
                    Reason::HostRefused,
                    format!(
                        "the host addressed session {} instead; reported, not retried",
                        request.to.agent_session_id
                    ),
                );
            }
            None => followup.detail = Some("the host returned no request; will retry".into()),
        },
        Ok(result) => {
            followup.detail = Some(bounded(
                result.message.as_deref().unwrap_or("the host refused it"),
            ));
        }
        Err(error) => followup.detail = Some(bounded(&error)),
    }
}

/// An error worth keeping: one line, bounded.
fn bounded(text: &str) -> String {
    let line: String = text.chars().filter(|c| !c.is_control()).take(300).collect();
    format!("hand-off not done yet ({line}); will retry")
}

/// Read the host mailbox request back.
async fn check_delivery(fleet: &crate::fleet::FleetRuntime, followup: &mut Followup) {
    let Some(pane) = followup.pane_key.clone() else {
        return;
    };
    let read = fleet
        .execute(
            followup.host.clone(),
            FleetOperation::CollaborationGet {
                pane,
                request_id: followup.request_id(),
            },
            READ_TIMEOUT,
        )
        .await;
    if let Ok(Some(request)) = read.map(|result| result.collaboration_request) {
        observe(followup, &request);
    }
}

/// What the host's request says: delivered once a wake reached the session
/// (`notified_at`) or it took the request itself (`claimed_at`); failed if
/// the mailbox closed it before either.
fn observe(followup: &mut Followup, request: &crate::collaboration::CollaborationRequest) {
    if let Some(at) = request.notified_at.or(request.claimed_at) {
        followup.state = FollowupState::Delivered;
        followup.phase = None;
        followup.delivered_at = Some(at.unix_timestamp());
        followup.text = None;
        followup.detail = None;
    } else if matches!(
        request.status,
        RequestStatus::Cancelled | RequestStatus::Expired | RequestStatus::Failed
    ) {
        followup.fail(
            Reason::Undeliverable,
            format!("the host's mailbox closed it unread ({:?})", request.status).to_lowercase(),
        );
    }
}

/// Advance every open follow-up once.
pub(in crate::dashboard) async fn reconcile(state: &AppState) {
    for followup in state.devices.open_followups() {
        let Some(after) = advance(state, &followup.id, None).await else {
            continue;
        };
        // A hand-off that is still queued checks whether its session is
        // gone: the copy in that session's mailbox then reaches nobody.
        if after.handed_off() {
            session_gone(state, &after).await;
        }
    }
}

/// A handed-off follow-up whose session ended or was replaced before it
/// was delivered fails; the host copy stays pinned to the old session.
async fn session_gone(state: &AppState, followup: &Followup) {
    let Some(fleet) = &state.fleet else { return };
    let Some(_busy) = busy(&state.devices, &followup.id) else {
        return;
    };
    let Some(before) = state
        .devices
        .followup(&followup.id)
        .filter(Followup::handed_off)
    else {
        return;
    };
    let snapshot = fleet.store.snapshot_selected(None).await;
    if let Located::Gone {
        reason,
        replacement,
        project,
        ..
    } = locate(
        &snapshot,
        &before.host,
        &before.session_id,
        before.pane.as_deref(),
    ) {
        let mut after = before.clone();
        after.project = after.project.take().or(project);
        after.fail(
            reason,
            format!(
                "{}; its copy stays in the ended session's mailbox only",
                gone_detail(reason, replacement.as_deref())
            ),
        );
        after.replacement_session_id = replacement;
        settle(state, &before, after).await;
    }
}

/// The background task: every [`TICK`], advance what is open. Dropping the
/// worker stops it.
pub(in crate::dashboard) fn spawn(state: AppState) -> Option<crate::dashboard::push::Worker> {
    if !state.config.allow_session_followup && state.devices.open_followups().is_empty() {
        return None;
    }
    Some(crate::dashboard::push::Worker::new(tokio::spawn(
        async move {
            let mut interval = tokio::time::interval(TICK);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                reconcile(&state).await;
            }
        },
    )))
}

/// `GET /api/device/followup/{id}`: one of this device's follow-ups, as it
/// is now.
pub(super) async fn get(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    Path(id): Path<String>,
) -> Response {
    let mine = state
        .devices
        .followup(&id)
        .filter(|f| f.device == device.id);
    let Some(found) = mine else {
        return refuse(StatusCode::NOT_FOUND, "no follow-up with that id");
    };
    let now = advance(&state, &found.id, None).await.unwrap_or(found);
    Json(view(&now)).into_response()
}
