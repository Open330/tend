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
//! - `accepted`: stored, not yet delivered. `phase` says why: `reserving`
//!   (stored, its audit line not yet written; never sent from here),
//!   `queued_until_idle` (the session is working or waiting on a choice),
//!   `host_unreachable` (the host is offline), `dispatching` (authorized
//!   and being handed to the host, once; the answer is not in yet), or
//!   `handed_off` (it is in the session's mailbox on its host, which
//!   delivers it at the next idle turn). Tend hands it off only once it
//!   sees the session idle. A follow-up the host refused because another
//!   agent's open execute request holds the same files (a definite refusal:
//!   nothing was stored there) waits on the conflict: it stays accepted
//!   (`waiting_on_conflict` to a device) with its text, key, dispatch id,
//!   session, machine and expiry, and is offered again after a growing,
//!   jittered wait, rechecked like any hand-off. It never overrides the
//!   other agent's hold, and follow-ups to one session go in the order they
//!   were accepted.
//! - `delivered`: the host delivered it to that session (`delivered_at`).
//! - `unknown`: it was handed to the host once and the host did not
//!   confirm it (a lost or failed answer), or later lost track of it. It
//!   is never reported as failed without the host's word; Tend keeps
//!   reading it back for a day, and it turns `delivered` (or `failed`,
//!   unread) if the host answers. Only when that host itself says it has no
//!   such request, within [`UNKNOWN_HOLDS_ORDER`] of a send that got no
//!   answer, is the same follow-up offered again: under the same dispatch
//!   id, which the host's mailbox stores at most once, so a first send that
//!   commits late and the second are one request. Otherwise send a new
//!   follow-up with a new key if the person still wants it.
//! - `failed`, with `reason`: `session_ended`, `session_replaced` (the pane
//!   now runs another session, named in `handoff`), `expired` (not handed
//!   off within [`TTL`], also while it waited on a conflict),
//!   `host_unsupported`, `host_refused`, `revoked` (the
//!   device lost `operate`, or follow-ups were turned off, before hand-off),
//!   `undeliverable` (the host's mailbox closed it unread) or
//!   `audit_unavailable`. A failed follow-up was delivered to nobody else;
//!   `handoff` says how to continue.
//!
//! Delivered is not done: a follow-up is then tracked to its reply, and
//! the person is alerted once if it expires, fails, is not completed or
//! gets no reply ([`super::followup_outcome`]).
//!
//! The text is kept (in the owner-only device store) only until its host
//! has it, or for [`UNKNOWN_HOLDS_ORDER`] while a hand-off is unconfirmed;
//! the audit names its size, never the text.
use super::followup_outcome as outcome;
use super::{storage::Storage, Device, DeviceAuth, Devices, Scope};
use crate::collaboration::refusal::SendRefusal;
use crate::collaboration::turn_offer;
use crate::collaboration::{NewRequest, RequestStatus};
use crate::dashboard::audit_names::AuditNames;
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
#[cfg(test)]
use std::sync::Arc;
use std::time::Duration;

/// Longest follow-up text, in bytes, after cleaning.
pub(in crate::dashboard) const MAX_TEXT_BYTES: usize = 8 * 1024;
/// How long Tend holds a follow-up it has not handed off.
pub(in crate::dashboard) const TTL: i64 = 6 * 3600;
/// How long a settled follow-up is kept for `get_followup` and retries.
const SETTLED_KEPT: i64 = 7 * 24 * 3600;
const SEND_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a send waits to see an idle session take its follow-up.
const DELIVERY_WAIT: Duration = Duration::from_secs(3);
/// How often queued follow-ups are looked at.
const TICK: Duration = Duration::from_secs(3);
/// How long an `unknown` follow-up is still asked about.
pub(super) const UNKNOWN_KEPT_ASKING: i64 = 24 * 3600;
/// How long an earlier follow-up that turned `unknown` still keeps later
/// ones to its session waiting (its send may commit late).
const UNKNOWN_HOLDS_ORDER: i64 = 10 * 60;
/// The wait after the first path-overlap refusal, in seconds; it doubles
/// with each refusal up to [`CONFLICT_MOST`].
const CONFLICT_FIRST: i64 = 30;
const CONFLICT_MOST: i64 = 60 * 60;
/// Read-backs of a follow-up on its host: the first one at once, then
/// waits doubling from the first value to the second, in seconds.
const HANDED_OFF_CHECKS: (i64, i64) = (3, 60);
const UNKNOWN_CHECKS: (i64, i64) = (15, 30 * 60);
/// Follow-ups advanced at once by one pass (each may wait on its host).
const ADVANCING: usize = 8;
/// Retries of an alert that could not be raised: first wait, longest wait.
const ALERT_RETRIES: (i64, i64) = (30, 30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum FollowupState {
    Accepted,
    Delivered,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum Phase {
    Reserving,
    QueuedUntilIdle,
    HostUnreachable,
    Dispatching,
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

/// Whether the host's daemon verified who sent a follow-up
/// (`docs/design/paired-device-provenance.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum Provenance {
    /// Sent with this dashboard's owner attestation; not yet confirmed by
    /// a request the host stamped as verified for this follow-up.
    Pending,
    /// Handed off as the owner's command from this device, verified by the
    /// host against this dashboard's Fleet hub key.
    Verified,
    /// Handed off as today's console message: the host does not verify an
    /// attestation (`host_unsupported`) or does not trust this hub
    /// (`hub_not_trusted`), or this dashboard has no hub key.
    Unverified,
}

/// A caller shares this identity across devices on one hub. Revision counts
/// instructions, epoch counts owners. Neither a timestamp nor a delivery
/// acknowledgement is evidence that the previous owner has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Work {
    pub id: uuid::Uuid,
    pub revision: u32,
    pub owner_epoch: u32,
}

pub(super) struct Head {
    pub revision: u32,
    pub owner_epoch: u32,
    pub owner: String,
    pub active: bool,
}

impl Work {
    /// Why this revision may not follow `head`. The refusal says where the
    /// work stands, which another device has no other way to learn; never
    /// who owns it or which request holds it.
    fn check(self, owner: &str, head: Option<&Head>) -> Result<(), String> {
        let Some(head) = head else {
            return if self.revision == 1 && self.owner_epoch == 1 {
                Ok(())
            } else {
                Err("new work starts at revision 1 and owner_epoch 1".into())
            };
        };
        let refuse = |why: &str| {
            Err(format!(
                "{why} (now at revision {}, owner_epoch {}, {})",
                head.revision,
                head.owner_epoch,
                if head.active {
                    "still open"
                } else {
                    "finished"
                }
            ))
        };
        if head.revision.checked_add(1) != Some(self.revision) {
            return refuse("work revision conflict: the next revision is the current one plus 1");
        }
        let changing = head.owner != owner;
        if changing && head.active {
            return refuse(
                "work already has an owner: wait for all its requests to finish before handoff, close them on their host, or start a new work id",
            );
        }
        if head.owner_epoch.checked_add(u32::from(changing)) != Some(self.owner_epoch) {
            return refuse("owner_epoch conflict: increment only on a confirmed handoff");
        }
        Ok(())
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) work: Option<Work>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issue_digest: Option<String>,
    /// How this ended, when the store could not take it. Its work is held
    /// until it does: written again on each pass.
    #[serde(skip)]
    unsaved: Option<Box<Followup>>,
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
    /// The Fleet node the hand-off was authorized for: the send and every
    /// read-back go to that machine only, whatever its alias names later.
    #[serde(default)]
    pub node: Option<crate::fleet::NodeId>,
    /// The hand-off was authorized for this dashboard's own machine (the
    /// reserved local alias, which never names another machine).
    #[serde(default)]
    pub local: bool,
    /// The cleaned text, held only until its host has it.
    #[serde(default)]
    pub text: Option<String>,
    pub text_bytes: usize,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub delivered_at: Option<i64>,
    pub expires_at: i64,
    /// How it was handed off ([`Provenance`]); `None` before hand-off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
    /// Why it went unverified, for the person to act on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_reason: Option<String>,
    /// The host refused it for another agent's hold on the same files:
    /// it waits, with its text, to be offered again. Stored with phase
    /// `reserving` ([`Followup::stored`]), which a tendd that predates it
    /// fails at start without sending it.
    #[serde(default)]
    pub conflict: Option<ConflictWait>,
    /// When a follow-up on its host is next read back (none: at once).
    #[serde(default)]
    pub next_check_at: Option<i64>,
    /// Read-backs since its state last changed, for their growing wait.
    #[serde(default)]
    pub checks: u32,
    /// When it was accepted, in nanoseconds, to keep follow-ups to one
    /// session in order (0 in a row stored before it existed).
    #[serde(default)]
    pub accepted_ns: u64,
    /// What came of it after delivery, repeats and the one alert
    /// ([`super::followup_outcome`]).
    #[serde(default)]
    pub outcome: super::followup_outcome::Outcome,
}

/// A follow-up waiting on another agent's hold on the same files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::dashboard) struct ConflictWait {
    /// When the host first refused it.
    pub since: i64,
    /// How many times the host refused it.
    pub attempts: u32,
    /// Not offered again before this.
    pub retry_at: i64,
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
            .field("conflict", &self.conflict)
            .field("text_bytes", &self.text_bytes)
            .finish_non_exhaustive()
    }
}

impl Followup {
    pub(super) fn owner(&self) -> String {
        fingerprint(&self.host, &self.session_id, "")
    }

    pub(super) fn holds_work(&self) -> bool {
        match self.state {
            FollowupState::Accepted | FollowupState::Unknown => true,
            FollowupState::Failed => false,
            FollowupState::Delivered => {
                self.outcome.reply.is_none() && self.outcome.closed.is_none()
            }
        }
    }

    // Old clients lack work revisions. Only exact substantial instructions
    // get a longer guard. An issue prefix can cover independent subtasks.
    fn conflicts_with_instruction(&self, next: &Self, at: i64) -> bool {
        let age = at.saturating_sub(self.created_at);
        if next.text_digest.is_some() && self.text_digest == next.text_digest {
            return (self.holds_work() && age < 3600)
                || self.outcome.reply.as_ref().is_some_and(|reply| {
                    reply.status == RequestStatus::Completed && at.saturating_sub(reply.at) < 600
                });
        }
        age < 60
            && next.issue_digest.is_some()
            && self.issue_digest == next.issue_digest
            && self.holds_work()
    }

    /// The host mailbox request this follow-up is (or will be).
    fn request_id(&self) -> String {
        format!("dispatch-{}", self.id)
    }

    /// No longer waiting: delivered, failed or unknown (for the pending cap
    /// and pruning).
    fn settled(&self) -> bool {
        self.state != FollowupState::Accepted
    }

