//! Paired devices: a phone that may decide, and, when the operator who
//! approves it says so, also see the hosts and start new work.
//!
//! Pairing is shaped like the OAuth device authorization grant (RFC 8628),
//! with tend's own endpoints: the **device asks**, an **operator
//! approves**, and no secret passes through a link, the clipboard or
//! another app.
//!
//! 1. The app calls `POST /auth/devices/request` with its name. It gets a
//!    secret `device_code` (kept on the phone) and a short `user_code`
//!    (shown on the phone).
//! 2. An operator, signed in on the dashboard, types the user code into
//!    **access ▸ Pair a device**, sees the device's name, and approves
//!    (`POST /api/devices/approve`).
//! 3. The app, polling `POST /auth/devices/token` with its device code, gets
//!    its **device token** once, and the request is gone.
//!
//! Every device has one [`Scope`]. A `decide` token authorizes exactly the
//! decision routes (`/api/decisions*`) and the device's own `GET
//! /api/device` and `POST /api/device/forget`: read the questions and
//! evidence of every host this dashboard covers, and answer them, which can
//! tell an agent to go ahead. An `operate` token adds the device-only
//! routes in `operate_routes` (the Fleet snapshot cut down, an agent's
//! recent output, starting new work, and, with `[dashboard]
//! allow_session_followup`, a follow-up to one existing session through its
//! host's mailbox) and nothing else: no raw pane input, generic Fleet
//! commands, Work control, shares or access management. The
//! device asks for a scope; the approving operator grants it or less; a
//! token is never widened, and `limit` narrows it in place.
//!
//! # Secrets and limits
//!
//! - The device code and the device token are 244 random bits; only their
//!   SHA-256 is kept (the token's also on disk). The user code is 8
//!   characters (about 38 bits), accepted only from a signed-in operator.
//! - A request lives [`REQUEST_TTL`]; at most [`MAX_REQUESTS`] are pending.
//! - A device stops working after [`IDLE_EXPIRY`] unused or [`MAX_LIFETIME`]
//!   in all, whichever comes first, and when removed. Devices are their own
//!   principals: removing the operator who approved one, or rotating the
//!   dashboard token, does not unpair it. **Remove all** does.
//! - A remote MCP client registered for refresh tokens also holds a
//!   rotating refresh token (hashed, on disk too) and a device token that
//!   lasts an hour ([`refresh`]); neither outlives the device.
//!
//! # Storage
//!
//! `$XDG_DATA_HOME/tend/dashboard-devices/devices.sqlite3`, owner-only, with
//! an exclusive lock and its own application id. Nothing is created until
//! the first device is paired; an existing store is opened at start.

#[cfg(test)]
mod approval_attested_tests;
mod events;
#[cfg(test)]
mod fleet_journey_tests;
mod followup;
mod followup_outcome;
#[cfg(test)]
mod followup_outcome_tests;
#[cfg(test)]
pub(in crate::dashboard) mod followup_tests;
mod operate;

/// Pair a device with `scope`, for the dashboard's tests: its token and id.
#[cfg(test)]
pub(in crate::dashboard) async fn pair_for_test(
    app: &axum::Router,
    scope: &str,
) -> (String, String) {
    tests::pair_with(app, "phone", Some(scope), Some(scope)).await
}

/// The device fleet cut, for the dashboard's tests.
#[cfg(test)]
pub(crate) fn operate_cut_for_test(snapshot: &serde_json::Value) -> serde_json::Value {
    operate::cut(snapshot)
}
mod push;
mod refresh;
mod routes;
mod storage;
#[cfg(test)]
mod tests;