    /// Settled long ago. Never one whose reply is still read back, whose
    /// alert is still owed or whose work is open.
    fn prunable(&self, at: i64) -> bool {
        self.settled()
            && !(self.work.is_some() && self.holds_work())
            && at - self.updated_at >= SETTLED_KEPT
            && !self.open(at)
            && !outcome::owes_alert(self, at)
            // Kept a full period after its alert, for the person to read
            // it back.
            && self
                .outcome
                .alert
                .as_ref()
                .is_none_or(|a| at - a.raised_at.unwrap_or(a.at) >= SETTLED_KEPT)
    }

    /// Still to be moved by the reconciler: accepted past its audit line, or
    /// unknown for up to a day.
    pub(super) fn open(&self, now: i64) -> bool {
        if self.unsaved.is_some() {
            return true;
        }
        match self.state {
            FollowupState::Accepted => self.phase != Some(Phase::Reserving),
            // Read back for a day; a tracked one, alert or not, until its
            // host answers a read made after six days (so a hand-off that
            // landed while tendd was stopped is still found), at most
            // [`outcome::MAX_TRACKED`] (then once more, answered or not).
            FollowupState::Unknown if self.outcome.tracked => !self.outcome.final_read,
            FollowupState::Unknown => now - self.updated_at < UNKNOWN_KEPT_ASKING,
            // Delivered, and its reply is still read back.
            FollowupState::Delivered => outcome::reading(self, now),
            FollowupState::Failed => false,
        }
    }

    /// Accepted and not yet authorized for hand-off: the only follow-ups
    /// that may still expire or be revoked.
    fn before_handoff(&self) -> bool {
        self.state == FollowupState::Accepted
            && matches!(
                self.phase,
                Some(Phase::QueuedUntilIdle | Phase::HostUnreachable)
            )
    }

    /// Handed off, not confirmed, and may be offered again: its text is
    /// still here and no later follow-up may have passed it.
    fn unconfirmed(&self, now: i64) -> bool {
        self.state == FollowupState::Unknown
            && self.text.is_some()
            && now - self.updated_at < UNKNOWN_HOLDS_ORDER
            && now < self.expires_at
    }

    /// Whether `target` is on the machine this was last handed to.
    fn same_machine(&self, target: &Target) -> bool {
        self.local == target.local && (target.local || self.node == target.node)
    }

    /// The host may hold its mailbox request.
    fn maybe_on_host(&self) -> bool {
        matches!(self.phase, Some(Phase::Dispatching | Phase::HandedOff))
            || self.state == FollowupState::Unknown
    }

    fn handed_off(&self) -> bool {
        self.phase == Some(Phase::HandedOff)
    }

    /// Whether it goes before `later` to the same session: stored earlier
    /// (its order is taken under the lock that stores it) and not yet in
    /// that session's mailbox. One that turned `unknown` (its send may
    /// still commit) counts for its first ten minutes, so it does not hold
    /// the session's queue for good.
    fn goes_before(&self, later: &Followup, now: i64) -> bool {
        let waiting = match (self.state, self.phase) {
            (FollowupState::Accepted, Some(Phase::HandedOff)) => false,
            (FollowupState::Accepted, _) => true,
            (FollowupState::Unknown, _) => now - self.updated_at < UNKNOWN_HOLDS_ORDER,
            _ => false,
        };
        waiting
            && self.id != later.id
            && self.host == later.host
            && self.session_id == later.session_id
            && if self.accepted_ns != 0 && later.accepted_ns != 0 {
                (self.accepted_ns, &self.id) < (later.accepted_ns, &later.id)
            } else {
                // A row stored before the order existed.
                (self.created_at, self.accepted_ns, &self.id)
                    < (later.created_at, later.accepted_ns, &later.id)
            }
    }

    /// The work an older tendd dropped from this row. That one also calls a
    /// follow-up failed when its session is gone, though its host may still
    /// deliver it: such a row is asked about again.
    pub(super) fn restore_work(&mut self, work: Work) {
        self.work = Some(work);
        if self.state == FollowupState::Failed
            && self.pane_key.is_some()
            && matches!(
                self.reason,
                Some(Reason::SessionEnded | Reason::SessionReplaced)
            )
        {
            self.state = FollowupState::Unknown;
            self.phase = Some(Phase::HandedOff);
            self.next_check_at = None;
        }
    }

    /// As it is stored. A conflict wait is written with phase `reserving`:
    /// a tendd that predates conflict waits fails such a row at start
    /// (never sent) instead of sending it as an ordinary queued follow-up
    /// to whatever machine the host name reaches then. [`Self::loaded`]
    /// reads it back.
    pub(super) fn stored(&self) -> std::borrow::Cow<'_, Followup> {
        if self.state == FollowupState::Accepted && self.conflict.is_some() && self.before_handoff()
        {
            let mut stored = self.clone();
            stored.phase = Some(Phase::Reserving);
            std::borrow::Cow::Owned(stored)
        } else {
            std::borrow::Cow::Borrowed(self)
        }
    }

    /// A stored row as it is in memory (see [`Self::stored`]).
    pub(super) fn loaded(mut self) -> Followup {
        if self.state == FollowupState::Accepted
            && self.conflict.is_some()
            && self.phase == Some(Phase::Reserving)
        {
            self.phase = Some(Phase::QueuedUntilIdle);
        }
        self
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
    WorkConflict(String),
}

pub(super) fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// The stored follow-ups at open; rows whose device is gone (removed by an
/// older tendd) are deleted now. One still `reserving` was cut off before
/// its audit line: it fails, never sent.
pub(super) fn load(storage: &Storage, devices: &[Device]) -> std::io::Result<Vec<Followup>> {
    let (mut kept, orphans): (Vec<_>, Vec<_>) = storage
        .followups()?
        .into_iter()
        .partition(|f| devices.iter().any(|device| device.id == f.device));
    if !orphans.is_empty() {
        let ids: Vec<String> = orphans.into_iter().map(|f| f.id).collect();
        storage.remove_followups(&ids)?;
    }
    let now = now_unix();
    for followup in &mut kept {
        // What it waited for may have ended just before the stop: ask again
        // now rather than after a wait of up to an hour.
        if let Some(wait) = followup.conflict.as_mut() {
            wait.retry_at = wait.retry_at.min(now);
        }
        if followup.phase == Some(Phase::Reserving) {
            followup.fail(
                Reason::AuditUnavailable,
                "tendd stopped before the follow-up was audited; nothing was sent",
            );
            storage.put_followup(followup)?;
        }
    }
    storage.sync_work(&kept)?;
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
            let list = self.followup_list();
            let old: Vec<String> = list
                .iter()
                .filter(|f| f.prunable(at))
                .map(|f| f.id.clone())
                .collect();
            if let Some(found) = list.iter().find(|f| {
                f.device == followup.device && f.key == followup.key && !old.contains(&f.id)
            }) {
                return Ok(
                    if found.fingerprint == followup.fingerprint && found.work == followup.work {
                        Reserved::Replay(found.clone())
                    } else {
                        Reserved::Conflict
                    },
                );
            }
            old
        };
        // Dropped from the store and the list together, before anything can
        // refuse this one: a row only the store kept would hold its key.
        if !pruned.is_empty() {
            let dropped = match self.storage()? {
                Some(storage) => storage.remove_followups(&pruned).is_ok(),
                None => true,
            };
            if dropped {
                self.followup_list().retain(|f| !pruned.contains(&f.id));
            }
        }
        // The transition guard spans both the check and the durable insert.
        // Never redirect the caller's text to another session or disclose a
        // different device's messages, even when the work id is shared.
        if let Some(work) = followup.work {
            let head = if let Some(storage) = self.storage()? {
                storage.work_head(work.id)?
            } else {
                let list = self.followup_list();
                let rows = list
                    .iter()
                    .filter_map(|f| f.work.filter(|w| w.id == work.id).map(|w| (w, f)));
                let active = rows.clone().any(|(_, f)| f.holds_work());
                rows.max_by_key(|(w, _)| w.revision).map(|(w, f)| Head {
                    revision: w.revision,
                    owner_epoch: w.owner_epoch,
                    owner: f.owner(),
                    active,
                })
            };
            if let Err(reason) = work.check(&followup.owner(), head.as_ref()) {
                return Ok(Reserved::WorkConflict(reason));
            }
        } else if followup.project.is_some()
            && self.followup_list().iter().any(|f| {
                f.device == followup.device
                    && f.host == followup.host
                    && f.session_id != followup.session_id
                    && f.project == followup.project
                    && f.conflicts_with_instruction(&followup, at)
            })
        {
            return Ok(Reserved::WorkConflict("matching instruction or issue prefix active or recently completed in another session of this project; follow that session or use a distinct work id for independent work".into()));
        }
        // The same text to the same session under another key is new work
        // that repeats an earlier follow-up: counted, and the first named.
        let mut followup = followup;
        {
            let list = self.followup_list();
            let mut same: Vec<&Followup> = list
                .iter()
                .filter(|f| f.device == followup.device && f.fingerprint == followup.fingerprint)
                .collect();
            same.sort_by_key(|f| (f.accepted_ns, f.created_at));
            followup.outcome.repeats = u32::try_from(same.len()).unwrap_or(u32::MAX);
            followup.outcome.repeat_of = same.first().map(|f| f.id.clone());
        }
        // Its place in its session's order is taken here, under the lock
        // every reservation takes, so it matches the order they were stored.
        followup.accepted_ns =
            u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos()).unwrap_or(0);
        if let Some(storage) = self.storage()? {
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
    pub(super) fn put_followup(&self, followup: &Followup) {
        self.record_followup(followup);
    }

    /// [`Self::put_followup`], and whether it is durably stored (true with
    /// no store at all; false when it is gone).
    fn record_followup(&self, followup: &Followup) -> bool {
        let _transition = self.transition();
        let mut list = self.followup_list();
        let Some(slot) = list.iter_mut().find(|f| f.id == followup.id) else {
            return false;
        };
        // A resend counted while this copy was being moved stays counted,
        // and an alert recorded meanwhile stays as it was recorded.
        let mut followup = followup.clone();
        followup.outcome.resends = followup.outcome.resends.max(slot.outcome.resends);
        outcome::keep_alert(&slot.outcome, &mut followup.outcome);
        let stored = match self.storage() {
            Ok(Some(storage)) => match storage.put_followup(&followup) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, followup = %followup.id, "could not record a follow-up");
                    false
                }
            },
            Ok(None) => true,
            Err(_) => false,
        };
        // An end the store does not have still holds the work there: keep
        // the row as it was, and record the end on a later pass.
        if !stored && slot.work.is_some() && slot.holds_work() && !followup.holds_work() {
            slot.unsaved = Some(Box::new(followup));
            return false;
        }
        let released = stored
            && slot.holds_work()
            && !followup.holds_work()
            && slot.project.is_some()
            && (slot.handed_off() || slot.state == FollowupState::Delivered);
        *slot = followup;
        let released_project = released.then(|| (slot.host.clone(), slot.project.clone()));
        // A confirmed end is a reason to recheck matching instructions
        // promptly. The host still checks the actual paths on every send.
        if let Some((followup_host, followup_project)) = released_project {
            for next in list.iter_mut().filter(|f| {
                f.host == followup_host
                    && f.project == followup_project
                    && f.before_handoff()
                    && f.conflict.is_some()
            }) {
                if let Some(wait) = next.conflict.as_mut() {
                    wait.retry_at = now_unix();
                }
            }
        }
        stored
    }

    /// Only the current device's receipts belong on its board. The most
    /// recent revision need not be the last one still awaiting a reply.
    pub(super) fn work_board(&self, device: &str) -> Value {
        let list = self.followup_list();
        let mut groups = std::collections::BTreeMap::new();
        for row in list.iter().filter(|f| f.device == device) {
            let Some(work) = row.work else { continue };
            let (latest_row, revision, pending) =
                groups
                    .entry(work.id)
                    .or_insert((row, work.revision, 0usize));
            if work.revision > *revision {
                *latest_row = row;
                *revision = work.revision;
            }
            *pending += usize::from(row.holds_work());
        }
        let mut rows: Vec<_> = groups.into_values().collect();
        rows.sort_by_key(|(row, _, pending)| std::cmp::Reverse((*pending > 0, row.accepted_ns)));
        let total = rows.len();
        let items: Vec<_> = rows.into_iter().take(20).map(|(row, _, pending)| json!({
            "work":row.work, "followup_id":row.id, "host":row.host, "session_id":row.session_id,
            "state":row.state, "pending":pending,
        })).collect();
        json!({"total":total,"items":items})
    }

    /// Count a send repeated with a follow-up's own key, durably.
    fn note_resend(&self, id: &str) {
        let _transition = self.transition();
        let mut list = self.followup_list();
        let Some(slot) = list.iter_mut().find(|f| f.id == id) else {
            return;
        };
        slot.outcome.resends = slot.outcome.resends.saturating_add(1);
        if let Ok(Some(storage)) = self.storage() {
            if let Err(error) = storage.put_followup(slot) {
                tracing::warn!(%error, followup = %id, "could not record a follow-up");
            }
        }
    }

    /// Move a `reserving` follow-up on once its accepted line is written:
    /// durably, or it stays `reserving` (and fails at the next start).
    /// `Ok(false)` when it is gone (its device was removed meanwhile);
    /// `Err` when it could not be stored.
    fn promote_followup(&self, followup: &Followup) -> Result<bool, ()> {
        let _transition = self.transition();
        let storage = self.storage().map_err(|_| ())?;
        let mut list = self.followup_list();
        let Some(slot) = list
            .iter_mut()
            .find(|f| f.id == followup.id && f.phase == Some(Phase::Reserving))
        else {
            return Ok(false);
        };
        // A retry counted while its line was written stays counted.
        let mut followup = followup.clone();
        followup.outcome.resends = followup.outcome.resends.max(slot.outcome.resends);
        let followup = &followup;
        if let Some(storage) = storage {
            if let Err(error) = storage.put_followup(followup) {
                tracing::warn!(%error, followup = %followup.id, "could not record a follow-up");
                return Err(());
            }
        }
        *slot = followup.clone();
        Ok(true)
    }

    /// An earlier follow-up to the same session not yet in its mailbox:
    /// it goes first (follow-ups to one session keep their order).
    fn earlier_followup_waiting(&self, followup: &Followup) -> bool {
        let now = now_unix();
        self.followup_list()
            .iter()
            .any(|f| f.goes_before(followup, now))
    }

    /// A `reserving` follow-up whose promotion could not be stored, as it
    /// is now (failed) in memory only: its stored row fails at next start.
    fn fail_reserving_in_memory(&self, failed: &Followup) {
        let _transition = self.transition();
        if let Some(slot) = self
            .followup_list()
            .iter_mut()
            .find(|f| f.id == failed.id && f.phase == Some(Phase::Reserving))
        {
            if slot.work.is_some() {
                slot.unsaved = Some(Box::new(failed.clone()));
                return;
            }
            let resends = slot.outcome.resends;
            *slot = failed.clone();
            slot.outcome.resends = slot.outcome.resends.max(resends);
        }
    }

    /// Follow-ups the reconciler still moves.
    fn open_followups(&self) -> Vec<Followup> {
        let now = now_unix();
        self.followup_list()
            .iter()
            .filter(|f| f.open(now))
            .cloned()
            .collect()
    }

    /// Authorize one hand-off, durably, under the same lock as removing or
    /// limiting a device: the device must still be paired with `operate`,
    /// follow-ups still on, and the follow-up still before hand-off. It is
    /// then `dispatching`, with the pane to read it back through, stored
    /// before anything is sent. `None`: not authorized (revoked and stored
    /// so, gone, moved on, or the store could not be written).
    fn authorize_followup(&self, id: &str, target: &Target, enabled: bool) -> Option<Followup> {
        let _transition = self.transition();
        let storage = self.storage().ok()?;
        let operators: Vec<String> = self
            .registry()
            .devices
            .iter()
            .filter(|d| d.scope == Scope::Operate)
            .map(|d| d.id.clone())
            .collect();
        let mut list = self.followup_list();
        // A host name can reach another machine later. Work still open on
        // the first one is not continued on the second.
        let work = list.iter().find(|f| f.id == id).and_then(|f| f.work);
        let elsewhere = work.is_some_and(|work| {
            list.iter().any(|f| {
                f.id != id
                    && f.work.is_some_and(|other| other.id == work.id)
                    && f.holds_work()
                    && (f.maybe_on_host() || f.state == FollowupState::Delivered)
                    && !f.same_machine(target)
            })
        });
        let slot = list
            .iter_mut()
            .find(|f| f.id == id)
            .filter(|f| f.before_handoff() || f.unconfirmed(now_unix()))?;
        let allowed = enabled && operators.contains(&slot.device);
        let mut next = slot.clone();
        if slot.state == FollowupState::Unknown {
            // Its first send may have landed: what stops another leaves it
            // `unknown`, never failed.
            if !allowed || elsewhere || !next.same_machine(target) {
                return None;
            }
            next.state = FollowupState::Accepted;
            next.provenance = None;
            next.provenance_reason = None;
        }
        if !allowed {
            next.fail(Reason::Revoked, REVOKED);
        } else if now_unix() >= next.expires_at {
            next.fail(Reason::Expired, expired(&next));
        } else if !target.local && target.node.is_none() {
            next.fail(Reason::HostUnsupported, NO_NODE);
        } else if elsewhere || (next.conflict.is_some() && !next.same_machine(target)) {
            // Offered again only to the machine it was first sent to.
            next.fail(Reason::HostRefused, MOVED);
        } else {
            next.phase = Some(Phase::Dispatching);
            next.pane_key = Some(target.key.clone());
            next.node = target.node.clone().filter(|_| !target.local);
            next.local = target.local;
            next.detail = None;
        }
        next.updated_at = now_unix();
        if let Some(storage) = storage {
            if let Err(error) = storage.put_followup(&next) {
                tracing::warn!(%error, followup = %id, "could not record a follow-up hand-off");
                return None;
            }
        }
        *slot = next.clone();
        (next.phase == Some(Phase::Dispatching)).then_some(next)
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn hold_followup_handoffs(&self) -> Arc<HandoffGate> {
        let gate = Arc::new(HandoffGate::default());
        *self
            .followup_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&gate));
        gate
    }

    #[cfg(test)]
    fn handoff_gate(&self) -> Option<Arc<HandoffGate>> {
        self.followup_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn hold_followup_attestations(&self) -> Arc<HandoffGate> {
        let gate = Arc::new(HandoffGate::default());
        *self
            .attest_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&gate));
        gate
    }

    /// Later passes run through; one already held still waits for its release.
    #[cfg(test)]
    pub(in crate::dashboard) fn drop_followup_gates(&self) {
        for gate in [&self.followup_gate, &self.attest_gate] {
            *gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    #[cfg(test)]
    fn attest_gate(&self) -> Option<Arc<HandoffGate>> {
        self.attest_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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
            if let Some(conflict) = &mut followup.conflict {
                conflict.since -= seconds;
                conflict.retry_at -= seconds;
            }
            if let Some(at) = &mut followup.next_check_at {
                *at -= seconds;
            }
        }
    }

    /// Test-only: a follow-up as if accepted (and delivered) `by` seconds
    /// earlier, stored so.
    #[cfg(test)]
    pub(in crate::dashboard) fn age_followup(&self, id: &str, by: i64) {
        let _transition = self.transition();
        let mut list = self.followup_list();
        let Some(followup) = list.iter_mut().find(|f| f.id == id) else {
            return;
        };
        followup.created_at -= by;
        followup.updated_at -= by;
        followup.expires_at -= by;
        followup.delivered_at = followup.delivered_at.map(|at| at - by);
        followup.outcome.silent_since = followup.outcome.silent_since.map(|at| at - by);
        if let Some(alert) = followup.outcome.alert.as_mut() {
            alert.at -= by;
            alert.retry_at -= by;
        }
        if let Ok(Some(storage)) = self.storage() {
            storage.put_followup(followup).unwrap();
        }
    }

    /// Test-only: as if tendd stopped after raising the alert and before
    /// recording that it did: the stored row has no item.
    #[cfg(test)]
    pub(in crate::dashboard) fn forget_alert_item(&self, id: &str) {
        let Some(mut followup) = self.followup(id) else {
            return;
        };
        if let Some(alert) = followup.outcome.alert.as_mut() {
            alert.item = None;
        }
        if let Ok(Some(storage)) = self.storage() {
            storage.put_followup(&followup).unwrap();
        }
    }

    /// Test-only: as if tendd stopped after storing a follow-up expired and
    /// before recording its alert.
    #[cfg(test)]
    pub(in crate::dashboard) fn expire_without_alert(&self, id: &str) {
        let Some(mut followup) = self.followup(id) else {
            return;
        };
        followup.fail(Reason::Expired, EXPIRED);
        self.put_followup(&followup);
    }

    /// Test-only: as if a tendd that predates outcomes (after a downgrade)
    /// expired it and stored it so.
    #[cfg(test)]
    pub(in crate::dashboard) fn expire_as_older(&self, id: &str) {
        let Some(mut followup) = self.followup(id) else {
            return;
        };
        followup.fail(Reason::Expired, EXPIRED);
        if let Ok(Some(storage)) = self.storage() {
            storage.put_followup_as_older(&followup).unwrap();
        }
    }

    /// Test-only: a row as a tendd that predates outcomes stored it.
    #[cfg(test)]
    pub(in crate::dashboard) fn untrack_followup(&self, id: &str) {
        let Some(mut followup) = self.followup(id) else {
            return;
        };
        followup.outcome = outcome::Outcome::default();
        self.put_followup(&followup);
    }

    /// Test-only: every wait (a conflict's retry, a read-back) is over now.
    #[cfg(test)]
    pub(in crate::dashboard) fn followups_due(&self) {
        let now = now_unix();
        for followup in self.followup_list().iter_mut() {
            if let Some(conflict) = &mut followup.conflict {
                conflict.retry_at = conflict.retry_at.min(now);
            }
            followup.next_check_at = None;
            if let Some(alert) = followup.outcome.alert.as_mut() {
                alert.retry_at = alert.retry_at.min(now);
            }
        }
    }
}