/// Runs one `work up` for a device start; tests replace the real one.
pub(in crate::dashboard) type WorkUpRunner = std::sync::Arc<
    dyn Fn(
            crate::work_control::WorkUpRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<serde_json::Value, crate::work_control::WorkUpError>,
                    > + Send,
            >,
        > + Send
        + Sync,
>;

pub(in crate::dashboard) use followup::{
    availability as followup_availability, spawn as spawn_followups,
    MAX_TEXT_BYTES as FOLLOWUP_MAX_TEXT_BYTES,
};
pub(in crate::dashboard) use operate::{
    folder_search, list_projects, local_projects, start_answer,
};
pub(in crate::dashboard) use push::{PushRegistered, PushRow};
pub(in crate::dashboard) use refresh::{Refresh, RefreshKey};
pub(in crate::dashboard) use routes::{
    admin_routes, audit_entry, device_auth, device_routes, operate_routes, pairing_routes,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A store namespace reserved for starts authorized by the operator gate.
pub(in crate::dashboard) const OPERATOR_START_ID: &str = ":dashboard-operator";

const DEFAULT_STORAGE_PATH: &str = "tend/dashboard-devices/devices.sqlite3";
const TOKEN_PREFIX: &str = "tdv_";
const REQUEST_TTL: Duration = Duration::from_secs(10 * 60);
/// How often the app may poll for its token.
const POLL_INTERVAL_SECS: u64 = 2;
const MAX_REQUESTS: usize = 32;
const MAX_DEVICES: usize = 16;
const IDLE_EXPIRY: i64 = 30 * 24 * 3600;
pub(in crate::dashboard) const MAX_LIFETIME: i64 = 90 * 24 * 3600;
/// `last_seen_at` is written back at most this often per device.
const TOUCH_INTERVAL: i64 = 3600;
const MAX_NAME_CHARS: usize = 64;
/// How long a settled start is kept. An unknown or reserved one is kept
/// until its device is removed: it may have run, so its key must never run
/// again.
const SETTLED_START_KEPT: i64 = 7 * 24 * 3600;
/// No vowels (no words), no 0/O/1/I.
const USER_CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ23456789";
const USER_CODE_LEN: usize = 8;

/// What a paired device may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum Scope {
    /// Only read what needs the person (a remote MCP client granted
    /// `read`): every decision route's `GET`, nothing that answers.
    Read,
    /// Read and answer what needs the person.
    Decide,
    /// Also the hosts, agents, recent output, and starting new work.
    Operate,
}

impl Scope {
    pub(in crate::dashboard) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Decide => "decide",
            Self::Operate => "operate",
        }
    }

    /// A stored or requested value: anything but `operate` or `read` is
    /// `decide`.
    pub(in crate::dashboard) fn from_stored(value: &str) -> Self {
        match value {
            "operate" => Self::Operate,
            "read" => Self::Read,
            _ => Self::Decide,
        }
    }

    /// The route groups this scope reaches, as `GET /api/device` lists them
    /// (`decisions` first, for clients that only knew phase 1).
    pub(in crate::dashboard) fn names(self) -> &'static [&'static str] {
        match self {
            Self::Read => &["decisions_read"],
            Self::Decide => &["decisions"],
            Self::Operate => &["decisions", "operate"],
        }
    }
}

/// Who approved a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::dashboard) struct ApprovedBy {
    /// `token` (the dashboard token) or `session` (an operator sign-in).
    pub credential: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// A paired device as listed to operators. The token hash never leaves.
#[derive(Debug, Clone, Serialize)]
pub(in crate::dashboard) struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub approved_by: ApprovedBy,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub scope: Scope,
    /// The remote MCP client this device was issued to (a short reference
    /// to its `client_id`); `None` for a phone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    #[serde(skip)]
    token_hash: [u8; 32],
    /// A remote MCP client's refresh token family ([`refresh`]); `None`
    /// for a phone and for a client registered without one.
    #[serde(skip)]
    refresh: Option<refresh::RefreshState>,
    /// When the current device token stops working (unix seconds): set for
    /// a client with a refresh token, which trades it for a new pair
    /// before then. `None`: the token lasts as long as the device.
    #[serde(skip)]
    access_expires_at: Option<i64>,
}

impl Device {
    /// The actor label decisions record: the name for people, the id so
    /// two devices with one name stay apart.
    pub(in crate::dashboard) fn label(name: &str, id: &str) -> String {
        let short = id.strip_prefix("dev_").unwrap_or(id);
        format!("app:{name}#{}", &short[..short.len().min(8)])
    }
}

/// A request authenticated with a device token, for the decision handlers'
/// actor label and audit line.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct DeviceAuth {
    pub id: String,
    pub name: String,
    pub approved_by: ApprovedBy,
    /// The scope as the registry held it when this request was admitted.
    pub scope: Scope,
    /// [`Device::client`].
    pub client: Option<String>,
}

/// What approving a pending request came to ([`Devices::approve_as`]).
#[derive(Debug)]
pub(in crate::dashboard) enum Approval {
    /// Approved: the request as granted.
    Approved(RequestView),
    /// `Principal::External` was asked for a request that is not a remote
    /// MCP authorization (it carries no client — a phone pairing). Refused
    /// outright: a non-external request is never silently approved as a
    /// device when external was asked, so a phone cannot be handed off as an
    /// "external participant" and quietly become a decide-capable device.
    NotExternalEligible,
    /// No pending request with that user code (or it was approved already).
    Unknown,
}

/// A pending request as an operator sees it before approving: nothing is
/// granted by looking.
#[derive(Debug, Clone, Serialize)]
pub(in crate::dashboard) struct RequestView {
    pub name: String,
    pub platform: String,
    pub scope: Scope,
    /// Seconds since the device asked.
    pub age_secs: u64,
    /// Whether this request may be approved as an external participant: a
    /// remote MCP authorization (`platform == "mcp"`) may. The approval
    /// screen offers the external option only then.
    pub external_eligible: bool,
}

struct PendingRequest {
    device_code_hash: [u8; 32],
    user_code: String,
    name: String,
    platform: String,
    /// What the device asked for; fixed for the life of the request.
    requested: Scope,
    /// What the operator granted: at most `requested`.
    granted: Scope,
    expires: Instant,
    approved_by: Option<ApprovedBy>,
    /// [`Device::client`] for the device this request becomes.
    client: Option<String>,
    /// How the operator approved this request. A remote MCP authorization
    /// may be approved as an **external participant** instead of a device;
    /// the approval then carries the participant's name, and the poll mints
    /// an external credential ([`Poll::External`]) rather than a device.
    /// Fixed at approval: an external authorization request is a device
    /// request until the operator chooses external at the approval screen.
    principal: Principal,
}