/// Test-only: holds a hand-off between its audit line and its
/// authorization.
#[cfg(test)]
#[derive(Default)]
pub(in crate::dashboard) struct HandoffGate {
    pub(in crate::dashboard) reached: tokio::sync::Notify,
    pub(in crate::dashboard) release: tokio::sync::Notify,
}

const NO_NODE: &str = "that host reports no Fleet node identity, so a follow-up cannot be bound to that machine; upgrade it. Nothing was sent";

const EXPIRED: &str = "the session did not become idle within 6 hours; nothing was sent";

const CONFLICT_EXPIRED: &str = "another agent's open work on that host held the files this session would change for 6 hours; nothing was sent";

/// A follow-up waiting on a conflict, for the device: no paths and no other
/// request's id (the device may not see them).
const CONFLICT_WAIT: &str = "another agent's open work on that host holds files this session would change; nothing was delivered yet. Tend offers it again by itself (conflict.next_retry_at) until expires_at: do not send it again. Read it with get_followup, or repeat the send with the same idempotency_key.";

/// Waiting for an earlier follow-up to the same session to go first.
const BEHIND: &str = "an earlier follow-up to this session goes first";

const MOVED: &str = "that host name now reaches another machine; nothing more was sent";

fn expired(followup: &Followup) -> &'static str {
    if followup.conflict.is_some() {
        CONFLICT_EXPIRED
    } else {
        EXPIRED
    }
}

/// `first · 2^(n-1)`, at most `most`, of which the second half is random
/// (equal jitter), so waits that began together do not end together.
fn backoff(n: u32, (first, most): (i64, i64)) -> i64 {
    let full = first
        .saturating_mul(1_i64 << n.saturating_sub(1).min(20))
        .min(most);
    let half = full / 2;
    let random = uuid::Uuid::new_v4().as_u128() % (u128::try_from(half).unwrap_or(0) + 1);
    full - half + i64::try_from(random).unwrap_or(0)
}

/// How a refused first hand-off ends its reason.
const NOT_DELIVERED: &str = "; nothing was delivered";

const REVOKED: &str =
    "the device lost operate access or follow-ups were turned off before it was sent";