/// Which principal a pending request's approval minted it as. `Device` is
/// the default (a phone or a remote MCP device token). `External` is chosen
/// at the approval screen for a remote MCP authorization, with the
/// participant's name and kind.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(in crate::dashboard) enum Principal {
    #[default]
    Device,
    /// Approved as an external participant: its display name and kind
    /// (`agent` or `human`). The remote MCP path mints `tex_`/`ter_` tokens
    /// for it and never a device token.
    External { name: String, kind: String },
}

#[derive(Default)]
struct Registry {
    requests: Vec<PendingRequest>,
    devices: Vec<Device>,
}

/// One start of new work by a device (`POST /api/device/work`), reserved
/// before anything is dispatched. `state`: `reserved` (dispatching now),
/// `started`, `failed`, `refused`, `launch_failed` (a task was saved), or
/// `unknown` (a timeout or restart may have cut off the answer). Only a saved
/// task can be retried, using its reserved Work ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) struct Start {
    pub device: String,
    pub key: String,
    pub fingerprint: Vec<u8>,
    pub work: String,
    pub state: String,
    pub detail: Option<String>,
    pub task_receipt: Option<super::TaskReceipt>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A folder path as starts compare it: without trailing separators.
fn folder_key(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
}

/// How long a start in a folder counts as "just started" there. A new
/// agent takes seconds to show in the Fleet view, minutes when its first
/// screens wait for an answer.
const FOLDER_START_SECS: i64 = 10 * 60;

static NEXT_FOLDER_HOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// New work started, or being started, in one host's folder.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct FolderStart {
    /// Its hold, while the start is still being checked.
    hold: Option<u64>,
    device: String,
    key: String,
    host: String,
    project: String,
    /// `None` while the start is still being checked.
    pub work: Option<String>,
    pub at: i64,
}

/// A folder held for one start. Dropped, it lets go of the folder unless
/// the start was reserved by then, whatever ended the request.
///
/// Each request has its own hold, also a retry with the same key: one of
/// them ending never lets go of what another still holds.
pub(in crate::dashboard) struct FolderHold<'a> {
    devices: &'a Devices,
    id: u64,
}

impl Drop for FolderHold<'_> {
    fn drop(&mut self) {
        self.devices
            .folder_start_list()
            .retain(|s| s.hold != Some(self.id));
    }
}

/// What reserving a start gave.
#[derive(Debug)]
pub(in crate::dashboard) enum Reservation {
    /// Reserved now: dispatch it.
    New(Start),
    /// This key already has a start for the same request: its state.
    Replay(Start),
    /// This key already has a start for another request.
    Conflict,
    /// This device has a start in flight.
    Busy,
}

/// What `POST /auth/devices/token` answers.
#[derive(Debug)]
pub(in crate::dashboard) enum Poll {
    /// Not approved yet: ask again after [`POLL_INTERVAL_SECS`].
    Pending,
    /// Approved: the device and its token, issued exactly once.
    Issued(Box<Device>, String),
    /// Approved as an external participant, not a device: the participant's
    /// name and kind, for the remote MCP path to mint `tex_`/`ter_` tokens.
    /// No device is created. Taken once, like [`Poll::Issued`].
    External {
        name: String,
        kind: String,
    },
    /// Unknown, expired or already issued.
    Invalid,
    /// [`MAX_DEVICES`] are paired.
    Full,
    Storage(String),
}

pub(in crate::dashboard) struct Devices {
    /// Serializes the transitions that change which devices exist (issuing
    /// a token, removing one, removing all) from the capacity check to the
    /// durable write, so memory and the store agree when each one ends and
    /// a removal can never miss an issuance in flight. Lock order: this,
    /// then `registry`, then `storage`.
    transitions: Mutex<()>,
    registry: Mutex<Registry>,
    /// `None` until the first device is paired (or the store existed at
    /// start); always `None` for an in-memory registry.
    storage: Mutex<Option<Arc<storage::Storage>>>,
    path: Option<PathBuf>,
    /// Devices with a capture in flight: one each.
    captures: Mutex<std::collections::HashSet<String>>,
    /// Starts of new work, mirrored from the store (or only here, for an
    /// in-memory registry). Changed only under `transitions`.
    starts: Mutex<Vec<Start>>,
    /// Folders new work was just started in, by any device, until its
    /// agents show in the Fleet view. Memory only: see [`FolderStart`].
    folder_starts: Mutex<Vec<FolderStart>>,
    /// Push registrations, mirrored from the store (or only here, for an
    /// in-memory registry), with the generation counter. Changed only under
    /// `transitions`; taken after `registry` and `storage`.
    pushes: Mutex<push::PushMirror>,
    /// Follow-ups to existing sessions, mirrored from the store (or only
    /// here, for an in-memory registry). Changed under `transitions`.
    followups: Mutex<Vec<followup::Followup>>,
    /// Follow-ups one task is advancing now (hand-off, delivery check):
    /// another waits for its next turn instead of doing it twice.
    followups_busy: Mutex<std::collections::HashSet<String>>,
    /// Open `GET /api/device/events` streams, per device.
    streams: events::Slots,
    /// Test-only: holds hand-offs between their audit and authorization.
    #[cfg(test)]
    followup_gate: Mutex<Option<Arc<followup::HandoffGate>>>,
    /// Test-only: holds authorized hand-offs before they are signed.
    #[cfg(test)]
    attest_gate: Mutex<Option<Arc<followup::HandoffGate>>>,
}

fn sha256(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn random_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn random_user_code() -> String {
    // 252: the largest multiple of the alphabet size below 256.
    let limit =
        u8::try_from(256 / USER_CODE_ALPHABET.len() * USER_CODE_ALPHABET.len()).unwrap_or(u8::MAX);
    let mut code = String::with_capacity(USER_CODE_LEN);
    while code.len() < USER_CODE_LEN {
        for byte in uuid::Uuid::new_v4().into_bytes() {
            // Rejection sampling keeps every character equally likely.
            if byte < limit && code.len() < USER_CODE_LEN {
                code.push(USER_CODE_ALPHABET[usize::from(byte) % USER_CODE_ALPHABET.len()] as char);
            }
        }
    }
    code
}

/// What a person may type for a user code: any case, with or without the
/// dash or spaces.
pub(in crate::dashboard) fn normalize_user_code(input: &str) -> String {
    input
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Constant-time equality of two digests.
fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(a.ct_eq(b))
}

/// A display name: control characters removed, trimmed, bounded.
fn clean_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != '#')
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "device".into()
    } else {
        cleaned.to_owned()
    }
}

fn clean_platform(platform: &str) -> String {
    match platform {
        "ios" | "ipados" | "android" | "windows" | "macos" | "linux" | "mcp" => platform.to_owned(),
        _ => "other".into(),
    }
}

fn expired(device: &Device, now: i64) -> bool {
    now.saturating_sub(device.last_seen_at) >= IDLE_EXPIRY
        || now.saturating_sub(device.created_at) >= MAX_LIFETIME
}

impl Devices {
    /// Paired devices kept in memory only (embedding callers and tests).
    #[must_use]
    pub(in crate::dashboard) fn memory() -> Arc<Self> {
        Arc::new(Self {
            transitions: Mutex::new(()),
            registry: Mutex::new(Registry::default()),
            storage: Mutex::new(None),
            path: None,
            captures: Mutex::default(),
            starts: Mutex::default(),
            folder_starts: Mutex::default(),
            pushes: Mutex::default(),
            followups: Mutex::default(),
            followups_busy: Mutex::default(),
            streams: events::Slots::default(),
            #[cfg(test)]
            followup_gate: Mutex::default(),
            #[cfg(test)]
            attest_gate: Mutex::default(),
        })
    }

    /// Devices persisted at `path` (default: the XDG data directory). An
    /// existing store is opened now; a missing one is created at the first
    /// pairing, so a daemon that never pairs writes nothing.
    pub(in crate::dashboard) async fn open(path: Option<PathBuf>) -> std::io::Result<Arc<Self>> {
        let path = path.or_else(|| crate::paths::data_dir().map(|d| d.join(DEFAULT_STORAGE_PATH)));
        let devices = Arc::new(Self {
            transitions: Mutex::new(()),
            registry: Mutex::new(Registry::default()),
            storage: Mutex::new(None),
            path: path.clone(),
            captures: Mutex::default(),
            starts: Mutex::default(),
            folder_starts: Mutex::default(),
            pushes: Mutex::default(),
            followups: Mutex::default(),
            followups_busy: Mutex::default(),
            streams: events::Slots::default(),
            #[cfg(test)]
            followup_gate: Mutex::default(),
            #[cfg(test)]
            attest_gate: Mutex::default(),
        });
        if let Some(path) = path.filter(|path| path.exists()) {
            let (storage, stored) =
                tokio::task::spawn_blocking(move || storage::Storage::open(&path))
                    .await
                    .map_err(std::io::Error::other)??;
            let starts = storage.starts()?;
            let pushes = push::PushMirror::load(&storage, &stored)?;
            let followups = followup::load(&storage, &stored)?;
            *devices.storage_slot() = Some(Arc::new(storage));
            devices.registry().devices = stored;
            *devices.start_list() = starts;
            *devices.push_list() = pushes;
            *devices.followup_list() = followups;
        }
        Ok(devices)
    }

    /// Sign for a device that holds `operate` now, under the lock that
    /// removes or limits devices: a device removed or limited before this
    /// returns gets nothing signed. `sign` sees the device as it is.
    pub(in crate::dashboard) fn attest_operate<T>(
        &self,
        device_id: &str,
        sign: impl FnOnce(&Device) -> Option<T>,
    ) -> Option<T> {
        self.attest(device_id, |device| {
            (device.scope == Scope::Operate).then(|| sign(device))?
        })
    }