/// Where an authorized hand-off goes: the pane, and the machine: this one
/// (`local`, through the local Fleet manager) or one remote node.
pub(in crate::dashboard) struct Target {
    key: PaneKey,
    node: Option<crate::fleet::NodeId>,
    local: bool,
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
            // C1 introducers start sequences too: CSI, then the string
            // forms DCS, SOS, OSC, PM and APC (payload and all).
            '\u{9b}' => skip_until_final(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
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
        // OSC, DCS, SOS, PM, APC.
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

/// A string sequence's payload (OSC, DCS, SOS, PM, APC) up to BEL or ST,
/// or to the end of the text when it is never closed.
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

#[allow(clippy::struct_excessive_bools)] // independent facts from one snapshot row
struct Live {
    /// The machine behind the alias now, when Fleet knows it.
    node: Option<crate::fleet::NodeId>,
    /// This dashboard's own machine.
    local: bool,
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
    // A relay that just reconnected holds an empty placeholder until its
    // first snapshot: that says nothing about which sessions are there.
    if !host.local && remote.revision == 0 && remote.agents.is_empty() && remote.panes.is_empty() {
        return Located::Unknown;
    }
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
            node: host.node_id.clone(),
            local: host.local,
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

/// Whether a follow-up can reach this session, in a few words, for the
/// agent rows and captures a remote client reads (the gate and scope are
/// the caller's to check).
pub(in crate::dashboard) fn availability(
    snapshot: &crate::fleet::FleetSnapshot,
    host: &str,
    session: &str,
) -> String {
    match locate(snapshot, host, session, None) {
        Located::Live(live) if !live.reachable => {
            "available: kept until the host reconnects".into()
        }
        Located::Live(live) if !live.pinned => {
            "unavailable: that host's tend cannot address one session; upgrade it".into()
        }
        Located::Live(live) if live.idle => "available: it is idle, delivered now".into(),
        Located::Live(_) => "available: delivered when it is next idle".into(),
        Located::Gone {
            replacement: Some(next),
            ..
        } => format!("unavailable: the session was replaced by {next}"),
        Located::Gone { .. } => "unavailable: the session ended".into(),
        Located::NotControl => "unavailable: the host is not in control mode".into(),
        Located::NoHost => "unavailable: no such host".into(),
        Located::Unknown => "unavailable: the host is unreachable".into(),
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

pub(super) fn rfc3339(at: i64) -> Option<String> {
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
    if let Some(work) = followup.work {
        out["work"] = json!(work);
        out["holds_work"] = json!(followup.holds_work());
    }
    if let Some(phase) = followup.phase {
        out["phase"] = json!(phase);
    }
    if followup.before_handoff() {
        out["expires_at"] = json!(rfc3339(followup.expires_at));
        if let Some(conflict) = followup.conflict {
            if followup.phase == Some(Phase::QueuedUntilIdle) {
                out["phase"] = json!("waiting_on_conflict");
            }
            // Past its wait it goes when the session is next idle.
            let now = now_unix();
            out["conflict"] = json!({
                "waiting_since": rfc3339(conflict.since),
                "attempts": conflict.attempts,
                "next_retry_at": rfc3339(conflict.retry_at.max(now)),
                "waits_for_idle": now >= conflict.retry_at,
            });
        }
    }
    if followup.maybe_on_host() || followup.state == FollowupState::Delivered {
        out["request_id"] = json!(followup.request_id());
    }
    if let Some(at) = followup.delivered_at {
        out["delivered_at"] = json!(rfc3339(at));
    }
    if let Some(reason) = followup.reason {
        out["reason"] = json!(reason);
    }
    if let Some(provenance) = followup.provenance {
        out["provenance"] = json!(provenance);
    }
    if let Some(why) = &followup.provenance_reason {
        out["provenance_reason"] = json!(why);
    }
    if let Some(detail) = &followup.detail {
        // An older tendd stored the host's whole overlap message.
        out["detail"] =
            json!(crate::collaboration::refusal::redact_overlap_detail(detail).unwrap_or(detail));
    }
    if let Some(handoff) = handoff(followup) {
        out["handoff"] = handoff;
    }
    outcome::describe(followup, now_unix(), &mut out);
    out
}

fn answer(state: &AppState, followup: &Followup) -> Response {
    let status = match followup.state {
        FollowupState::Delivered => StatusCode::OK,
        FollowupState::Accepted | FollowupState::Unknown => StatusCode::ACCEPTED,
        FollowupState::Failed => StatusCode::CONFLICT,
    };
    (status, Json(shown(state, followup))).into_response()
}

/// The view, plus where its owner alert would go: `your_turn`, or `off`
/// while this dashboard's mailbox is off (the alert then stays recorded
/// here, unraised, until it is on).
pub(in crate::dashboard) fn shown(state: &AppState, followup: &Followup) -> Value {
    let mut out = view(followup);
    if followup.outcome.tracked {
        out["owner_alerts"] = json!(if state.collaboration.enabled() {
            "your_turn"
        } else {
            "off"
        });
    }
    out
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
/// never the text. The session is named only if it was found when this was
/// sent (its pane or folder was recorded then): otherwise it, and always the
/// key, is whatever the device sent, so only a fingerprint is kept.
fn line(state: &AppState, action: &str, followup: &Followup) -> Value {
    use crate::dashboard::audit_names::{kept_if, key};
    let found = followup.pane.is_some() || followup.project.is_some();
    let mut entry = actor(state, &followup.device);
    entry["action"] = json!(action);
    entry["followup"] = json!(followup.id);
    entry["key_fingerprint"] = json!(key(&followup.device, &followup.key));
    entry["host"] = json!(kept_if(true, "host", &followup.host));
    entry["session_id"] = json!(kept_if(found, "session_id", &followup.session_id));
    entry["state"] = json!(followup.state);
    entry["phase"] = json!(followup.phase);
    entry["reason"] = json!(followup.reason);
    entry["text_bytes"] = json!(followup.text_bytes);
    if let Some(conflict) = followup.conflict {
        entry["conflict_attempts"] = json!(conflict.attempts);
    }
    if followup.maybe_on_host() || followup.state == FollowupState::Delivered {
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
        FollowupState::Accepted
            if followup.conflict.is_some() && followup.phase == Some(Phase::QueuedUntilIdle) =>
        {
            "device_followup_waiting_on_conflict"
        }
        FollowupState::Accepted => "device_followup_accepted",
        FollowupState::Delivered => "device_followup_delivered",
        FollowupState::Failed => "device_followup_failed",
        FollowupState::Unknown => "device_followup_unknown",
    };
    super::routes::audit_entry(state, line(state, action, followup)).await;
}

/// Store and audit a change, if there was one.
/// `read`: this pass looked its request up on its host (`Some`), and
/// whether the host answered.
/// `unconfirmed_since`: when the last send nobody confirmed was, if a later
/// offer was refused. The refusal is an answer, so it does not hold later
/// follow-ups, or keep the text, any longer.
async fn settle(
    state: &AppState,
    before: &Followup,
    mut after: Followup,
    read: Option<bool>,
    unconfirmed_since: Option<i64>,
) -> Followup {
    let now = now_unix();
    // A no-reply or unconfirmed alert is judged only right after a lookup:
    // what it would report may have changed while tendd was stopped.
    // A session first seen gone now is waited for from now on.
    let just_gone = after.state == FollowupState::Unknown
        && after.reason.is_some()
        && after.reason != before.reason;
    if !just_gone {
        outcome::flag(&mut after, now, read);
    }
    if &after == before {
        return after;
    }
    // A read-back that only moved its own schedule changed nothing a
    // device sees, nor how long an `unknown` one is still asked about.
    // Nor did recording its alert or its host's silence, or dropping its
    // text (which must not reopen an `unknown` one's read-backs or order
    // hold).
    let mut rescheduled = Followup {
        next_check_at: before.next_check_at,
        checks: before.checks,
        text: before.text.clone(),
        ..after.clone()
    };
    rescheduled.outcome.alert.clone_from(&before.outcome.alert);
    rescheduled.outcome.final_read = before.outcome.final_read;
    rescheduled.outcome.silent_since = before.outcome.silent_since;
    if &rescheduled != before {
        after.updated_at = unconfirmed_since.unwrap_or_else(now_unix);
    }
    // Its text goes when it may not be offered again, not a backoff later.
    if after.state == FollowupState::Unknown && after.text.is_some() {
        let until = after.updated_at + UNKNOWN_HOLDS_ORDER;
        after.next_check_at = after.next_check_at.map(|at| at.min(until));
    }
    state.devices.put_followup(&after);
    if let Some(kept) = state
        .devices
        .followup(&after.id)
        .filter(|kept| kept.unsaved.is_some())
    {
        return kept;
    }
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
    work: Option<Work>,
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
        Ok(followup) => answer(&state, &followup),
        Err((status, message)) => {
            let names = AuditNames::read(&state, status).await;
            let host = names.shown("host", &body.host).await;
            super::routes::audit_entry(&state, refused(status, &message, Some(&host))).await;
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
        return if found.fingerprint == print && found.work == body.work {
            state.devices.note_resend(&found.id);
            let found = state.devices.followup(&found.id).unwrap_or(found);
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
    let mut followup = new_followup(device, body, key, print, text, located)?;
    // Stored as `reserving` until its accepted line is written: nothing
    // moves it before that.
    let queued = followup.phase.replace(Phase::Reserving);
    if followup.settled() {
        followup.phase = None;
    }
    let followup = match state.devices.reserve_followup(followup) {
        Ok(Reserved::New(followup)) => followup,
        Ok(Reserved::Replay(found)) => {
            state.devices.note_resend(&found.id);
            return Ok(state.devices.followup(&found.id).unwrap_or(found));
        }
        Ok(Reserved::WorkConflict(reason)) => return Err((StatusCode::CONFLICT, reason)),
        Ok(Reserved::Conflict) => {
            return Err((
                StatusCode::CONFLICT,
                "this idempotency_key was used for another follow-up".into(),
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
    // Admitted in its own task: a caller that goes away mid-audit does not
    // leave it `reserving` (which would hold its session's order).
    let admitting = tokio::spawn({
        let state = state.clone();
        async move { admit(&state, followup, queued).await }
    });
    admitting.await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "the follow-up could not be admitted; read it back with the same idempotency_key"
                .into(),
        )
    })
}

/// Write the accepted line, then let the follow-up move: until then it is
/// `reserving`, and nothing sends it.
async fn admit(state: &AppState, followup: Followup, queued: Option<Phase>) -> Followup {
    let mut written = followup.clone();
    if !written.settled() {
        written.phase = queued;
    }
    let entry = line(
        state,
        if written.settled() {
            "device_followup_failed"
        } else {
            "device_followup_accepted"
        },
        &written,
    );
    let mut next = written;
    if !crate::dashboard::decisions::try_audit(state.decision_audit.as_ref(), entry).await {
        next.fail(
            Reason::AuditUnavailable,
            "the audit could not be written; nothing was sent",
        );
    }
    if next == followup {
        return followup;
    }
    next.updated_at = now_unix();
    if followup.settled() {
        // Already failed when stored; the audit failed too.
        state.devices.put_followup(&next);
        return next;
    }
    match state.devices.promote_followup(&next) {
        Ok(true) => {}
        Ok(false) => {
            // Removed while its line was written: never sent.
            next.fail(Reason::Revoked, REVOKED);
            return next;
        }
        Err(()) => {
            // Still `reserving` in the store, so never sent; it fails at
            // the next start. Failed here now too, so it does not hold
            // its session's order until then.
            next.fail(
                Reason::AuditUnavailable,
                "the device store could not be written; nothing was sent",
            );
            state.devices.fail_reserving_in_memory(&next);
            return state.devices.followup(&next.id).unwrap_or(next);
        }
    }
    if next.settled() {
        return next;
    }
    advance(state, &next.id, Some(DELIVERY_WAIT))
        .await
        .unwrap_or(next)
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
        work: body.work,
        // A short one ("continue") says nothing about being the same work.
        text_digest: (text.trim().chars().count() >= turn_offer::SAME_TEXT_LEAST)
            .then(|| self::fingerprint(&device.id, "", &text)),
        issue_digest: turn_offer::issue_key(&text)
            .filter(|id| text.trim_start().starts_with(*id))
            .map(|id| self::fingerprint(&device.id, "issue", id)),
        unsaved: None,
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
        node: None,
        local: false,
        text_bytes: text.len(),
        text: Some(text),
        created_at: at,
        updated_at: at,
        delivered_at: None,
        expires_at: at + TTL,
        provenance: None,
        provenance_reason: None,
        conflict: None,
        next_check_at: None,
        checks: 0,
        accepted_ns: u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos())
            .unwrap_or(0),
        outcome: outcome::Outcome {
            tracked: true,
            ..outcome::Outcome::default()
        },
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

/// When to read a send its host says it does not have again, once its resend
/// window has shut.
fn next_absent_read(followup: &Followup, now: i64) -> i64 {
    let last = followup.updated_at + outcome::LATE_REPLY_KEPT;
    // A send with no work owner cannot be offered again after expiry. After
    // a day, a definite miss is read once a day until the final read: a send
    // that still arrives late is seen within a day. Assigned work, held
    // requests and silent hosts keep their checks.
    let day = UNKNOWN_KEPT_ASKING;
    let first_day = followup.updated_at + day;
    if followup.work.is_none()
        && followup.outcome.tracked
        && followup.reason.is_none()
        && followup.text.is_none()
        && now >= followup.expires_at
        && now >= first_day
        && followup.checks >= 2
    {
        return (now + day).min(last);
    }
    let next = now + backoff(1, (6 * 3600, 6 * 3600));
    // Do not delay the first unconfirmed alert past its deadline.
    if now < first_day {
        next.min(first_day)
    } else {
        next.min(last)
    }
}

/// Move one open follow-up as far as it can go now; `None` if another task
/// is on it or it is gone. `wait` (a send to an idle session) also waits
/// that long for the host to report delivery.
async fn advance(state: &AppState, id: &str, wait: Option<Duration>) -> Option<Followup> {
    let _busy = busy(&state.devices, id)?;
    let mut before = state.devices.followup(id)?;
    let now = now_unix();
    if !before.open(now) {
        return Some(before);
    }
    if let Some(end) = before.unsaved.take() {
        if state.devices.record_followup(&end) {
            record(state, &end).await;
        }
        return state.devices.followup(id);
    }
    let fleet = state.fleet.as_ref()?;
    let mut after = before.clone();
    // The host answered about its request this pass.
    let mut read = None;
    let mut unconfirmed_since = None;
    // A delivered one is only ever read back, never handed off again.
    if after.maybe_on_host()
        || after.state == FollowupState::Delivered
        || outcome::reading(&after, now)
    {
        if before.next_check_at.is_some_and(|at| now < at) {
            return Some(before);
        }
        let (said, absent) = follow(fleet, &mut after, hub_node(state).as_ref()).await;
        read = Some(said);
        schedule_check(&before, &mut after);
        // Once the resend window has shut, repeated authoritative misses
        // need sparse reconciliation only. Preserve the late reply window.
        if absent
            && after.state == FollowupState::Unknown
            && after.next_check_at.is_some()
            && now - after.updated_at >= UNKNOWN_HOLDS_ORDER
        {
            after.next_check_at = Some(next_absent_read(&after, now));
        }
        let schedule = (after.checks, after.next_check_at);
        let sent = before.updated_at;
        if let Some(authorized) = offer_again(state, fleet, &mut after, absent).await {
            let text = authorized.text.clone();
            before = authorized;
            dispatch(state, fleet, &mut after).await;
            if still_unknown(&mut after, text) {
                unconfirmed_since = Some(sent);
            }
            // Unconfirmed again: asked about, and offered, ever less often.
            (after.checks, after.next_check_at) = if after.state == FollowupState::Unknown {
                schedule
            } else {
                (0, None)
            };
        }
    } else {
        let snapshot = fleet.store.snapshot_selected(None).await;
        let located = locate(
            &snapshot,
            &after.host,
            &after.session_id,
            after.pane.as_deref(),
        );
        if let Some(target) = ready(state, &mut after, located) {
            match hand_off(state, &mut after, &target).await {
                // Authorized: that is the state the hand-off line already
                // recorded, and what the send then changes.
                Some(authorized) => {
                    before = authorized;
                    dispatch(state, fleet, &mut after).await;
                }
                None => {
                    if let Some(now) = state.devices.followup(id) {
                        if now.settled() {
                            // Revoked while it waited: stored so already.
                            after = now;
                        }
                    }
                }
            }
        }
    }
    if let Some(wait) = wait {
        let until = tokio::time::Instant::now() + wait;
        while after.handed_off() && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if let Lookup::Found(request) = lookup(fleet, &after).await {
                read_back(&mut after, &request, hub_node(state).as_ref());
            }
        }
    }
    Some(settle(state, &before, after, read, unconfirmed_since).await)
}

/// Whether a follow-up not yet handed off may go now: the pane to send it
/// through (and the machine behind the host now), or `None` after setting
/// why it waits or failed.
fn ready(state: &AppState, followup: &mut Followup, located: Located) -> Option<Target> {
    let device = state
        .devices
        .list()
        .into_iter()
        .find(|d| d.id == followup.device);
    if !state.config.allow_session_followup || device.is_none_or(|d| d.scope != Scope::Operate) {
        followup.fail(Reason::Revoked, REVOKED);
        return None;
    }
    if now_unix() >= followup.expires_at {
        followup.fail(Reason::Expired, expired(followup));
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
        Located::Live(live) if !live.local && live.node.is_none() => {
            followup.fail(Reason::HostUnsupported, NO_NODE);
            None
        }
        Located::Live(live) => {
            followup.phase = Some(Phase::QueuedUntilIdle);
            if followup
                .conflict
                .is_some_and(|conflict| now_unix() < conflict.retry_at)
            {
                return None;
            }
            if state.devices.earlier_followup_waiting(followup) {
                if followup.conflict.is_none() {
                    followup.detail = Some(BEHIND.into());
                }
                return None;
            }
            if followup.detail.as_deref() == Some(BEHIND) {
                followup.detail = None;
            }
            let (node, local) = (live.node, live.local);
            live.idle
                .then_some(live.key)
                .flatten()
                .map(|key| Target { key, node, local })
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

/// A hand-off nobody confirmed, and whose host (the machine it was
/// authorized for) now says it has no such request: authorize it once more,
/// as any hand-off is, or leave it `unknown`. It keeps its id, so its host's
/// mailbox holds one request however late the first send commits. Its text
/// is dropped once later follow-ups may pass it ([`UNKNOWN_HOLDS_ORDER`]).
async fn offer_again(
    state: &AppState,
    fleet: &crate::fleet::FleetRuntime,
    followup: &mut Followup,
    absent: bool,
) -> Option<Followup> {
    if !followup.unconfirmed(now_unix()) {
        if followup.state == FollowupState::Unknown {
            followup.text = None;
        }
        return None;
    }
    if !absent {
        return None;
    }
    let snapshot = fleet.store.snapshot_selected(None).await;
    let located = locate(
        &snapshot,
        &followup.host,
        &followup.session_id,
        followup.pane.as_deref(),
    );
    let mut again = followup.clone();
    again.state = FollowupState::Accepted;
    again.phase = Some(Phase::QueuedUntilIdle);
    // Access, the switch, the session and its idleness, checked afresh. What
    // stops it here does not make the first send a failure.
    let target = ready(state, &mut again, located)?;
    if !followup.same_machine(&target) {
        return None;
    }
    let authorized = hand_off(state, &mut again, &target).await?;
    *followup = again;
    Some(authorized)
}

/// What another offer may conclude: that its host has the request, or
/// nothing. A refusal (access removed since, another agent's hold, the
/// host's no) speaks for that offer only; the first send may still commit,
/// so the follow-up stays `unknown` and is read back. Returns whether the
/// offer was refused.
fn still_unknown(followup: &mut Followup, text: Option<String>) -> bool {
    let waits = followup.before_handoff();
    if !waits && followup.state != FollowupState::Failed {
        return false;
    }
    let said = followup.detail.take().unwrap_or_default();
    let refused = if waits {
        "another agent's open work on that host holds files this session would change"
    } else {
        // True of that offer, not of the first send.
        said.trim_end_matches(NOT_DELIVERED)
    };
    unknown(
        followup,
        &format!("an earlier send was not confirmed and may still arrive; another was not taken: {refused}"),
    );
    followup.phase = Some(Phase::Dispatching);
    followup.reason = None;
    followup.conflict = None;
    // Another agent's hold may end; any other refusal is final.
    followup.text = text.filter(|_| waits);
    true
}

/// Audit the hand-off, then authorize it against the device as it is now
/// (after the audit line, under the lock that removes or limits devices).
/// `Some`: authorized and stored as `dispatching`; `after` is that too.
async fn hand_off(state: &AppState, after: &mut Followup, target: &Target) -> Option<Followup> {
    let mut intent = line(state, "device_followup_handoff", after);
    intent["pane"] = json!(target.key.pane_id);
    if !crate::dashboard::decisions::try_audit(state.decision_audit.as_ref(), intent).await {
        after.detail = Some("the audit could not be written; will retry".into());
        return None;
    }
    #[cfg(test)]
    if let Some(gate) = state.devices.handoff_gate() {
        gate.reached.notify_one();
        gate.release.notified().await;
    }
    let authorized =
        state
            .devices
            .authorize_followup(&after.id, target, state.config.allow_session_followup)?;
    *after = authorized.clone();
    Some(authorized)
}

/// The mailbox request an unverified follow-up becomes
/// ([`crate::owner_attestation::followup_request`]): the person's
/// instruction to the session that already owns its folder, an ordinary
/// execute request that expects a reply, so it takes the normal reservation
/// path and never overrides another agent's hold. The follow-up is
/// delivered once it is claimed or woken; its reply is then read back
/// ([`super::followup_outcome`]), never waited on by the send. A verified one is built by the host's daemon from the same
/// function, with its verified sender in the body.
fn followup_request(dispatch_id: &str, label: &str, text: &str) -> NewRequest {
    crate::owner_attestation::followup_request(
        dispatch_id,
        format!("Follow-up from the person, sent through {label}:\n\n{text}"),
    )
}

/// How a follow-up is handed off: attested, or as today's console message
/// and why. Chosen before anything is sent; a refused attestation is never
/// resent unverified.
enum Route {
    Attested(Box<FleetOperation>),
    Unverified(&'static str),
    /// The device lost `operate` after the hand-off was authorized.
    Revoked,
}

/// The attested route, when this dashboard has a hub key and the host is
/// this machine, or a host whose relay verifies attestations and trusts
/// this hub. The attestation is signed while the device still holds
/// `operate`, under the device lock.
fn route(
    state: &AppState,
    hosts: &[FleetHostSnapshot],
    followup: &Followup,
    key: &PaneKey,
    text: &str,
) -> Route {
    use crate::owner_attestation as oa;
    let Some(paths) = state.owner_trust.as_deref() else {
        return Route::Unverified("hub_key_unavailable");
    };
    let Ok(hub_node) = crate::fleet::load_or_create_node_id(&paths.node_id) else {
        return Route::Unverified("hub_key_unavailable");
    };
    let audience = if followup.local {
        hub_node.clone()
    } else {
        let Some(node) = followup.node.clone() else {
            return Route::Unverified("host_unsupported");
        };
        let Some(host) = hosts.iter().find(|host| {
            !host.local && host.alias == followup.host && host.node_id.as_ref() == Some(&node)
        }) else {
            return Route::Unverified("host_unsupported");
        };
        if !host
            .capabilities
            .iter()
            .any(|capability| capability == oa::FLEET_FOLLOWUP_CAPABILITY)
        {
            return Route::Unverified("host_unsupported");
        }
        if !host.trusted_hubs.contains(&hub_node) {
            return Route::Unverified("hub_not_trusted");
        }
        node
    };
    let Ok(hub) = oa::HubKey::load_or_create(paths) else {
        return Route::Unverified("hub_key_unavailable");
    };
    let issuer_label = crate::fleet::local_hostname().unwrap_or_else(|| "this dashboard".into());
    let input = oa::FollowupInput {
        session: followup.session_id.clone(),
        dispatch_id: followup.id.clone(),
        text: text.to_owned(),
    };
    let signed = state.devices.attest_operate(&followup.device, |device| {
        let now = now_unix();
        let owner = device
            .approved_by
            .email
            .clone()
            .or_else(|| device.approved_by.subject.clone())
            .unwrap_or_else(|| format!("the dashboard {} holder", device.approved_by.credential));
        Some(hub.sign(&oa::Claims {
            v: oa::VERSION,
            op: oa::AttestedOp::Followup,
            jti: input.dispatch_id.clone(),
            issuer_node: hub_node.clone(),
            issuer_label: issuer_label.clone(),
            audience_node: audience.clone(),
            device_id: device.id.clone(),
            device_label: Device::label(&device.name, &device.id),
            owner,
            scope: device.scope.as_str().to_owned(),
            iat: now,
            exp: now + oa::LIFETIME_SECS,
            request_id: input.dispatch_id.clone(),
            session: Some(input.session.clone()),
            content_sha256: oa::content_digest(&input.text),
            scope_sha256: None,
            decision: None,
            generation: None,
        }))
    });
    // The device lost `operate` since it was authorized: nothing is sent.
    let Some(attestation) = signed else {
        return Route::Revoked;
    };
    Route::Attested(Box::new(FleetOperation::CollaborationFollowupAttested {
        pane: key.clone(),
        input,
        attestation,
    }))
}

/// Send an authorized follow-up into its session's mailbox on its host,
/// pinned to that session, under its stable `dispatch_id`, once. Only the
/// host's own answer settles it here: its request (handed off or
/// delivered) or its refusal (failed). Anything else (an error, a timeout,
/// an answer without the request) may still have committed there, so it is
/// `unknown` and read back later ([`offer_again`] is the only other send).
async fn dispatch(state: &AppState, fleet: &crate::fleet::FleetRuntime, followup: &mut Followup) {
    let (Some(text), Some(key)) = (followup.text.take(), followup.pane_key.clone()) else {
        unknown(followup, "the hand-off lost its text or pane; not sent");
        return;
    };
    #[cfg(test)]
    if let Some(gate) = state.devices.attest_gate() {
        gate.reached.notify_one();
        gate.release.notified().await;
    }
    let hosts = fleet.store.snapshot_selected(None).await.hosts;
    let mut chosen = route(state, &hosts, followup, &key, &text);
    if matches!(chosen, Route::Unverified("hub_not_trusted")) {
        // The host's trust list may have changed since its last snapshot
        // (an enrolment on a long-lived connection): look once more.
        let _ = on_node(fleet, followup, FleetOperation::Refresh, READ_TIMEOUT).await;
        let hosts = fleet.store.snapshot_selected(None).await.hosts;
        chosen = route(state, &hosts, followup, &key, &text);
    }
    let operation = match chosen {
        Route::Attested(operation) => {
            followup.provenance = Some(Provenance::Pending);
            followup.provenance_reason = None;
            *operation
        }
        Route::Revoked => {
            followup.fail(Reason::Revoked, REVOKED);
            return;
        }
        Route::Unverified(why) => {
            // Every route rechecks `operate` under the device lock, as the
            // attested one does when it signs.
            if state
                .devices
                .attest_operate(&followup.device, |_| Some(()))
                .is_none()
            {
                followup.fail(Reason::Revoked, REVOKED);
                return;
            }
            followup.provenance = Some(Provenance::Unverified);
            followup.provenance_reason = Some(why.to_owned());
            let label = actor(state, &followup.device)["by"]
                .as_str()
                .unwrap_or("a paired device")
                .to_owned();
            FleetOperation::CollaborationSend {
                pane: key,
                request: Box::new(followup_request(&followup.id, &label, &text)),
                session: Some(followup.session_id.clone()),
            }
        }
    };
    let hub = hub_node(state);
    match on_node(fleet, followup, operation, SEND_TIMEOUT).await {
        Ok(result) if result.accepted => match result.collaboration_request {
            Some(request) if is_ours(followup, &request) => {
                read_back(followup, &request, hub.as_ref());
            }
            Some(_) => unknown(
                followup,
                "the host answered with another request; not sent again",
            ),
            None => unknown(followup, "the host accepted it without returning its request"),
        },
        Ok(result) => followup.fail(
            Reason::HostRefused,
            format!(
                "the host refused it ({}){NOT_DELIVERED}",
                line_of(result.message.as_deref().unwrap_or("no reason given"))
            ),
        ),
        // The host's mailbox refused it before storing anything: definite.
        // Another agent's hold may end, so it waits; never past it.
        Err(error) => match SendRefusal::from_fleet_error(&error) {
            Some(SendRefusal::PathOverlap) => {
                // Routed (and signed, if attested) afresh when offered again.
                followup.provenance = None;
                followup.provenance_reason = None;
                wait_on_conflict(followup, text);
            }
            Some(SendRefusal::ExecuteUnreserved) => followup.fail(
                Reason::HostRefused,
                format!("the host could not reserve the files this session would change (it may not know the session's folder yet){NOT_DELIVERED}"),
            ),
            None => {
                // The host's words stay out of what a device reads: they
                // may name another agent's request or paths.
                tracing::info!(followup = %followup.id, error = %line_of(&error), "a follow-up hand-off was not confirmed");
                unknown(
                    followup,
                    "the host did not confirm the hand-off; it may still arrive. Tend asks the host, and offers it again only if the host never got it",
                );
                // A refused attestation is an answer, not a lost one.
                if !error.contains(crate::owner_attestation::REFUSED) {
                    followup.text = Some(text);
                }
            }
        },
    }
}

/// The host refused the hand-off for another agent's hold on the same
/// files: back to waiting before hand-off, with the text it was sent with,
/// to be offered again after a growing, jittered wait (never past its
/// expiry). Its id, key, session and machine stay as they were.
fn wait_on_conflict(followup: &mut Followup, text: String) {
    let now = now_unix();
    let attempts = followup.conflict.map_or(0, |c| c.attempts) + 1;
    let since = followup.conflict.map_or(now, |c| c.since);
    // The last try comes a minute before the expiry, not with it.
    let last = match followup.expires_at - 60 {
        early if early > now => early,
        _ => followup.expires_at,
    };
    let retry_at = (now + backoff(attempts, (CONFLICT_FIRST, CONFLICT_MOST))).min(last);
    followup.conflict = Some(ConflictWait {
        since,
        attempts,
        retry_at,
    });
    followup.text = Some(text);
    followup.phase = Some(Phase::QueuedUntilIdle);
    followup.detail = Some(CONFLICT_WAIT.into());
}

/// When a follow-up on its host is read back next: at once after its state
/// changed, then after a growing wait (longer for `unknown`), so one the
/// host cannot place is not asked about every tick for a day.
fn schedule_check(before: &Followup, after: &mut Followup) {
    let awaiting = outcome::reading(after, now_unix());
    if !after.open(now_unix()) || !(after.maybe_on_host() || awaiting) {
        after.next_check_at = None;
        after.checks = 0;
        return;
    }
    if (after.state, after.phase) != (before.state, before.phase) {
        after.checks = 0;
    }
    after.checks = after.checks.saturating_add(1);
    let waits = if after.state == FollowupState::Unknown {
        UNKNOWN_CHECKS
    } else if awaiting {
        outcome::REPLY_CHECKS
    } else {
        HANDED_OFF_CHECKS
    };
    after.next_check_at = Some(now_unix() + backoff(after.checks, waits));
}

/// A Fleet command for this follow-up's host, on the machine it was
/// authorized for: this one, or that remote node and no other.
async fn on_node(
    fleet: &crate::fleet::FleetRuntime,
    followup: &Followup,
    operation: FleetOperation,
    timeout: Duration,
) -> Result<crate::fleet::FleetCommandResult, String> {
    match &followup.node {
        Some(node) if !followup.local => {
            fleet
                .execute_on_node(followup.host.clone(), node.clone(), operation, timeout)
                .await
        }
        // The local Fleet manager serves only this machine, and refuses a
        // node-pinned command.
        _ if followup.local => {
            fleet
                .execute(followup.host.clone(), operation, timeout)
                .await
        }
        _ => Err("no Fleet node is recorded for this remote host; not sent".into()),
    }
}

/// A host's words worth keeping: one line, bounded.
fn line_of(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(300).collect()
}

/// What the host says about the follow-up's mailbox request.
enum Lookup {
    Found(Box<crate::collaboration::CollaborationRequest>),
    /// The host answered that it has no such request.
    Absent,
    /// No answer that says either.
    Unreachable,
}

/// Read the host mailbox request back by its stable id.
async fn lookup(fleet: &crate::fleet::FleetRuntime, followup: &Followup) -> Lookup {
    let Some(pane) = followup.pane_key.clone() else {
        return Lookup::Unreachable;
    };
    let request_id = followup.request_id();
    let get = |peek| FleetOperation::CollaborationGet {
        pane: pane.clone(),
        request_id: request_id.clone(),
        peek,
        device: false,
    };
    // A reply is the person's to read: never marked read from here, except
    // through a relay too old for a non-acknowledging read.
    let mut read = on_node(fleet, followup, get(true), READ_TIMEOUT).await;
    if read
        .as_ref()
        .is_err_and(|error| error.contains(crate::fleet::DEVICE_DECISION_REFUSED))
    {
        read = on_node(fleet, followup, get(false), READ_TIMEOUT).await;
    }
    let absent = |message: &str| message.contains(&format!("request not found: {request_id}"));
    match read {
        Ok(result) => match result.collaboration_request {
            Some(request) if is_ours(followup, &request) => Lookup::Found(request),
            None if result.message.as_deref().is_some_and(absent) => Lookup::Absent,
            _ => Lookup::Unreachable,
        },
        Err(error) if absent(&error) => Lookup::Absent,
        Err(_) => Lookup::Unreachable,
    }
}

/// What the host's request says: delivered once a wake reached the session
/// (`notified_at`) or it took the request itself (`claimed_at`); failed if
/// the mailbox closed it before either; otherwise waiting in the mailbox.
fn observe(followup: &mut Followup, request: &crate::collaboration::CollaborationRequest) {
    followup.text = None;
    // Its session was gone at an earlier look; this one judges again.
    followup.reason = None;
    followup.replacement_session_id = None;
    // A reply the agent wrote shows it read the request, even unclaimed.
    let replied = || {
        request
            .reply
            .as_ref()
            .filter(|reply| outcome::from_agent(request, reply))
            .map(|reply| reply.at)
    };
    if let Some(at) = request.notified_at.or(request.claimed_at).or_else(replied) {
        followup.state = FollowupState::Delivered;
        followup.phase = None;
        followup.delivered_at = Some(at.unix_timestamp());
        followup.detail = None;
        outcome::capture(followup, request);
    } else if matches!(
        request.status,
        RequestStatus::Cancelled | RequestStatus::Expired | RequestStatus::Failed
    ) {
        followup.fail(
            Reason::Undeliverable,
            format!("the host's mailbox closed it unread ({:?})", request.status).to_lowercase(),
        );
    } else {
        followup.state = FollowupState::Accepted;
        followup.phase = Some(Phase::HandedOff);
        followup.detail = None;
    }
}

/// The session's reason to be gone, as the snapshot shows it now.
async fn gone_now(
    fleet: &crate::fleet::FleetRuntime,
    followup: &Followup,
) -> Option<(Reason, Option<String>)> {
    let snapshot = fleet.store.snapshot_selected(None).await;
    match locate(
        &snapshot,
        &followup.host,
        &followup.session_id,
        followup.pane.as_deref(),
    ) {
        Located::Gone {
            reason,
            replacement,
            ..
        } => Some((reason, replacement)),
        _ => None,
    }
}

/// Whether the host's request is this follow-up's: its id, its dispatch id.
/// The one check for the send's answer and every read-back.
fn is_ours(followup: &Followup, request: &crate::collaboration::CollaborationRequest) -> bool {
    request.id == followup.request_id()
        && request.dispatch_id.as_deref() == Some(followup.id.as_str())
}

/// The host's request for this follow-up (see [`is_ours`]), checked before
/// it counts: it must name this follow-up's session, or nothing is
/// concluded from it.
fn read_back(
    followup: &mut Followup,
    request: &crate::collaboration::CollaborationRequest,
    hub: Option<&crate::fleet::NodeId>,
) {
    if request.to.agent_session_id == followup.session_id {
        confirm_provenance(followup, request, hub);
        observe(followup, request);
    } else {
        unknown(
            followup,
            &format!(
                "the host's request names session {} instead; not sent again",
                line_of(&request.to.agent_session_id)
            ),
        );
    }
}

/// This dashboard's Fleet node: the hub a verified follow-up must name.
fn hub_node(state: &AppState) -> Option<crate::fleet::NodeId> {
    let paths = state.owner_trust.as_deref()?;
    crate::fleet::load_or_create_node_id(&paths.node_id).ok()
}

/// A pending attested follow-up is verified only when the host's request
/// carries the stamp for this very attestation: its id, this hub, this
/// device. A request without it (or with another) was not verified.
pub(in crate::dashboard) fn confirm_provenance(
    followup: &mut Followup,
    request: &crate::collaboration::CollaborationRequest,
    hub: Option<&crate::fleet::NodeId>,
) {
    let matches = request.verified_owner().is_some_and(|owner| {
        owner.attestation_id == followup.id
            && Some(&owner.hub_node) == hub
            && owner.device_id == followup.device
    });
    match followup.provenance {
        // Pending, or not yet recorded (the dashboard stopped between the
        // send and storing its outcome): the host's stamp decides.
        Some(Provenance::Pending) | None if matches => {
            followup.provenance = Some(Provenance::Verified);
            followup.provenance_reason = None;
        }
        Some(Provenance::Pending) => {
            followup.provenance = Some(Provenance::Unverified);
            followup.provenance_reason = Some("host_did_not_record".into());
        }
        _ => {}
    }
}

/// A follow-up that may be on its host: settle it by what the host says
/// about its request; nothing is sent from here. The session is looked at
/// first, so a request still unread after the session was seen gone was
/// never read. Returns whether the host answered, and whether its answer
/// was that it has no such request.
async fn follow(
    fleet: &crate::fleet::FleetRuntime,
    followup: &mut Followup,
    hub: Option<&crate::fleet::NodeId>,
) -> (bool, bool) {
    let (said, absent) = look(fleet, followup, hub).await;
    outcome::looked(followup, now_unix(), said);
    (said, absent)
}

async fn look(
    fleet: &crate::fleet::FleetRuntime,
    followup: &mut Followup,
    hub: Option<&crate::fleet::NodeId>,
) -> (bool, bool) {
    if followup.state == FollowupState::Delivered {
        // Delivered: only its reply is read back. A request that names
        // another session concludes nothing.
        return match lookup(fleet, followup).await {
            Lookup::Found(request) if request.to.agent_session_id == followup.session_id => {
                outcome::capture(followup, &request);
                outcome::answered(followup, now_unix());
                (true, false)
            }
            Lookup::Absent => {
                outcome::lost(followup);
                (true, true)
            }
            Lookup::Found(_) | Lookup::Unreachable => (false, false),
        };
    }
    let gone = gone_now(fleet, followup).await;
    let accepted = followup.state == FollowupState::Accepted;
    let looked = lookup(fleet, followup).await;
    let absent = matches!(looked, Lookup::Absent);
    let host_said = absent || matches!(looked, Lookup::Found(_));
    match looked {
        Lookup::Found(request) => {
            read_back(followup, &request, hub);
            if followup.state == FollowupState::Accepted {
                if let Some((reason, replacement)) = gone {
                    if followup.work.is_some() {
                        // The host still holds it and delivers it if the
                        // session returns: no proof that the work ended.
                        unknown(
                            followup,
                            "the session is not there now; its host still holds the request and delivers it if the session returns",
                        );
                        followup.reason = Some(reason);
                        followup.replacement_session_id = replacement;
                        return (true, false);
                    }
                    followup.fail(
                        reason,
                        format!(
                            "{}; its copy on the host was never read",
                            gone_detail(reason, replacement.as_deref())
                        ),
                    );
                    followup.replacement_session_id = replacement;
                }
            }
        }
        // Cut off mid-send (tendd stopped): the send may have landed.
        _ if accepted && followup.phase == Some(Phase::Dispatching) => unknown(
            followup,
            "tendd stopped before the host confirmed the hand-off; it may still arrive, and is not sent again",
        ),
        Lookup::Absent if accepted => {
            unknown(followup, "the host no longer has a record of it");
        }
        Lookup::Unreachable if accepted && gone.is_some() => unknown(
            followup,
            "the host could not say whether it was delivered before the session ended",
        ),
        // It was held for a session that is gone, and is not any more.
        Lookup::Absent if followup.reason.take().is_some() => {
            followup.replacement_session_id = None;
            unknown(followup, "the host no longer has a record of it");
        }
        Lookup::Absent | Lookup::Unreachable => {}
    }
    // Still unknown when its host answered past six days: the last read.
    if followup.state == FollowupState::Unknown
        && host_said
        && now_unix() - followup.updated_at >= outcome::LATE_REPLY_KEPT
    {
        followup.outcome.final_read = true;
    }
    (host_said, absent)
}

/// Possibly on the host, and the host cannot say: never called failed.
fn unknown(followup: &mut Followup, detail: &str) {
    followup.state = FollowupState::Unknown;
    followup.text = None;
    followup.detail = Some(detail.to_owned());
}

/// Advance every open follow-up once.
pub(in crate::dashboard) async fn reconcile(state: &AppState) {
    use futures::StreamExt as _;
    // Alerts already recorded first, so slow read-backs never hold one; new
    // ones are judged after this pass's reads.
    raise_alerts(state, false).await;
    futures::stream::iter(state.devices.open_followups())
        .for_each_concurrent(ADVANCING, |followup| async move {
            let _ = advance(state, &followup.id, None).await;
        })
        .await;
    raise_alerts(state, true).await;
}

impl Devices {
    /// Tracked follow-ups whose one alert is to be recorded, or recorded
    /// and not yet raised (`due_only`: and not waiting to be tried again).
    /// Read from each row's state, so one stored without its alert (tendd
    /// stopped between the two) still gets it.
    fn alerts_owed(&self, due_only: bool) -> Vec<String> {
        let now = now_unix();
        self.followup_list()
            .iter()
            .filter(|f| outcome::owes_alert(f, now))
            .filter(|f| {
                !due_only
                    || f.outcome
                        .alert
                        .as_ref()
                        .is_none_or(|alert| now >= alert.retry_at)
            })
            .map(|f| f.id.clone())
            .collect()
    }
}

/// Raise each owed alert once: recorded first, then created in this
/// dashboard's own mailbox under a dispatch id derived from the follow-up
/// (a retry or a restart finds the same item), then marked raised. The
/// follow-up itself is never sent again.
async fn raise_alerts(state: &AppState, flag_new: bool) {
    for id in state.devices.alerts_owed(true) {
        let Some(_busy) = busy(&state.devices, &id) else {
            continue;
        };
        let Some(mut followup) = state.devices.followup(&id) else {
            continue;
        };
        // Mailbox off: an alert already recorded waits as it is (shown as
        // owner_alerts: off), not written again every tick.
        let mailbox_on = state.collaboration.enabled();
        if !mailbox_on && followup.outcome.alert.is_some() {
            continue;
        }
        let now = now_unix();
        if flag_new {
            outcome::flag(&mut followup, now, None);
        }
        let Some(alert) = followup.outcome.alert.clone().filter(|a| a.item.is_none()) else {
            continue;
        };
        // Its cause is on disk before the item exists, so a raise after a
        // restart sends the same words under the same dispatch id. (A
        // mailbox whose message limit is below these few hundred bytes
        // refuses it: the alert then stays recorded on the follow-up,
        // unraised, and logged.)
        if !state.devices.record_followup(&followup) {
            tracing::warn!(followup = %id, "could not record a follow-up alert; not raised yet");
            continue;
        }
        let Some(followup) = state.devices.followup(&id) else {
            continue;
        };
        let mut followup = followup;
        // Mailbox off: kept recorded and shown (owner_alerts: off), raised
        // once it is on.
        if !mailbox_on {
            continue;
        }
        match raise(state, &followup, &alert).await {
            Ok(item) => {
                if let Some(recorded) = followup.outcome.alert.as_mut() {
                    recorded.item = Some(item.clone());
                    recorded.raised_at = Some(now_unix());
                }
                state.devices.put_followup(&followup);
                let mut entry = line(state, "device_followup_alerted", &followup);
                entry["alert_cause"] = json!(alert.cause);
                entry["alert_item"] = json!(item);
                super::routes::audit_entry(state, entry).await;
            }
            Err(error) => {
                if let Some(recorded) = followup.outcome.alert.as_mut() {
                    recorded.tries = recorded.tries.saturating_add(1);
                    recorded.retry_at = now_unix() + backoff(recorded.tries, ALERT_RETRIES);
                }
                state.devices.put_followup(&followup);
                tracing::warn!(%error, followup = %id, "could not raise a follow-up alert; will retry");
            }
        }
    }
}

/// The alert as a question to the person in this dashboard's Your turn.
async fn raise(
    state: &AppState,
    followup: &Followup,
    alert: &outcome::OwnerAlert,
) -> Result<String, String> {
    use crate::collaboration::{
        CollaborationError, HumanAction, Participant, RoomId, WorkMode, CONSOLE_PANE,
    };
    let console = Participant::console(RoomId {
        host: CONSOLE_PANE.into(),
        socket: None,
        window_id: CONSOLE_PANE.into(),
    });
    let ask = |followup: &Followup| {
        let request = NewRequest {
            dispatch_id: Some(outcome::alert_dispatch_id(&followup.id)),
            human_action: Some(HumanAction::Information),
            body: outcome::alert_body(followup, alert),
            expects_reply: true,
            work_mode: WorkMode::ReadOnly,
            ..NewRequest::default()
        };
        state
            .collaboration
            .create(console.clone(), console.clone(), request)
    };
    let mut created = ask(followup).await;
    if matches!(created, Err(CollaborationError::DispatchConflict(_)))
        && followup.conflict.is_some()
    {
        // Raised before a stop by a version that did not name held files:
        // the mailbox returns that item only if it is the same alert.
        created = ask(&Followup {
            conflict: None,
            ..followup.clone()
        })
        .await;
    }
    created.map(|row| row.id).map_err(|error| error.to_string())
}

/// The background task: every [`TICK`], advance what is open. Dropping the
/// worker stops it.
pub(in crate::dashboard) fn spawn(state: AppState) -> Option<crate::dashboard::push::Worker> {
    if !state.config.allow_session_followup
        && state.devices.open_followups().is_empty()
        && state.devices.alerts_owed(false).is_empty()
    {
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
    // A person may have closed the exact mailbox request after automatic
    // tracking stopped. Recheck the pinned host on this explicit read.
    // An absent record is not evidence of a stop. Never resend here.
    if found.work.is_some() && found.holds_work() && found.settled() && !found.open(now_unix()) {
        if let (Some(fleet), Some(_guard)) = (&state.fleet, busy(&state.devices, &id)) {
            if let Some(mut row) = state.devices.followup(&id).filter(Followup::holds_work) {
                if let Lookup::Found(request) = lookup(fleet, &row).await {
                    if request.to.agent_session_id == row.session_id && request.status.is_terminal()
                    {
                        read_back(&mut row, &request, hub_node(&state).as_ref());
                        if !row.holds_work() {
                            row.updated_at = now_unix();
                            state.devices.put_followup(&row);
                        }
                    }
                }
            }
        }
        return Json(shown(&state, &state.devices.followup(&id).unwrap_or(found))).into_response();
    }
    let now = advance(&state, &found.id, None).await.unwrap_or(found);
    Json(shown(&state, &now)).into_response()
}

#[cfg(test)]
mod request_contract {
    use crate::collaboration::{CollaborationOptions, CollaborationStore};

    /// The request a follow-up sends is one the host's real mailbox
    /// accepts. The route tests use a mocked Fleet channel, which never
    /// ran the store's execute-reservation rule.
    #[tokio::test]
    async fn the_host_store_accepts_a_follow_up_request() {
        const ID: &str = "0b7c2a51-2f0e-4c49-9a0e-5f3c1d2e4b6a";
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let request = super::followup_request(ID, "ChatGPT · chatgpt.com", "commit and open a PR");
        let to = crate::collaboration::test_support::participant("%2", "target");
        let from = crate::collaboration::test_support::participant("%1", "operator");
        let created = store.create(from, to, request).await.expect("accepted");
        assert_eq!(created.dispatch_id.as_deref(), Some(ID));
    }

    /// The host's real mailbox refuses a follow-up that overlaps another
    /// agent's open execute request before storing it, and the refusal is
    /// the typed `PathOverlap` the dashboard waits on (not a message).
    #[tokio::test]
    async fn an_overlapping_follow_up_is_a_typed_refusal_and_nothing_is_stored() {
        use crate::collaboration::refusal::SendRefusal;
        use crate::collaboration::test_support::participant;
        const ID: &str = "0b7c2a51-2f0e-4c49-9a0e-5f3c1d2e4b6a";
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("%1", "lead");
        store
            .create(
                lead.clone(),
                participant("%3", "holder"),
                crate::collaboration::NewRequest {
                    kind: crate::collaboration::RequestKind::Task,
                    work_mode: crate::collaboration::WorkMode::Execute,
                    body: "edit".into(),
                    expects_reply: true,
                    ..crate::collaboration::NewRequest::default()
                },
            )
            .await
            .unwrap();
        let mut console = participant("%9", "operator");
        console.console = true;
        let refused = store
            .create(
                console,
                participant("%2", "target"),
                super::followup_request(ID, "phone", "commit it"),
            )
            .await
            .expect_err("another agent holds the checkout");
        assert_eq!(SendRefusal::of(&refused), Some(SendRefusal::PathOverlap));
        assert!(store
            .undelivered_requests()
            .await
            .iter()
            .all(|row| row.dispatch_id.as_deref() != Some(ID)));
    }

    /// The body is the same as before reply-expecting follow-ups, so a
    /// follow-up that fit the host's message limit still fits.
    #[test]
    fn the_follow_up_body_adds_nothing_after_the_text() {
        let request = super::followup_request("id", "phone", "do it");
        assert_eq!(
            request.body,
            "Follow-up from the person, sent through phone:\n\ndo it"
        );
    }
}