    /// As [`Self::attest_operate`], for a device of any scope it holds now:
    /// `sign` decides whether that scope is enough.
    pub(in crate::dashboard) fn attest<T>(
        &self,
        device_id: &str,
        sign: impl FnOnce(&Device) -> Option<T>,
    ) -> Option<T> {
        let _transition = self.transition();
        let registry = self.registry();
        let device = registry
            .devices
            .iter()
            .find(|device| device.id == device_id)?;
        sign(device)
    }

    fn transition(&self) -> std::sync::MutexGuard<'_, ()> {
        self.transitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn storage_slot(&self) -> std::sync::MutexGuard<'_, Option<Arc<storage::Storage>>> {
        self.storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The store, created on first use. `None` for an in-memory registry.
    fn storage(&self) -> std::io::Result<Option<Arc<storage::Storage>>> {
        let mut slot = self.storage_slot();
        if slot.is_none() {
            if let Some(path) = &self.path {
                let (storage, _) = storage::Storage::open(path)?;
                *slot = Some(Arc::new(storage));
            }
        }
        Ok(slot.clone())
    }

    /// Drop expired requests and devices; the ids of devices dropped.
    fn prune(registry: &mut Registry) -> Vec<String> {
        let now = Instant::now();
        registry.requests.retain(|request| request.expires > now);
        let at = now_unix();
        let mut gone = Vec::new();
        registry.devices.retain(|device| {
            let keep = !expired(device, at);
            if !keep {
                gone.push(device.id.clone());
            }
            keep
        });
        gone
    }

    fn forget_stored(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(Some(storage)) = self.storage() {
            for id in ids {
                if let Err(error) = storage.remove(id) {
                    tracing::warn!(%error, device = %id, "could not remove an expired device");
                }
            }
        }
    }

    fn pruned(&self) -> std::sync::MutexGuard<'_, Registry> {
        let gone = Self::prune(&mut self.registry());
        self.forget_stored(&gone);
        self.registry()
    }

    /// A device asks to be paired: `(device_code, user_code, expires_in,
    /// interval)`, or `None` when [`MAX_REQUESTS`] are pending.
    pub(in crate::dashboard) fn request(
        &self,
        name: &str,
        platform: &str,
        scope: Scope,
    ) -> Option<(String, String, u64, u64)> {
        self.request_for_client(name, platform, scope, None)
    }

    /// [`Self::request`] for a remote MCP client: the device it becomes
    /// keeps `client` (audit lines name it).
    pub(in crate::dashboard) fn request_for_client(
        &self,
        name: &str,
        platform: &str,
        scope: Scope,
        client: Option<String>,
    ) -> Option<(String, String, u64, u64)> {
        let device_code = random_secret();
        let mut registry = self.pruned();
        if registry.requests.len() >= MAX_REQUESTS {
            return None;
        }
        let user_code = loop {
            let code = random_user_code();
            if !registry.requests.iter().any(|r| r.user_code == code) {
                break code;
            }
        };
        registry.requests.push(PendingRequest {
            device_code_hash: sha256(&device_code),
            user_code: user_code.clone(),
            name: clean_name(name),
            platform: clean_platform(platform),
            requested: scope,
            granted: Scope::Decide,
            expires: Instant::now() + REQUEST_TTL,
            approved_by: None,
            client,
            principal: Principal::Device,
        });
        Some((
            device_code,
            user_code,
            REQUEST_TTL.as_secs(),
            POLL_INTERVAL_SECS,
        ))
    }

    /// The pending, not yet approved request with this user code, as an
    /// operator sees it before deciding. Grants nothing.
    pub(in crate::dashboard) fn lookup(&self, user_code: &str) -> Option<RequestView> {
        let code = normalize_user_code(user_code);
        let registry = self.pruned();
        let request = registry
            .requests
            .iter()
            .find(|request| request.user_code == code && request.approved_by.is_none())?;
        let age =
            REQUEST_TTL.saturating_sub(request.expires.saturating_duration_since(Instant::now()));
        Some(RequestView {
            name: request.name.clone(),
            platform: request.platform.clone(),
            scope: request.requested,
            age_secs: age.as_secs(),
            external_eligible: request.client.is_some(),
        })
    }

    /// An operator approves the pending request with this user code,
    /// granting `grant` or, if the device asked for less, what it asked:
    /// the device approved and the scope it gets, `None` if no request has
    /// that code (or it was approved already). A device approval; the route
    /// uses [`Self::approve_as`] to let the operator choose external.
    #[cfg(test)]
    pub(in crate::dashboard) fn approve(
        &self,
        user_code: &str,
        by: ApprovedBy,
        grant: Scope,
    ) -> Option<RequestView> {
        match self.approve_as(user_code, by, grant, Principal::Device) {
            Approval::Approved(view) => Some(view),
            _ => None,
        }
    }

    /// [`Self::approve`] choosing the principal. `Principal::External` is
    /// accepted **only** for a request that carries a client (a remote MCP
    /// authorization); asked for any other request it is
    /// [`Approval::NotExternalEligible`] and nothing is approved — a phone
    /// pairing is never silently turned into a device when external was
    /// requested.
    pub(in crate::dashboard) fn approve_as(
        &self,
        user_code: &str,
        by: ApprovedBy,
        grant: Scope,
        principal: Principal,
    ) -> Approval {
        let code = normalize_user_code(user_code);
        let mut registry = self.pruned();
        let Some(request) = registry
            .requests
            .iter_mut()
            .find(|request| request.user_code == code && request.approved_by.is_none())
        else {
            return Approval::Unknown;
        };
        // External is only for a remote MCP authorization (it carries a
        // client). Asked for anything else, refuse outright rather than fall
        // back to a device (which would be a silent privilege grant).
        if matches!(principal, Principal::External { .. }) && request.client.is_none() {
            return Approval::NotExternalEligible;
        }
        request.granted = grant.min(request.requested);
        request.approved_by = Some(by);
        request.principal = principal;
        Approval::Approved(RequestView {
            name: request.name.clone(),
            platform: request.platform.clone(),
            scope: request.granted,
            age_secs: 0,
            external_eligible: request.client.is_some(),
        })
    }

    /// The device polls with its device code.
    pub(in crate::dashboard) fn poll(&self, device_code: &str) -> Poll {
        let hash = sha256(device_code.trim());
        let _transition = self.transition();
        let request = {
            let mut registry = self.pruned();
            let Some(index) = registry
                .requests
                .iter()
                .position(|request| same(&request.device_code_hash, &hash))
            else {
                return Poll::Invalid;
            };
            if registry.requests[index].approved_by.is_none() {
                return Poll::Pending;
            }
            // The device-slot capacity gate applies only to a device approval.
            // An external approval mints no device and takes no slot, so a full
            // device table must not block it — otherwise the owner is told to
            // remove a paired device for a participant that needs none.
            let is_external = matches!(
                registry.requests[index].principal,
                Principal::External { .. }
            );
            if !is_external && registry.devices.len() >= MAX_DEVICES {
                return Poll::Full;
            }
            // Taken under the lock: a token is issued once, even to two
            // polls racing with the same code.
            registry.requests.swap_remove(index)
        };
        // An external approval mints no device: the remote MCP path takes
        // these fields and issues a `tex_`/`ter_` credential instead.
        if let Principal::External { name, kind } = request.principal {
            return Poll::External { name, kind };
        }
        let (request_code, request_expires, requested) = (
            request.user_code.clone(),
            request.expires,
            request.requested,
        );
        let token = format!("{TOKEN_PREFIX}{}", random_secret());
        let at = now_unix();
        let device = Device {
            id: format!("dev_{}", uuid::Uuid::new_v4().simple()),
            name: request.name,
            platform: request.platform,
            approved_by: request.approved_by.expect("checked approval"),
            created_at: at,
            last_seen_at: at,
            scope: request.granted,
            client: request.client,
            token_hash: sha256(&token),
            refresh: None,
            access_expires_at: None,
        };
        let stored = match self.storage() {
            Ok(Some(storage)) => storage.insert(&device),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = stored {
            // Nothing was issued: the approved request stays, so the next
            // poll can try again.
            self.registry().requests.push(PendingRequest {
                device_code_hash: hash,
                user_code: request_code,
                name: device.name,
                platform: device.platform,
                requested,
                granted: device.scope,
                expires: request_expires,
                approved_by: Some(device.approved_by),
                client: device.client,
                principal: Principal::Device,
            });
            return Poll::Storage(error.to_string());
        }
        self.registry().devices.push(device.clone());
        Poll::Issued(Box::new(device), token)
    }

    /// The device a `Bearer tdv_…` header names, if it is still paired.
    pub(in crate::dashboard) fn authenticate(&self, bearer: Option<&str>) -> Option<DeviceAuth> {
        let token = bearer?.strip_prefix("Bearer ")?;
        if !token.starts_with(TOKEN_PREFIX) {
            return None;
        }
        let hash = sha256(token);
        let at = now_unix();
        let (auth, touch) = {
            let mut registry = self.pruned();
            let device = registry
                .devices
                .iter_mut()
                .find(|device| same(&device.token_hash, &hash))?;
            // A refreshable client's token is short-lived: past its time
            // the client trades its refresh token for a new one.
            if device.access_expires_at.is_some_and(|until| at >= until) {
                return None;
            }
            let touch = at - device.last_seen_at >= TOUCH_INTERVAL;
            if touch {
                device.last_seen_at = at;
            }
            (
                DeviceAuth {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    approved_by: device.approved_by.clone(),
                    scope: device.scope,
                    client: device.client.clone(),
                },
                touch,
            )
        };
        if touch {
            if let Ok(Some(storage)) = self.storage() {
                if let Err(error) = storage.touch(&auth.id, at) {
                    tracing::warn!(%error, device = %auth.id, "could not record device use");
                }
            }
        }
        Some(auth)
    }

    pub(in crate::dashboard) fn list(&self) -> Vec<Device> {
        self.pruned().devices.clone()
    }

    /// Unpair a device; `false` when no such device exists.
    pub(in crate::dashboard) fn remove(&self, id: &str) -> std::io::Result<bool> {
        let _transition = self.transition();
        if !self.registry().devices.iter().any(|device| device.id == id) {
            return Ok(false);
        }
        if let Some(storage) = self.storage()? {
            storage.remove(id)?;
        }
        self.registry().devices.retain(|device| device.id != id);
        self.start_list().retain(|start| start.device != id);
        self.push_list().rows.retain(|row| row.device != id);
        // Its follow-ups go with it: one still queued is never delivered.
        self.followup_list()
            .retain(|followup| followup.device != id);
        Ok(true)
    }

    /// Limit a device to deciding, keeping it paired. Irreversible for its
    /// token; persisted before it is reported, serialized with issuance and
    /// removal. `false` when no such device exists; `Ok(true)` also when it
    /// already could only decide, or only read (never widened).
    pub(in crate::dashboard) fn limit(&self, id: &str) -> std::io::Result<bool> {
        let _transition = self.transition();
        let Some(scope) = self
            .registry()
            .devices
            .iter()
            .find(|device| device.id == id)
            .map(|device| device.scope)
        else {
            return Ok(false);
        };
        if scope <= Scope::Decide {
            return Ok(true);
        }
        if let Some(storage) = self.storage()? {
            storage.set_scope(id, Scope::Decide)?;
        }
        if let Some(device) = self
            .registry()
            .devices
            .iter_mut()
            .find(|device| device.id == id)
        {
            device.scope = Scope::Decide;
        }
        Ok(true)
    }

    /// Unpair every device and drop every pending request; how many
    /// devices were removed.
    pub(in crate::dashboard) fn remove_all(&self) -> std::io::Result<usize> {
        let _transition = self.transition();
        // Approvals still waiting for their poll are cancelled too.
        let count = {
            let mut registry = self.registry();
            registry.requests.clear();
            registry.devices.len()
        };
        if count == 0 {
            return Ok(0);
        }
        if let Some(storage) = self.storage()? {
            storage.clear()?;
        }
        self.registry().devices.clear();
        self.start_list().clear();
        self.push_list().rows.clear();
        self.followup_list().clear();
        Ok(count)
    }

    fn start_list(&self) -> std::sync::MutexGuard<'_, Vec<Start>> {
        self.starts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Reserve a start of new work before anything is dispatched, durably
    /// (the store's `synchronous=FULL`). The same key and fingerprint replay
    /// the first start's state; nothing is ever dispatched twice for a key.
    pub(in crate::dashboard) fn reserve_start(
        &self,
        device: &str,
        key: &str,
        fingerprint: &[u8],
        work: &str,
    ) -> std::io::Result<Reservation> {
        let _transition = self.transition();
        let at = now_unix();
        if device != OPERATOR_START_ID && !self.registry().devices.iter().any(|d| d.id == device) {
            return Ok(Reservation::Conflict);
        }
        {
            let mut starts = self.start_list();
            starts.retain(|start| match start.state.as_str() {
                "reserved" | "unknown" => true,
                _ => at - start.updated_at < SETTLED_START_KEPT,
            });
            if let Some(start) = starts.iter().find(|s| s.device == device && s.key == key) {
                return Ok(if start.fingerprint == fingerprint {
                    Reservation::Replay(start.clone())
                } else {
                    Reservation::Conflict
                });
            }
            if device != OPERATOR_START_ID
                && starts
                    .iter()
                    .any(|s| s.device == device && s.state == "reserved")
            {
                return Ok(Reservation::Busy);
            }
        }
        let start = Start {
            device: device.to_owned(),
            key: key.to_owned(),
            fingerprint: fingerprint.to_vec(),
            work: work.to_owned(),
            state: "reserved".into(),
            detail: None,
            task_receipt: None,
            created_at: at,
            updated_at: at,
        };
        if let Some(storage) = self.storage()? {
            let _ = storage.prune_starts(at - SETTLED_START_KEPT);
            storage.reserve(&start)?;
        }
        self.start_list().push(start.clone());
        Ok(Reservation::New(start))
    }

    /// A deliberate retry after the Work was saved may dispatch the same
    /// Work again. The lock and durable state transition allow one caller.
    pub(in crate::dashboard) fn retry_task_start(
        &self,
        original: &Start,
    ) -> std::io::Result<Reservation> {
        let _transition = self.transition();
        if original.device != OPERATOR_START_ID
            && !self
                .registry()
                .devices
                .iter()
                .any(|d| d.id == original.device)
        {
            return Ok(Reservation::Conflict);
        }
        let mut starts = self.start_list();
        if original.device != OPERATOR_START_ID
            && starts
                .iter()
                .any(|s| s.device == original.device && s.state == "reserved")
        {
            return Ok(Reservation::Busy);
        }
        let Some(start) = starts
            .iter_mut()
            .find(|s| s.device == original.device && s.key == original.key)
        else {
            return Ok(Reservation::Conflict);
        };
        if start.state != "launch_failed" {
            return Ok(Reservation::Replay(start.clone()));
        }
        if start.fingerprint != original.fingerprint || start.work != original.work {
            return Ok(Reservation::Conflict);
        }
        let at = now_unix();
        if let Some(storage) = self.storage()? {
            storage.finish_start(
                &start.device,
                &start.key,
                "reserved",
                None,
                start.task_receipt.as_ref(),
                at,
            )?;
        }
        start.state = "reserved".into();
        start.detail = None;
        start.updated_at = at;
        Ok(Reservation::New(start.clone()))
    }

    fn folder_start_list(&self) -> std::sync::MutexGuard<'_, Vec<FolderStart>> {
        let mut starts = self
            .folder_starts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let oldest = now_unix() - FOLDER_START_SECS;
        starts.retain(|start| start.at > oldest);
        starts
    }

    /// Hold `project` on `host` for this start, or name the start another
    /// key or device just made there. One lock covers the check and the
    /// hold, so of two requests at once only one starts.
    pub(in crate::dashboard) fn hold_folder(
        &self,
        device: &str,
        key: &str,
        host: &str,
        project: &str,
    ) -> Result<FolderHold<'_>, Box<FolderStart>> {
        let project = folder_key(project);
        let mut starts = self.folder_start_list();
        let mine = |s: &FolderStart| s.device == device && s.key == key;
        if let Some(start) = starts
            .iter()
            .filter(|s| s.host == host && s.project == project && !mine(s))
            .max_by_key(|s| s.work.is_some())
        {
            return Err(Box::new(start.clone()));
        }
        let id = NEXT_FOLDER_HOLD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        starts.push(FolderStart {
            hold: Some(id),
            device: device.to_owned(),
            key: key.to_owned(),
            host: host.to_owned(),
            project: project.to_owned(),
            work: None,
            at: now_unix(),
        });
        drop(starts);
        Ok(FolderHold { devices: self, id })
    }

    /// Record a reserved start in its folder, held before or not.
    pub(in crate::dashboard) fn note_folder_start(&self, start: &Start, host: &str, project: &str) {
        let mut starts = self.folder_start_list();
        starts.retain(|s| s.device != start.device || s.key != start.key);
        starts.push(FolderStart {
            hold: None,
            device: start.device.clone(),
            key: start.key.clone(),
            host: host.to_owned(),
            project: folder_key(project).to_owned(),
            work: Some(start.work.clone()),
            at: now_unix(),
        });
    }

    /// A start that ran nothing leaves its folder free.
    pub(in crate::dashboard) fn forget_folder_start(&self, device: &str, key: &str) {
        self.folder_start_list()
            .retain(|s| s.device != device || s.key != key);
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn age_folder_starts(&self, seconds: i64) {
        for start in self.folder_start_list().iter_mut() {
            start.at -= seconds;
        }
    }

    /// The start this device made with this key, if any.
    pub(in crate::dashboard) fn find_start(&self, device: &str, key: &str) -> Option<Start> {
        self.start_list()
            .iter()
            .find(|start| start.device == device && start.key == key)
            .cloned()
    }

    /// Record how a reserved start ended. A store that cannot be written
    /// leaves its last durable state in place. On restart a reservation
    /// becomes unknown and keeps any receipt already written.
    pub(in crate::dashboard) fn finish_start(
        &self,
        device: &str,
        key: &str,
        state: &str,
        detail: Option<&str>,
    ) {
        self.finish_start_with_receipt(device, key, state, detail, None);
    }

    pub(in crate::dashboard) fn finish_start_with_receipt(
        &self,
        device: &str,
        key: &str,
        state: &str,
        detail: Option<&str>,
        task_receipt: Option<&super::TaskReceipt>,
    ) {
        let _transition = self.transition();
        let at = now_unix();
        if let Ok(Some(storage)) = self.storage() {
            if let Err(error) = storage.finish_start(device, key, state, detail, task_receipt, at) {
                tracing::warn!(%error, %device, "could not record how a device start ended");
            }
        }
        if let Some(start) = self
            .start_list()
            .iter_mut()
            .find(|s| s.device == device && s.key == key)
        {
            state.clone_into(&mut start.state);
            start.detail = detail.map(str::to_owned);
            if let Some(receipt) = task_receipt {
                start.task_receipt = Some(receipt.clone());
            }
            start.updated_at = at;
        }
    }

    /// Take this device's capture slot; `false` while one is in flight.
    pub(in crate::dashboard) fn begin_capture(&self, id: &str) -> bool {
        self.captures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.to_owned())
    }

    pub(in crate::dashboard) fn end_capture(&self, id: &str) {
        self.captures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn age_starts(&self, seconds: i64) {
        for start in self.start_list().iter_mut() {
            start.created_at -= seconds;
        }
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn age_device(&self, id: &str, created_by: i64, seen_by: i64) {
        let mut registry = self.registry();
        if let Some(device) = registry.devices.iter_mut().find(|d| d.id == id) {
            device.created_at -= created_by;
            device.last_seen_at -= seen_by;
        }
    }
}

/// The Your turn board for `/api/decisions/turn`: the device projection for a
/// paired device (`device: true`), the unchanged one for the operator.
pub(in crate::dashboard) fn turn_board(
    board: &serde_json::Value,
    device: bool,
) -> serde_json::Value {
    operate::project_board(board, None, device)
}
