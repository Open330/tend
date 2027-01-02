//! An open execute reservation an operator can inspect and, with evidence,
//! release.
//!
//! [`super::execute_overlap`] refuses a new execute request whose files
//! overlap another agent's open one, and it stays deterministic: neither age
//! nor a lost binding lets a request through. What this adds is for the
//! person who owns the host:
//!
//! - [`CollaborationStore::stale_holds`] lists the reservations nothing has
//!   happened on for a while, with that review of each: a hold is otherwise
//!   met only when a new request is refused over it.
//! - [`CollaborationStore::review_hold`] names the holder: its recipient,
//!   status, age, reserved paths and whether the recipient is alive, judged
//!   by the subject check's evidence model ([`super::subject_check`]: a live
//!   session anywhere on this host is alive; an incomplete or stale scan is
//!   unknown; only an end hook, a replacement, a gone pane or an exited agent
//!   is gone). It also returns a revision bound to the row (session, launch,
//!   status, interruption episode, wake and activity), its linked recovery
//!   item, open follow-on work and that verdict.
//! - [`CollaborationStore::release_hold`] previews or commits one exact
//!   release under the mailbox transaction lock, with the registry held
//!   still, only when the revision still matches. It retires an interrupted
//!   original (`Cancelled`, as `tend msg retire` does) or expires a queued
//!   request nobody claimed (`Expired`). Only a recipient established gone,
//!   with no open follow-on work that is not, and no wake in flight, can be
//!   released; claimed work that is not interrupted is never released here.
//!   Nothing is stopped: a late report is kept on the row without reopening
//!   it.
use super::{
    subject_check::{self, GoneCause, Purpose, SubjectInputs, Verdict},
    CollaborationError, CollaborationRequest, CollaborationStore, NewRequest, RequestKind,
    RequestRetirement, RequestStatus, WorkMode,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use time::OffsetDateTime;

/// `hello` capability: `collaboration_hold_review` and
/// `collaboration_hold_release` are served.
pub const HOLD_REVIEW_CAPABILITY: &str = "collaboration_hold_review_v1";

/// `hello` capability: `collaboration_hold_list` is served.
pub const HOLD_LIST_CAPABILITY: &str = "collaboration_hold_list_v1";

/// Most reviews one list carries; the counts cover every stale hold.
const MAX_LISTED: usize = 20;

/// How long a session that took a follow-up must have been idle before the
/// follow-up's reservation stops holding back the person's next one.
const RESTED_AFTER: time::Duration = time::Duration::minutes(1);

/// What to do when the recipient is not there and Tend still cannot tell:
/// waiting alone may never settle it (`subject_check::present_state`).
const STILL_UNKNOWN: &str = "If the recipient is not there, review the hold again in a few minutes. It can stay unknown, and cannot be released, while an agent Tend has no session for runs on this host: give that agent a prompt or close it, then review again";

/// Whether the holder's recipient is still there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HolderLiveness {
    /// A live session row, or a process resumed on the session.
    Alive,
    /// Established gone by recorded evidence.
    Gone { causes: Vec<GoneCause> },
    /// Not established either way: a pending launch, no complete fresh
    /// scan, a binding tendd cannot tie to the pane, or another host.
    Unknown,
}

impl HolderLiveness {
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Alive => "alive".into(),
            Self::Gone { causes } => format!(
                "gone ({})",
                causes
                    .iter()
                    .map(|cause| cause.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Unknown => "unknown (not established alive or gone)".into(),
        }
    }
}

/// How a hold would be released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldRelease {
    /// An interrupted original, closed `Cancelled` with the retirement.
    Retire,
    /// A queued request nobody claimed, closed `Expired`.
    Expire,
}

/// One open execute reservation, as its host's operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldReview {
    pub request_id: String,
    pub status: RequestStatus,
    /// The recipient holding the files, as the mailbox labels it.
    pub recipient: String,
    pub recipient_session: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub age_secs: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub last_activity_at: OffsetDateTime,
    /// The absolute paths it holds now, as the overlap check reads them.
    pub scope: Vec<String>,
    /// The active interruption's reason, if any.
    pub interruption: Option<String>,
    pub wake_in_flight: bool,
    pub liveness: HolderLiveness,
    /// Open follow-on requests to agents anywhere below this one: work that
    /// may still be writing (or resume) under this reservation. Each must
    /// end first.
    pub open_follow_on: Vec<String>,
    /// How it would be released, when it can be.
    pub release: Option<HoldRelease>,
    /// Why it cannot be released now.
    pub blocked: Option<String>,
    /// Pass this back to release it; any change to the evidence above
    /// changes it.
    pub revision: String,
}

/// The open execute reservations with no activity for `older_than_secs`.
/// Listing changes nothing, and none is ever released for its age.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleHolds {
    pub older_than_secs: u64,
    pub total: usize,
    /// How many of `total` have a recipient established gone, alive, and
    /// neither.
    pub gone: usize,
    pub alive: usize,
    pub unknown: usize,
    /// Gone first, then unknown, then alive, oldest first in each; at most
    /// [`MAX_LISTED`].
    pub holds: Vec<HoldReview>,
}

impl HoldReview {
    /// What the person does to end this hold, from its state now.
    #[must_use]
    pub fn next_step(&self) -> String {
        let id = &self.request_id;
        if self.release.is_some() {
            return format!(
                "preview its release with `tend msg release-hold {id} --reason ... --evidence ...`, then commit it with `--execute --revision` from the preview"
            );
        }
        // The same exemption as `needs_reviewed_release`: its launch never
        // became a session, so no later review can establish it gone.
        if self
            .recipient_session
            .starts_with(super::PENDING_LAUNCH_PREFIX)
            && self.interruption.as_deref()
                == Some(super::spawn_coordination::LAUNCH_CLOSED_AFTER_WAKE)
        {
            return format!(
                "its worker launch closed before claiming it: check the launch with `tend workers`, then preview `tend msg retire {id} --reason ... --evidence ...` and commit it with `--execute`"
            );
        }
        if self.blocked.as_deref() == Some(NOT_A_HOLD_BUT_RETIRABLE) {
            return format!(
                "it holds no paths, so there is nothing to release: with evidence that its work must stop, preview `tend msg retire {id} --reason ... --evidence ...` and commit it with `--execute`"
            );
        }
        if self.wake_in_flight {
            return match &self.liveness {
                HolderLiveness::Gone { .. } => format!(
                    "a wake to it was started and is not confirmed, so it cannot be released while that stays open, and Tend has no command that ends it: resume the recipient's session and have it reply to {id}"
                ),
                _ => format!(
                    "a wake to it was started and is not confirmed: open the recipient's pane and ask it to reply to {id}; if it is not there, resume its session first"
                ),
            };
        }
        match &self.liveness {
            HolderLiveness::Alive if self.status == RequestStatus::Queued => format!(
                "ask the recipient to claim and answer it, or have the session that sent it cancel it (`tend msg cancel {id}`, refused from anywhere else)"
            ),
            HolderLiveness::Alive => format!(
                "open the recipient's pane and ask it to reply to {id} (completed, blocked or declined); only that ends the hold while it is alive"
            ),
            HolderLiveness::Unknown if self.status == RequestStatus::Queued => format!(
                "nobody claimed it: the session that sent it can cancel it (`tend msg cancel {id}`, refused from anywhere else), or look at the recipient's pane and ask it to claim and answer it. {STILL_UNKNOWN}"
            ),
            HolderLiveness::Unknown => format!(
                "look at the recipient's pane: if it still works there, ask it to reply to {id}. {STILL_UNKNOWN}"
            ),
            HolderLiveness::Gone { .. } if !self.open_follow_on.is_empty() => format!(
                "end its open follow-on work first: {}",
                self.open_follow_on.join(", ")
            ),
            HolderLiveness::Gone { .. } if self.status == RequestStatus::Claimed && self.interruption.is_none() => format!(
                "tend has not marked it interrupted yet, which it does minutes after the recipient's session is gone; then review it again with `tend msg hold {id}`"
            ),
            HolderLiveness::Gone { .. } => format!(
                "it is not released here ({}); inspect it with `tend msg list --request-id {id} --full`",
                self.blocked.as_deref().unwrap_or("no reason given")
            ),
        }
    }

    /// One line for an overlap refusal shown on this host.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "held by {} ({}, open {}, recipient {}); review it with `tend msg hold {}`",
            self.recipient,
            status_word(self.status),
            age_words(self.age_secs),
            self.liveness.describe(),
            self.request_id
        )
    }
}

fn status_word(status: RequestStatus) -> &'static str {
    match status {
        RequestStatus::Queued => "queued",
        RequestStatus::Claimed => "claimed",
        RequestStatus::Completed => "completed",
        RequestStatus::Blocked => "blocked",
        RequestStatus::Declined => "declined",
        RequestStatus::Failed => "failed",
        RequestStatus::Expired => "expired",
        RequestStatus::Cancelled => "cancelled",
    }
}

fn age_words(secs: i64) -> String {
    match secs {
        s if s < 120 => format!("{s}s"),
        s if s < 2 * 3600 => format!("{}m", s / 60),
        s if s < 2 * 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// An open execute request that holds files now, exactly as the overlap
/// check reads it (a pathless request in or above home holds nothing).
fn is_hold(request: &CollaborationRequest) -> bool {
    request.work_mode == WorkMode::Execute
        && !request.status.is_terminal()
        && !request.allow_path_overlap
        && !request.to.console
        && !request.to.is_external()
        && !super::execute_overlap::held(request).is_empty()
}

/// Whether the unguarded operator retirement would end `request`'s execute
/// reservation without the reviewed release. The one exception is the
/// recovery tend itself raised for a row still addressed to a closed worker
/// launch (`worker_launch_closed`), retired with `tend msg retire` after the
/// person inspected the launch. Legacy expiry has no exception: it skips
/// every execute reservation ([`is_hold`]).
pub(super) fn needs_reviewed_release(request: &CollaborationRequest) -> bool {
    is_hold(request)
        && !(request
            .to
            .agent_session_id
            .starts_with(super::PENDING_LAUNCH_PREFIX)
            && request.interruption.as_ref().is_some_and(|i| {
                i.active && i.reason == super::spawn_coordination::LAUNCH_CLOSED_AFTER_WAKE
            }))
}

/// Whether legacy age-based expiry must leave `request` alone.
pub(super) fn is_execute_hold(request: &CollaborationRequest) -> bool {
    is_hold(request)
}

/// Execute work that names no files: its reservation is the whole checkout
/// only because nobody said which files it is about.
pub(super) fn is_pathless_execute(input: &NewRequest) -> bool {
    input.kind == RequestKind::Task
        && input.work_mode == WorkMode::Execute
        && input.paths.iter().all(|path| path.trim().is_empty())
}

/// The open reservations that do not hold back the person's next follow-up:
/// their earlier ones whose sessions are at rest ([`rested`]).
pub(super) fn rested_holds(
    requests: &HashMap<String, CollaborationRequest>,
    agents: &[crate::Agent],
    now: OffsetDateTime,
) -> std::collections::HashSet<String> {
    if agents.is_empty() {
        return std::collections::HashSet::new();
    }
    requests
        .values()
        .filter(|held| rested(held, requests, agents, now))
        .map(|held| held.id.clone())
        .collect()
}

/// Whether `held` is a pathless follow-up from the person's verified device
/// (an agent on another host also sends as the console, under a dispatch id)
/// that its session took and is no longer working on: positively idle for
/// [`RESTED_AFTER`], with nothing left running, asked or handed on. An agent
/// often answers the person in its pane and never files a reply, so the row
/// alone stays open for good. Anything else (working, waiting on a prompt,
/// stopped on a cap or an error, gone, or not known) keeps holding.
fn rested(
    held: &CollaborationRequest,
    requests: &HashMap<String, CollaborationRequest>,
    agents: &[crate::Agent],
    now: OffsetDateTime,
) -> bool {
    held.status == RequestStatus::Claimed
        && held.verified_owner().is_some()
        && held.kind == RequestKind::Task
        && held.work_mode == WorkMode::Execute
        && held.paths.iter().all(|path| path.trim().is_empty())
        && held.wake_delivery.is_none()
        && super::recovery::exact_agent(&held.to, agents).is_some_and(|agent| {
            agent.state == crate::AgentState::Idle
                // The field, not the accessor: that hides it behind a question.
                && agent.background.is_none_or(|work| work.is_empty())
                && now - agent.state_entered_at >= RESTED_AFTER
                && held.claimed_at.is_some_and(|at| now - at >= RESTED_AFTER)
        })
        && !super::turn_offer::progress_reported_recently(held, now)
        && !super::turn_offer::waits_on_own_request(requests.values(), &held.to, None)
        && descendants(held, requests)
            .iter()
            .all(|child| child.status.is_terminal() || child.to.console)
}

fn judge_holder(
    request: &CollaborationRequest,
    inputs: &SubjectInputs<'_>,
    facts: &[crate::subject_evidence::SubjectFact],
    now: OffsetDateTime,
) -> HolderLiveness {
    match subject_check::judge(
        &request.to,
        &request.subject_bindings,
        inputs,
        facts,
        now,
        Purpose::Close,
    ) {
        Verdict::Alive => HolderLiveness::Alive,
        Verdict::Gone { causes, .. } => HolderLiveness::Gone { causes },
        Verdict::Unknown => HolderLiveness::Unknown,
    }
}

/// The recovery item `original`'s interruption points at, as stored: it may
/// be shared with other interrupted requests to the same recipient.
fn recovery_item<'a>(
    original: &CollaborationRequest,
    requests: &'a HashMap<String, CollaborationRequest>,
) -> Option<&'a CollaborationRequest> {
    original
        .interruption
        .as_ref()
        .and_then(|i| i.action_request_id.as_ref())
        .and_then(|id| requests.get(id))
}

/// Other open requests whose interruption shares `original`'s recovery
/// item, sorted.
fn sharing_recovery(
    original: &CollaborationRequest,
    requests: &HashMap<String, CollaborationRequest>,
) -> Vec<String> {
    let Some(action) = recovery_item(original, requests) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = requests
        .values()
        .filter(|other| {
            other.id != original.id
                && !other.status.is_terminal()
                // An original pointing at the item, not the item's own copy
                // of the episode (as `system_asks` counts them).
                && other.interruption.as_ref().is_some_and(|i| {
                    i.active
                        && i.request_id == other.id
                        && i.action_request_id.as_deref() == Some(action.id.as_str())
                })
        })
        .map(|other| other.id.clone())
        .collect();
    ids.sort();
    ids
}

/// The recovery item the interrupted original points at, when it is still
/// the open choice tend asked and no other open original points at it: a
/// shared item stays for the others (tend's own sweep refreshes what it
/// covers), and the last of them closes it.
pub(super) fn linked_recovery<'a>(
    original: &CollaborationRequest,
    requests: &'a HashMap<String, CollaborationRequest>,
) -> Option<&'a CollaborationRequest> {
    let action = recovery_item(original, requests)?;
    (action.from.agent_session_id == "tend:peer-recovery"
        && action.to.console
        && action.kind == RequestKind::Question
        && action.human_action == Some(super::HumanAction::Choice)
        && action.reply.is_none()
        && !action.status.is_terminal()
        && sharing_recovery(original, requests).is_empty())
    .then_some(action)
}

/// Every request below `request` by `parent_request_id`, through terminal
/// ones too, except tend's own recovery items, sorted by id.
pub(super) fn descendants<'a>(
    request: &CollaborationRequest,
    requests: &'a HashMap<String, CollaborationRequest>,
) -> Vec<&'a CollaborationRequest> {
    let mut found: Vec<&CollaborationRequest> = Vec::new();
    let mut seen = std::collections::HashSet::from([request.id.as_str()]);
    let mut frontier = vec![request.id.as_str()];
    while let Some(parent) = frontier.pop() {
        for child in requests.values().filter(|child| {
            child.parent_request_id.as_deref() == Some(parent)
                && child.from.agent_session_id != "tend:peer-recovery"
        }) {
            if seen.insert(child.id.as_str()) {
                found.push(child);
                frontier.push(child.id.as_str());
            }
        }
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

fn review(
    request: &CollaborationRequest,
    requests: &HashMap<String, CollaborationRequest>,
    inputs: &SubjectInputs<'_>,
    facts: &[crate::subject_evidence::SubjectFact],
    now: OffsetDateTime,
) -> HoldReview {
    let liveness = judge_holder(request, inputs, facts, now);
    let children = descendants(request, requests);
    let open_follow_on: Vec<String> = children
        .iter()
        .filter(|child| !child.status.is_terminal() && !child.to.console)
        .map(|child| child.id.clone())
        .collect();
    let interruption = request
        .interruption
        .as_ref()
        .filter(|_| request.peer_interrupted())
        .map(|i| i.reason.clone());
    let release = if request.status == RequestStatus::Queued && request.claimed_at.is_none() {
        Some(HoldRelease::Expire)
    } else if request.peer_interrupted() {
        Some(HoldRelease::Retire)
    } else {
        None
    };
    let blocked = blocked_reason(request, release, &liveness, &open_follow_on);
    // What it holds now, which for a row stored without a scope depends on
    // the filesystem: part of the revision, so a broader hold than the one
    // reviewed is never released.
    let scope = super::execute_overlap::held(request);
    let revision = revision(request, requests, &children, &liveness, &scope, inputs);
    HoldReview {
        request_id: request.id.clone(),
        status: request.status,
        recipient: request.to.label().chars().take(96).collect(),
        recipient_session: request.to.agent_session_id.clone(),
        created_at: request.created_at,
        age_secs: (now - request.created_at).whole_seconds().max(0),
        last_activity_at: super::request_latest_activity(request),
        scope,
        interruption,
        wake_in_flight: request.wake_delivery.is_some(),
        liveness,
        open_follow_on,
        release: release.filter(|_| blocked.is_none()),
        blocked,
        revision,
    }
}

/// [`HoldReview::blocked`] of a request that is not a hold.
const NOT_A_HOLD: &str = "it is not an open execute reservation";
/// The same, for an interrupted original that `tend msg retire` accepts: one
/// that holds no paths, which the backlog cannot tell from a hold (a metadata
/// view redacts paths). [`HoldReview::next_step`] names the command.
const NOT_A_HOLD_BUT_RETIRABLE: &str =
    "it is not an open execute reservation: it holds no paths to release, and only `tend msg retire` can end it";

/// Why `request` cannot be released now, if it cannot.
fn blocked_reason(
    request: &CollaborationRequest,
    release: Option<HoldRelease>,
    liveness: &HolderLiveness,
    open_follow_on: &[String],
) -> Option<String> {
    if !is_hold(request) {
        let retirable = (request.retirable_original()
            && !matches!(liveness, HolderLiveness::Alive))
            || super::retirement::stuck_wake_retirable(request, liveness);
        Some(
            if retirable {
                NOT_A_HOLD_BUT_RETIRABLE
            } else {
                NOT_A_HOLD
            }
            .to_owned(),
        )
    } else if request.human_action.is_some() || request.kind == RequestKind::Notice {
        Some("human decisions and notices are not released here".to_owned())
    } else if request.from.agent_session_id == "tend:peer-recovery" || !request.expects_reply {
        Some("only an original request that expects a reply is released here".to_owned())
    } else if release.is_none() {
        Some(
            "claimed work is released only once tend has marked it interrupted; ask its recipient to reply"
                .to_owned(),
        )
    } else if request.wake_delivery.is_some() {
        Some("a wake is being delivered to its recipient".to_owned())
    } else if !matches!(liveness, HolderLiveness::Gone { .. }) {
        Some(format!(
            "its recipient is {}; only a recipient established gone can be released",
            liveness.describe()
        ))
    } else if !open_follow_on.is_empty() {
        Some(format!(
            "follow-on work is still open: {}",
            open_follow_on.join(", ")
        ))
    } else {
        None
    }
}

/// A digest of everything a release decision reads: the row itself
/// (session, launch, status, interruption episode, wake, activity), its
/// recovery item, its open follow-on rows, the verdict and the recipient's
/// registry rows.
fn revision(
    request: &CollaborationRequest,
    requests: &HashMap<String, CollaborationRequest>,
    children: &[&CollaborationRequest],
    liveness: &HolderLiveness,
    scope: &[String],
    inputs: &SubjectInputs<'_>,
) -> String {
    use std::fmt::Write as _;
    let agents = inputs
        .agents
        .iter()
        .filter(|agent| agent.session_id == request.to.agent_session_id)
        .map(|agent| {
            (
                agent.state,
                agent.pane.clone(),
                agent.tmux_socket.clone(),
                agent.last_activity_at,
            )
        })
        .collect::<Vec<_>>();
    let mut hash = Sha256::new();
    for part in [
        serde_json::to_vec(request).unwrap_or_default(),
        serde_json::to_vec(&recovery_item(request, requests)).unwrap_or_default(),
        serde_json::to_vec(&sharing_recovery(request, requests)).unwrap_or_default(),
        serde_json::to_vec(children).unwrap_or_default(),
        serde_json::to_vec(liveness).unwrap_or_default(),
        serde_json::to_vec(scope).unwrap_or_default(),
        format!("{agents:?}").into_bytes(),
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(&part);
    }
    hash.finalize()[..12]
        .iter()
        .fold(String::from("hold_"), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

impl CollaborationStore {
    /// `request` reviewed against the registry held still.
    fn review_held(
        &self,
        request: &CollaborationRequest,
        requests: &HashMap<String, CollaborationRequest>,
        hold: &crate::state::RegistryHold<'_>,
        now: OffsetDateTime,
    ) -> HoldReview {
        let agents = hold.agents();
        let observations = hold.observations();
        let scan = observations.scan();
        let bindings = observations.bindings();
        let mut facts = self.subject.facts();
        facts.extend(observations.peek_facts());
        let inputs = SubjectInputs {
            agents: &agents,
            scan: scan.as_deref(),
            bindings: &bindings,
        };
        review(request, requests, &inputs, &facts, now)
    }

    /// Whether `request`'s recipient is there, as the hold review judges it.
    pub(super) fn recipient_liveness(
        &self,
        request: &CollaborationRequest,
        hold: &crate::state::RegistryHold<'_>,
        now: OffsetDateTime,
    ) -> HolderLiveness {
        let agents = hold.agents();
        let observations = hold.observations();
        let scan = observations.scan();
        let bindings = observations.bindings();
        let mut facts = self.subject.facts();
        facts.extend(observations.peek_facts());
        let inputs = SubjectInputs {
            agents: &agents,
            scan: scan.as_deref(),
            bindings: &bindings,
        };
        judge_holder(request, &inputs, &facts, now)
    }

    /// Review one open execute reservation (read-only).
    pub async fn review_hold(
        &self,
        request_id: &str,
        registry: &crate::state::Store,
    ) -> Result<HoldReview, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let requests = self.requests.read().await;
        let request = requests
            .get(request_id)
            .ok_or_else(|| CollaborationError::NotFound(request_id.into()))?;
        let hold = registry.hold().await;
        Ok(self.review_held(request, &requests, &hold, OffsetDateTime::now_utc()))
    }

    /// Every open execute reservation with no activity for
    /// `older_than_secs`, reviewed (read-only).
    pub async fn stale_holds(
        &self,
        older_than_secs: u64,
        registry: &crate::state::Store,
    ) -> Result<StaleHolds, CollaborationError> {
        self.ensure_enabled()?;
        let now = OffsetDateTime::now_utc();
        let age = i64::try_from(older_than_secs).unwrap_or(i64::MAX);
        // The evidence as it stands: nothing is decided from this list, so
        // neither the mailbox nor the registry is held still for it.
        let (agents, scan, bindings, facts) = {
            let hold = registry.hold().await;
            let observations = hold.observations();
            let mut facts = self.subject.facts();
            facts.extend(observations.peek_facts());
            (
                hold.agents(),
                observations.scan(),
                observations.bindings(),
                facts,
            )
        };
        let inputs = SubjectInputs {
            agents: &agents,
            scan: scan.as_deref(),
            bindings: &bindings,
        };
        let requests = self.requests.read().await;
        let mut stale: Vec<(u8, &CollaborationRequest)> = Vec::new();
        let mut list = StaleHolds {
            older_than_secs,
            ..StaleHolds::default()
        };
        for request in requests.values().filter(|request| {
            // Either way: activity dated far ahead (the clock was set back)
            // says nothing recent happened, and would hide the hold until
            // then. Less than `age` ahead counts as recent.
            (now - super::request_latest_activity(request))
                .whole_seconds()
                .abs()
                >= age
                && is_hold(request)
        }) {
            list.total += 1;
            let (rank, count) = match judge_holder(request, &inputs, &facts, now) {
                HolderLiveness::Gone { .. } => (0, &mut list.gone),
                HolderLiveness::Unknown => (1, &mut list.unknown),
                HolderLiveness::Alive => (2, &mut list.alive),
            };
            *count += 1;
            stale.push((rank, request));
        }
        stale.sort_by(|(a, x), (b, y)| (a, x.created_at, &x.id).cmp(&(b, y.created_at, &y.id)));
        list.holds = stale
            .into_iter()
            .take(MAX_LISTED)
            .map(|(_, request)| review(request, &requests, &inputs, &facts, now))
            .collect();
        Ok(list)
    }

    /// Release one reviewed execute reservation: preview with `dry_run`, or
    /// commit when `revision` is the one the preview returned and the
    /// evidence still allows it. Reason and evidence are the operator's and
    /// are kept on the row. The same reason and evidence again after the
    /// commit returns the released row unchanged.
    pub async fn release_hold(
        &self,
        request_id: &str,
        reason: &str,
        evidence: &str,
        revision: Option<&str>,
        registry: &crate::state::Store,
        dry_run: bool,
    ) -> Result<(CollaborationRequest, HoldReview), CollaborationError> {
        self.ensure_enabled()?;
        if reason.trim().is_empty()
            || evidence.trim().is_empty()
            || reason.len() > 1024
            || evidence.len() > 4096
        {
            return Err(CollaborationError::InvalidRetirement(
                "nonempty reason (max 1024 bytes) and evidence (max 4096 bytes) are required"
                    .into(),
            ));
        }
        let _transaction = self.transaction_lock.lock().await;
        let requests = self.requests.read().await;
        let original = requests
            .get(request_id)
            .ok_or_else(|| CollaborationError::NotFound(request_id.into()))?;
        // Lock order as in Close all: the mailbox's, then the registry's,
        // held still through the commit so a resume or a hook lands before
        // this evaluation or after the commit.
        let hold = registry.hold().await;
        let now = OffsetDateTime::now_utc();
        let current = self.review_held(original, &requests, &hold, now);
        if original.status.is_terminal() {
            if original
                .retirement
                .as_ref()
                .is_some_and(|r| r.reason == reason && r.evidence == evidence)
            {
                return Ok((original.clone(), current));
            }
            return Err(CollaborationError::AlreadyTerminal(request_id.into()));
        }
        if !dry_run {
            match revision {
                None => {
                    return Err(CollaborationError::InvalidRetirement(
                        "preview the hold first and pass the revision it returned".into(),
                    ))
                }
                Some(expected) if expected != current.revision => {
                    return Err(CollaborationError::InvalidRetirement(format!(
                        "the hold changed since the preview (now {}{}); review it again",
                        current.revision,
                        current
                            .blocked
                            .as_deref()
                            .map(|why| format!(", {why}"))
                            .unwrap_or_default()
                    )));
                }
                Some(_) => {}
            }
        }
        let (Some(release), None) = (current.release, current.blocked.as_deref()) else {
            return Err(CollaborationError::InvalidRetirement(format!(
                "request {request_id} cannot be released: {}",
                current.blocked.as_deref().unwrap_or("no release applies")
            )));
        };
        let mut released = original.clone();
        released.status = match release {
            HoldRelease::Retire => RequestStatus::Cancelled,
            HoldRelease::Expire => RequestStatus::Expired,
        };
        released.retirement = Some(RequestRetirement {
            reason: reason.into(),
            evidence: evidence.into(),
            at: now,
            unconfirmed_wake: None,
        });
        if let Some(info) = &mut released.interruption {
            info.active = false;
        }
        let mut changed = vec![released.clone()];
        if let Some(action) = linked_recovery(original, &requests) {
            let mut closed = action.clone();
            closed.status = RequestStatus::Cancelled;
            if let Some(info) = &mut closed.interruption {
                info.active = false;
            }
            changed.push(closed);
        }
        drop(requests);
        if !dry_run {
            self.commit_request_rows(&changed).await?;
            drop(hold);
            self.publish_change();
            tracing::info!(
                request_id,
                release = ?release,
                reason,
                "an operator released an execute reservation"
            );
        }
        Ok((released, current))
    }

    /// The holder of an overlap refusal, for this host's operator.
    pub async fn hold_summary(
        &self,
        request_id: &str,
        registry: &crate::state::Store,
    ) -> Option<String> {
        self.review_hold(request_id, registry)
            .await
            .ok()
            .map(|review| review.summary())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::HostKind;
    use crate::collaboration::{
        CollaborationOptions, CollaborationUpdate, HumanAction, NewRequest, Participant,
        PeerInterruption, WakeDeliveryState,
    };
    use crate::event::{AgentEvent, AgentId};
    use crate::subject_evidence::{
        HostScan, PaneScan, ServerAnswer, ServerIncarnation, SubjectBinding,
    };
    use crate::AgentKind;

    type Change = (&'static str, fn(&mut CollaborationRequest));

    const A: ServerIncarnation = ServerIncarnation {
        pid: 100,
        start_time: 1_000,
    };
    const B: ServerIncarnation = ServerIncarnation {
        pid: 200,
        start_time: 2_000,
    };

    struct Fixture {
        _dir: tempfile::TempDir,
        db: std::path::PathBuf,
        home: String,
        repo: String,
    }

    /// A shared directory outside any checkout with a working folder inside
    /// it (named `home`, but not this host's home unless a test says so):
    /// an agent working there with no paths reserves the whole tree.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(home.join("workspace").join("ix")).unwrap();
        Fixture {
            db: root.join("requests.sqlite3"),
            home: home.to_string_lossy().into_owned(),
            repo: home
                .join("workspace")
                .join("ix")
                .to_string_lossy()
                .into_owned(),
            _dir: dir,
        }
    }

    fn agent(pane: &str, session: &str, cwd: &str) -> Participant {
        serde_json::from_value(serde_json::json!({
            "launch_purpose": "worker", "agent_kind": "codex", "agent_session_id": session,
            "pane": pane, "socket": "default", "cwd": cwd,
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"}, "state": "idle"
        }))
        .unwrap()
    }

    fn task() -> NewRequest {
        NewRequest {
            kind: RequestKind::Task,
            work_mode: WorkMode::Execute,
            expects_reply: true,
            body: "edit".into(),
            ..NewRequest::default()
        }
    }

    async fn load(path: &std::path::Path) -> std::sync::Arc<CollaborationStore> {
        CollaborationStore::load(CollaborationOptions {
            path: Some(path.to_path_buf()),
            ..Default::default()
        })
        .await
        .unwrap()
    }

    /// A registry whose fresh, complete scan of `default` answers on
    /// `incarnation` with `panes`, where `holder` was bound to `%42` on A.
    fn registry(incarnation: ServerIncarnation, panes: &[&str]) -> crate::state::Store {
        let registry = crate::state::Store::default();
        let observations = registry.subject_observations();
        observations.stamp_bindings(
            vec![(
                "holder".into(),
                SubjectBinding {
                    pane: "%42".into(),
                    endpoint: "default".into(),
                    incarnation: Some(A),
                },
            )],
            &std::collections::HashSet::new(),
        );
        observations.set_scan(PaneScan {
            at: OffsetDateTime::now_utc(),
            processes_read: false,
            outside: Vec::new(),
            outside_resumed: Vec::new(),
            hosts: vec![HostScan {
                kind: HostKind::Tmux,
                complete: true,
                servers: vec![ServerAnswer {
                    endpoint: "default".into(),
                    running: true,
                    incarnation: Some(incarnation),
                }],
                panes: panes
                    .iter()
                    .map(|pane| crate::subject_evidence::ScannedPane {
                        pane_id: (*pane).into(),
                        endpoint: Some("default".into()),
                        foreground: "codex".into(),
                        dead: None,
                        exit: crate::subject_evidence::PaneExit::Unknown,
                        window_id: None,
                        work_id: None,
                        agent_alias: None,
                        agent_process: None,
                        resumed: Vec::new(),
                        unnamed: Vec::new(),
                    })
                    .collect(),
            }],
        });
        registry
    }

    /// The holder's pane is absent from a complete scan of the server it
    /// was bound on.
    fn gone() -> crate::state::Store {
        registry(A, &[])
    }

    async fn resume(registry: &crate::state::Store, session: &str) {
        registry
            .apply(&AgentEvent::Started {
                id: AgentId {
                    kind: AgentKind::Codex,
                    session_id: session.into(),
                    surface: None,
                    pane: Some("%42".into()),
                    tmux_socket: Some("default".into()),
                    cwd: None,
                },
                at: OffsetDateTime::now_utc(),
            })
            .await;
    }

    async fn get(store: &CollaborationStore, id: &str) -> CollaborationRequest {
        store.requests.read().await[id].clone()
    }

    /// `holder` claimed the work and tend marked it interrupted, with its
    /// recovery choice open for the person.
    async fn interrupt(store: &CollaborationStore, held: &CollaborationRequest, reason: &str) {
        let mut parent = get(store, &held.id).await;
        parent.interruption = Some(PeerInterruption {
            request_id: parent.id.clone(),
            reason: reason.into(),
            active: true,
            observed_at: parent.created_at,
            reset_at: None,
            action_request_id: Some(format!("action-{}", parent.id)),
            decision: None,
            healthy_since: None,
            reason_since: None,
        });
        let mut action = parent.clone();
        action.id = format!("action-{}", parent.id);
        action.parent_request_id = Some(parent.id.clone());
        action.from.agent_session_id = "tend:peer-recovery".into();
        action.to = Participant::console(parent.from.room.clone());
        action.kind = RequestKind::Question;
        action.human_action = Some(HumanAction::Choice);
        action.work_mode = WorkMode::ReadOnly;
        action.status = RequestStatus::Queued;
        // As production stores it, the item keeps a copy of the episode.
        store.commit_request_rows(&[parent, action]).await.unwrap();
    }

    /// A request nobody ended held a checkout for six weeks, and only the
    /// senders it refused ever met it.
    #[tokio::test]
    async fn stale_holds_are_listed_with_their_recipient_and_way_out_and_never_released() {
        const DAY: u64 = 86_400;
        let fx = fixture();
        let store = load(&fx.db).await;
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let long_ago = OffsetDateTime::now_utc() - time::Duration::days(3);
        let mut ids = Vec::new();
        // Claimed; claimed and interrupted; never claimed; recent; read-only.
        for n in 0..5 {
            let mut new = task();
            if n == 4 {
                new.work_mode = WorkMode::ReadOnly;
            }
            let request = store
                .create(lead.clone(), holder.clone(), new)
                .await
                .unwrap();
            if n < 2 {
                store.claim_by_id(&holder, &request.id).await.unwrap();
            }
            let mut row = get(&store, &request.id).await;
            if n != 3 {
                row.created_at = long_ago + time::Duration::minutes(n);
                row.claimed_at = row.claimed_at.map(|_| row.created_at);
            }
            store.commit_request_rows(&[row.clone()]).await.unwrap();
            if n == 1 {
                interrupt(&store, &row, "binding_unavailable").await;
            }
            ids.push(request.id);
        }
        let before = store.requests.read().await.clone();

        let live = gone();
        resume(&live, "holder").await;
        let alive = store.stale_holds(DAY, &live).await.unwrap();
        assert_eq!(
            (alive.total, alive.gone, alive.alive, alive.unknown),
            (3, 0, 3, 0)
        );
        let listed: Vec<_> = alive.holds.iter().map(|h| h.request_id.clone()).collect();
        assert_eq!(
            listed,
            ids[..3],
            "oldest first; recent and read-only left out"
        );
        assert!(alive.holds.iter().all(|hold| hold.release.is_none()));
        assert!(alive.holds[0].next_step().contains("ask it to reply"));
        // Claiming alone ends nothing, and only the sender's session cancels.
        let queued = alive.holds[2].next_step();
        assert!(queued.contains("claim and answer it"), "{queued}");
        assert!(queued.contains("tend msg cancel"), "{queued}");
        assert!(queued.contains("refused from anywhere else"), "{queued}");

        let left = store.stale_holds(DAY, &gone()).await.unwrap();
        assert_eq!((left.total, left.gone), (3, 3));
        assert!(left.holds[0]
            .next_step()
            .contains("not marked it interrupted"));
        for hold in &left.holds[1..] {
            assert!(hold.release.is_some(), "{hold:?}");
            assert!(hold.next_step().contains("release-hold"));
        }
        // No complete scan: not established either way, and not releasable.
        let blind = crate::state::Store::default();
        let unknown = store.stale_holds(DAY, &blind).await.unwrap();
        assert_eq!((unknown.total, unknown.unknown), (3, 3));
        assert!(unknown.holds.iter().all(|hold| hold.release.is_none()));
        assert!(unknown.holds[0].next_step().contains("look at"));
        assert!(unknown.holds[2].next_step().contains("tend msg cancel"));
        // Neither ends once both sides are gone: it says what settles it.
        for hold in &unknown.holds {
            assert!(hold.next_step().contains(STILL_UNKNOWN), "{hold:?}");
        }

        // A closed launch is never established gone; its way out is retire.
        let mut launch = unknown.holds[2].clone();
        launch.recipient_session = format!("{}x", super::super::PENDING_LAUNCH_PREFIX);
        launch.interruption =
            Some(super::super::spawn_coordination::LAUNCH_CLOSED_AFTER_WAKE.into());
        assert!(launch.next_step().contains("tend msg retire"));
        // A wake that never finished blocks the release of a gone recipient.
        let mut woken = left.holds[0].clone();
        woken.wake_in_flight = true;
        assert!(woken.next_step().contains("cannot be released while"));
        assert!(woken.next_step().contains("resume the recipient's session"));
        woken.liveness = HolderLiveness::Alive;
        assert!(woken.next_step().contains("ask it to reply"));

        assert_eq!(store.stale_holds(0, &gone()).await.unwrap().total, 4);
        assert_eq!(store.stale_holds(30 * DAY, &gone()).await.unwrap().total, 0);
        assert_eq!(*store.requests.read().await, before, "nothing changed");
    }

    /// More holds than one list carries, some dated ahead of the clock.
    #[tokio::test]
    async fn a_cut_list_counts_every_hold_and_a_date_far_ahead_hides_none() {
        const DAY: u64 = 86_400;
        let fx = fixture();
        let store = load(&fx.db).await;
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let now = OffsetDateTime::now_utc();
        let mut rows = Vec::new();
        for n in 0..=MAX_LISTED {
            // The same request again within a while is the same row.
            let new = NewRequest {
                body: format!("edit {n}"),
                ..task()
            };
            let request = store
                .create(lead.clone(), holder.clone(), new)
                .await
                .unwrap();
            let mut row = get(&store, &request.id).await;
            row.created_at = if n == 0 {
                now + time::Duration::days(40)
            } else {
                now - time::Duration::days(3) + time::Duration::minutes(i64::try_from(n).unwrap())
            };
            rows.push(row);
        }
        store.commit_request_rows(&rows).await.unwrap();

        let list = store.stale_holds(DAY, &gone()).await.unwrap();
        assert_eq!((list.total, list.gone), (MAX_LISTED + 1, MAX_LISTED + 1));
        let listed: Vec<_> = list.holds.iter().map(|h| h.request_id.as_str()).collect();
        let oldest: Vec<_> = rows[1..].iter().map(|r| r.id.as_str()).collect();
        assert_eq!(listed, oldest, "the oldest, cut at the limit");

        // A date a little ahead is recent, not stale.
        rows[0].created_at = now + time::Duration::hours(1);
        store.commit_request_rows(&rows[..1]).await.unwrap();
        let list = store.stale_holds(DAY, &gone()).await.unwrap();
        assert_eq!(list.total, MAX_LISTED);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one hold from refusal through restart
    async fn a_gone_home_holder_is_released_once_durably_and_admits_one_writer() {
        let fx = fixture();
        let store = load(&fx.db).await;
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let writer = agent("%43", "writer", &fx.repo);
        let second = agent("%44", "second", &fx.repo);
        let held = store
            .create(lead.clone(), holder.clone(), task())
            .await
            .unwrap();
        assert_eq!(held.execute_scope.as_deref(), Some(&[fx.home.clone()][..]));
        store.claim_by_id(&holder, &held.id).await.unwrap();
        interrupt(&store, &held, "binding_unavailable").await;
        // An unrelated person's decision, which nothing here touches.
        let question = store
            .create(
                lead.clone(),
                Participant::console(lead.room.clone()),
                NewRequest {
                    kind: RequestKind::Question,
                    human_action: Some(HumanAction::Choice),
                    expects_reply: true,
                    body: "ship?".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        // The owner's follow-up to a session in the checkout is refused:
        // `$HOME` holds it.
        let refused = store.create(lead.clone(), writer.clone(), task()).await;
        assert!(
            matches!(&refused, Err(CollaborationError::PathOverlap { request_id, .. }) if *request_id == held.id),
            "{refused:?}"
        );
        let registry = gone();
        let review = store.review_hold(&held.id, &registry).await.unwrap();
        assert_eq!(review.status, RequestStatus::Claimed);
        assert_eq!(review.recipient_session, "holder");
        assert_eq!(review.scope, std::slice::from_ref(&fx.home));
        assert_eq!(
            review.liveness,
            HolderLiveness::Gone {
                causes: vec![GoneCause::PaneGone]
            }
        );
        assert_eq!(review.release, Some(HoldRelease::Retire), "{review:?}");
        let summary = store.hold_summary(&held.id, &registry).await.unwrap();
        assert!(summary.contains("claimed") && summary.contains("gone (pane gone)"));
        // A preview changes nothing.
        let before = store.requests.read().await.clone();
        let changes = store.subscribe();
        let (preview, previewed) = store
            .release_hold(
                &held.id,
                "holder exited",
                "pane %42 gone",
                None,
                &registry,
                true,
            )
            .await
            .unwrap();
        assert_eq!(preview.status, RequestStatus::Cancelled);
        assert_eq!(previewed.revision, review.revision);
        assert_eq!(*store.requests.read().await, before);
        assert!(!changes.has_changed().unwrap());
        // A commit needs the preview's revision.
        for revision in [None, Some("hold_000000000000000000000000")] {
            assert!(store
                .release_hold(
                    &held.id,
                    "holder exited",
                    "pane %42 gone",
                    revision,
                    &registry,
                    false
                )
                .await
                .is_err());
        }
        assert_eq!(*store.requests.read().await, before);
        let (released, _) = store
            .release_hold(
                &held.id,
                "holder exited",
                "pane %42 gone",
                Some(&review.revision),
                &registry,
                false,
            )
            .await
            .unwrap();
        assert_eq!(released.status, RequestStatus::Cancelled);
        assert!(released.reply.is_none());
        assert!(!released.peer_interrupted());
        let action = get(&store, &format!("action-{}", held.id)).await;
        assert_eq!(action.status, RequestStatus::Cancelled);
        assert_eq!(get(&store, &question.id).await, question);
        // Idempotent: the same release again returns the released row.
        let (again, _) = store
            .release_hold(
                &held.id,
                "holder exited",
                "pane %42 gone",
                Some(&review.revision),
                &registry,
                false,
            )
            .await
            .unwrap();
        assert_eq!(again, released);
        drop(store);
        // After a restart: released, and exactly one competing writer gets in.
        let store = load(&fx.db).await;
        assert_eq!(get(&store, &held.id).await, released);
        // Two writers race for the released files: exactly one gets them.
        let (a, b) = tokio::join!(
            store.create(lead.clone(), writer.clone(), task()),
            store.create(lead.clone(), second.clone(), task()),
        );
        let (admitted, refused) = match (a, b) {
            (Ok(admitted), refused @ Err(_)) | (refused @ Err(_), Ok(admitted)) => {
                (admitted, refused)
            }
            other => panic!("exactly one writer: {other:?}"),
        };
        assert!(
            matches!(&refused, Err(CollaborationError::PathOverlap { request_id, .. }) if *request_id == admitted.id),
            "{refused:?}"
        );
        // The old session cannot take it again; its late report is kept
        // without reopening it.
        assert!(store.claim_by_id(&holder, &held.id).await.is_err());
        let late = store
            .reply(
                &holder,
                &held.id,
                RequestStatus::Completed,
                "late".into(),
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(late.status, RequestStatus::Cancelled);
        assert_eq!(late.late_replies.len(), 1);
    }

    /// A follow-up to `to` as a dashboard's reaches the host: from the
    /// console, under a dispatch id, naming no files. `verified`: from the
    /// person's device, not from an agent on another host.
    async fn follow_up(
        store: &CollaborationStore,
        registry: &crate::state::Store,
        to: &Participant,
        dispatch: u128,
        verified: bool,
    ) -> Result<CollaborationRequest, CollaborationError> {
        let console = Participant::console(to.room.clone());
        let dispatch = uuid::Uuid::from_u128(dispatch).to_string();
        let mut provenance: super::super::CollaborationProvenance =
            serde_json::from_value(serde_json::json!({
                "client_kind": "unknown", "origin_match": "unverifiable"
            }))
            .unwrap();
        provenance.owner = verified.then(|| {
            Box::new(crate::owner_attestation::VerifiedOwner {
                op: crate::owner_attestation::AttestedOp::Followup,
                request_id: format!("dispatch-{dispatch}"),
                attestation_id: dispatch.clone(),
                hub_node: crate::fleet::NodeId::parse("00000000-0000-4000-8000-000000000001")
                    .unwrap(),
                hub_label: "hub".into(),
                device_id: "dev".into(),
                device_label: "phone".into(),
                owner: "owner".into(),
                verified_at: OffsetDateTime::now_utc(),
            })
        });
        let input = NewRequest {
            dispatch_id: Some(dispatch),
            ..task()
        };
        store
            .create_watching(
                Some(registry),
                console,
                to.clone(),
                input,
                Some(provenance),
                None,
                None,
            )
            .await
    }

    fn holder_id() -> AgentId {
        AgentId {
            kind: AgentKind::Codex,
            session_id: "holder".into(),
            surface: None,
            pane: Some("%42".into()),
            tmux_socket: Some("default".into()),
            cwd: None,
        }
    }

    /// `holder`'s session on this host, idle since it started `ago`.
    async fn idle_since(ago: time::Duration) -> crate::state::Store {
        let registry = gone();
        registry
            .apply(&AgentEvent::Started {
                id: holder_id(),
                at: OffsetDateTime::now_utc() - ago,
            })
            .await;
        registry
    }

    /// A command from the phone waited out its six hours behind one a
    /// session had finished days before, answered in its pane, and never
    /// replied to.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one holder through every reason to wait
    async fn a_rested_follow_up_does_not_hold_back_the_persons_next_one() {
        let fx = fixture();
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let holder = agent("%42", "holder", &fx.home);
        let writer = agent("%43", "writer", &fx.repo);
        let rested = idle_since(time::Duration::minutes(5)).await;
        let held = follow_up(&store, &rested, &holder, 1, true).await.unwrap();
        let refused = |result: Result<CollaborationRequest, CollaborationError>| {
            assert!(
                matches!(&result, Err(CollaborationError::PathOverlap { request_id, .. })
                    if *request_id == held.id),
                "{result:?}"
            );
        };
        // Not taken yet.
        refused(follow_up(&store, &rested, &writer, 2, true).await);
        store.claim_by_id(&holder, &held.id).await.unwrap();
        // Taken just now.
        refused(follow_up(&store, &rested, &writer, 2, true).await);
        let mut row = get(&store, &held.id).await;
        row.claimed_at = Some(OffsetDateTime::now_utc() - time::Duration::hours(1));
        store.commit_request_rows(&[row.clone()]).await.unwrap();

        // As it is now it holds nothing back, so what follows is refused for
        // the reason named and no other.
        let agents = rested.hold().await.agents();
        let passed = {
            let rows = store.requests.read().await;
            rested_holds(&rows, &agents, OffsetDateTime::now_utc())
        };
        assert_eq!(passed, [held.id.clone()].into());
        // Not positively at rest: gone, or idle only for a moment.
        refused(follow_up(&store, &gone(), &writer, 2, true).await);
        let just_now = idle_since(time::Duration::ZERO).await;
        refused(follow_up(&store, &just_now, &writer, 2, true).await);
        // Files were named, or an agent sent it: an ordinary reservation.
        for change in [
            (|row: &mut CollaborationRequest| row.paths = vec!["src".into()])
                as fn(&mut CollaborationRequest),
            // As an agent on another host sends it.
            |row| row.provenance.as_mut().unwrap().owner = None,
            |row| row.wake_delivery = Some(WakeDeliveryState::Prepared),
        ] {
            let mut other = row.clone();
            change(&mut other);
            store.commit_request_rows(&[other]).await.unwrap();
            refused(follow_up(&store, &rested, &writer, 2, true).await);
        }
        // Work it handed on is still open.
        let mut child = row.clone();
        child.id = "child".into();
        child.from = holder.clone();
        child.to = agent("%50", "child", &fx.home);
        child.parent_request_id = Some(held.id.clone());
        child.allow_path_overlap = true;
        child.execute_scope = None;
        child.dispatch_id = None;
        child.status = RequestStatus::Queued;
        store
            .commit_request_rows(&[row.clone(), child.clone()])
            .await
            .unwrap();
        refused(follow_up(&store, &rested, &writer, 2, true).await);
        child.status = RequestStatus::Completed;
        child.expects_reply = false;
        store.commit_request_rows(&[child]).await.unwrap();

        // Other senders wait on it as before; the person's next does not.
        let lead = agent("%1", "lead", &fx.repo);
        let from_agent = store
            .create_watching(
                Some(&rested),
                lead,
                writer.clone(),
                task(),
                None,
                None,
                None,
            )
            .await;
        refused(from_agent);
        refused(follow_up(&store, &rested, &writer, 4, false).await);
        // Something the session asked before it took the follow-up.
        let mut asked = row.clone();
        asked.id = "asked".into();
        asked.from = holder.clone();
        asked.to = agent("%50", "child", &fx.home);
        asked.kind = RequestKind::Question;
        asked.work_mode = WorkMode::ReadOnly;
        asked.execute_scope = None;
        asked.dispatch_id = None;
        asked.created_at = row.created_at - time::Duration::hours(2);
        asked.status = RequestStatus::Queued;
        store.commit_request_rows(&[asked.clone()]).await.unwrap();
        refused(follow_up(&store, &rested, &writer, 2, true).await);
        asked.status = RequestStatus::Cancelled;
        asked.expects_reply = false;
        store.commit_request_rows(&[asked]).await.unwrap();
        // It works again by the time the next one reserves.
        resume(&rested, "holder").await;
        rested
            .apply(&AgentEvent::PromptSubmitted {
                id: holder_id(),
                prompt: "go on".into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        refused(follow_up(&store, &rested, &writer, 2, true).await);
        let rested = idle_since(time::Duration::minutes(5)).await;
        let next = follow_up(&store, &rested, &writer, 2, true).await.unwrap();
        assert_eq!(next.to.agent_session_id, "writer");
        // Its own reservation is untouched, and the new one holds.
        assert_eq!(get(&store, &held.id).await, row);
        let third = agent("%44", "third", &fx.repo);
        assert!(matches!(
            follow_up(&store, &rested, &third, 3, true).await,
            Err(CollaborationError::PathOverlap { request_id, .. }) if request_id == next.id
        ));
        // The same follow-up again is the same request.
        let again = follow_up(&store, &rested, &writer, 2, true).await.unwrap();
        assert_eq!(again.id, next.id);
    }

    /// A prompt that arrives while the next follow-up is being stored waits
    /// for it: the session is not put to work between the two.
    #[tokio::test]
    async fn a_rested_session_stays_at_rest_until_the_next_follow_up_is_stored() {
        let fx = fixture();
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let holder = agent("%42", "holder", &fx.home);
        let writer = agent("%43", "writer", &fx.repo);
        let registry = idle_since(time::Duration::minutes(5)).await;
        let held = follow_up(&store, &registry, &holder, 1, true)
            .await
            .unwrap();
        store.claim_by_id(&holder, &held.id).await.unwrap();
        let mut row = get(&store, &held.id).await;
        row.claimed_at = Some(OffsetDateTime::now_utc() - time::Duration::hours(1));
        store.commit_request_rows(&[row]).await.unwrap();

        let moment = std::time::Duration::from_millis(100);
        // The commit cannot write while the mailbox is being read.
        let reading = store.requests.read().await;
        let mut next = Box::pin(follow_up(&store, &registry, &writer, 2, true));
        assert!(tokio::time::timeout(moment, &mut next).await.is_err());
        let event = AgentEvent::PromptSubmitted {
            id: holder_id(),
            prompt: "go on".into(),
            at: OffsetDateTime::now_utc(),
        };
        let mut prompt = Box::pin(registry.apply(&event));
        assert!(tokio::time::timeout(moment, &mut prompt).await.is_err());
        drop(reading);
        next.await.unwrap();
        prompt.await;
    }

    #[tokio::test]
    async fn live_unknown_and_unfinished_holders_stay_held() {
        let fx = fixture();
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let writer = agent("%43", "writer", &fx.repo);
        let held = store
            .create(lead.clone(), holder.clone(), task())
            .await
            .unwrap();
        store.claim_by_id(&holder, &held.id).await.unwrap();
        let blocked = |review: &HoldReview, why: &str| {
            assert!(review.release.is_none(), "{review:?}");
            assert!(
                review.blocked.as_deref().is_some_and(|b| b.contains(why)),
                "{review:?}"
            );
        };
        // Claimed, not interrupted: operator-reviewed elsewhere, never here.
        let review = store.review_hold(&held.id, &gone()).await.unwrap();
        blocked(&review, "claimed work");
        // A provider pause on a live session.
        interrupt(&store, &held, "rate_limited").await;
        let live = gone();
        resume(&live, "holder").await;
        let review = store.review_hold(&held.id, &live).await.unwrap();
        assert_eq!(review.liveness, HolderLiveness::Alive);
        blocked(&review, "alive");
        // No scan, or a server restarted since the binding with the pane id
        // reused: not established gone.
        for registry in [crate::state::Store::default(), registry(B, &["%42"])] {
            let review = store.review_hold(&held.id, &registry).await.unwrap();
            assert_eq!(review.liveness, HolderLiveness::Unknown);
            blocked(&review, "unknown");
            assert!(store
                .release_hold(&held.id, "r", "e", Some(&review.revision), &registry, false)
                .await
                .is_err());
        }
        // A wake on its way.
        let mut row = get(&store, &held.id).await;
        row.wake_delivery = Some(WakeDeliveryState::Prepared);
        store.commit_request_rows(&[row.clone()]).await.unwrap();
        blocked(&store.review_hold(&held.id, &gone()).await.unwrap(), "wake");
        row.wake_delivery = None;
        store.commit_request_rows(&[row.clone()]).await.unwrap();
        // Follow-on work handed to a live agent.
        let mut child = row.clone();
        child.id = format!("child-{}", held.id);
        child.from = holder.clone();
        child.to = agent("%50", "child", &fx.home);
        child.parent_request_id = Some(held.id.clone());
        child.allow_path_overlap = true;
        child.status = RequestStatus::Queued;
        child.interruption = None;
        store.commit_request_rows(&[child.clone()]).await.unwrap();
        let registry = gone();
        resume(&registry, "child").await;
        let review = store.review_hold(&held.id, &registry).await.unwrap();
        assert_eq!(review.open_follow_on, [child.id.clone()]);
        blocked(&review, "follow-on");
        // Its recipient gone does not end it: an open child (here with no
        // reservation of its own) still blocks.
        let review = store.review_hold(&held.id, &gone()).await.unwrap();
        assert_eq!(review.open_follow_on, [child.id.clone()]);
        blocked(&review, "follow-on");
        // Below a finished child, a grandchild still being woken in a gone
        // pane holds it too.
        child.status = RequestStatus::Completed;
        let mut grandchild = child.clone();
        grandchild.id = format!("grandchild-{}", held.id);
        grandchild.parent_request_id = Some(child.id.clone());
        grandchild.to = agent("%42", "holder", &fx.home);
        grandchild.status = RequestStatus::Queued;
        grandchild.wake_delivery = Some(WakeDeliveryState::Prepared);
        store
            .commit_request_rows(&[child.clone(), grandchild.clone()])
            .await
            .unwrap();
        let review = store.review_hold(&held.id, &gone()).await.unwrap();
        assert_eq!(review.open_follow_on, [grandchild.id.clone()]);
        blocked(&review, "follow-on");
        // A launch still pending.
        let mut pending = get(&store, &held.id).await;
        pending.to.agent_session_id = "pending-launch:l1".into();
        store.commit_request_rows(&[pending]).await.unwrap();
        let review = store.review_hold(&held.id, &gone()).await.unwrap();
        assert_eq!(review.liveness, HolderLiveness::Unknown);
        // Through all of it the overlap check never relaxed.
        assert!(matches!(
            store.create(lead, writer, task()).await,
            Err(CollaborationError::PathOverlap { .. })
        ));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // each change between preview and commit
    async fn a_stale_preview_is_refused_and_a_queued_hold_expires_exactly() {
        let fx = fixture();
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let registry = gone();
        let changes: [Change; 5] = [
            ("wake", |row| {
                row.wake_delivery = Some(WakeDeliveryState::Prepared);
            }),
            ("notified", |row| {
                row.notified_at = Some(OffsetDateTime::now_utc());
            }),
            ("rebind", |row| {
                row.to.agent_session_id = "holder-2".into();
            }),
            ("update", |row| {
                row.updates.push(CollaborationUpdate {
                    sequence: 1,
                    author: row.to.clone(),
                    body: "still at it".into(),
                    at: OffsetDateTime::now_utc(),
                    key: None,
                    question: false,
                    answers: None,
                });
            }),
            ("interrupt", |row| {
                row.interruption = Some(PeerInterruption {
                    request_id: row.id.clone(),
                    reason: "binding_unavailable".into(),
                    active: true,
                    observed_at: row.created_at,
                    reset_at: None,
                    action_request_id: None,
                    decision: None,
                    healthy_since: None,
                    reason_since: None,
                });
            }),
        ];
        for (name, change) in changes {
            let held = store
                .create(lead.clone(), holder.clone(), task())
                .await
                .unwrap();
            let review = store.review_hold(&held.id, &registry).await.unwrap();
            assert_eq!(
                review.release,
                Some(HoldRelease::Expire),
                "{name}: {review:?}"
            );
            let mut row = get(&store, &held.id).await;
            change(&mut row);
            store.commit_request_rows(&[row]).await.unwrap();
            let refused = store
                .release_hold(&held.id, "r", "e", Some(&review.revision), &registry, false)
                .await;
            assert!(
                matches!(&refused, Err(CollaborationError::InvalidRetirement(m)) if m.contains("changed since the preview")),
                "{name}: {refused:?}"
            );
            // Cleared for the next case.
            store
                .commit_request_rows(&[CollaborationRequest {
                    status: RequestStatus::Cancelled,
                    ..get(&store, &held.id).await
                }])
                .await
                .unwrap();
        }
        // A claim, and a resume of the gone session, between preview and
        // commit.
        let held = store
            .create(lead.clone(), holder.clone(), task())
            .await
            .unwrap();
        let review = store.review_hold(&held.id, &registry).await.unwrap();
        let resumed = gone();
        resume(&resumed, "holder").await;
        assert!(store
            .release_hold(&held.id, "r", "e", Some(&review.revision), &resumed, false)
            .await
            .is_err());
        store.claim_by_id(&holder, &held.id).await.unwrap();
        assert!(store
            .release_hold(&held.id, "r", "e", Some(&review.revision), &registry, false)
            .await
            .is_err());
        assert_eq!(get(&store, &held.id).await.status, RequestStatus::Claimed);
        // A queued hold whose wake reached the gone session expires exactly,
        // and its old session cannot claim it.
        let held = store
            .create(lead.clone(), holder.clone(), task())
            .await
            .unwrap();
        let mut row = get(&store, &held.id).await;
        row.notified_at = Some(OffsetDateTime::now_utc());
        store.commit_request_rows(&[row]).await.unwrap();
        let review = store.review_hold(&held.id, &registry).await.unwrap();
        let (expired, _) = store
            .release_hold(
                &held.id,
                "never ran",
                "pane gone",
                Some(&review.revision),
                &registry,
                false,
            )
            .await
            .unwrap();
        assert_eq!(expired.status, RequestStatus::Expired);
        assert!(expired.retirement.is_some());
        assert!(store.claim_by_id(&holder, &held.id).await.is_err());
        assert!(store
            .claim_for(&holder)
            .await
            .unwrap()
            .iter()
            .all(|r| r.id != held.id));
    }

    async fn assert_stale(
        store: &CollaborationStore,
        id: &str,
        revision: &str,
        registry: &crate::state::Store,
        case: &str,
    ) {
        let before = get(store, id).await;
        let refused = store
            .release_hold(id, "r", "e", Some(revision), registry, false)
            .await;
        assert!(
            matches!(&refused, Err(CollaborationError::InvalidRetirement(m)) if m.contains("changed since the preview")),
            "{case}: {refused:?}"
        );
        assert_eq!(get(store, id).await, before, "{case}");
    }

    /// The mailbox's own operations, and a resume seen by the same
    /// registry, between preview and commit.
    #[tokio::test]
    async fn real_changes_between_preview_and_commit_invalidate_it() {
        let fx = fixture();
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let registry = gone();
        let fresh = || async {
            let held = store
                .create(lead.clone(), holder.clone(), task())
                .await
                .unwrap();
            let review = store.review_hold(&held.id, &registry).await.unwrap();
            assert_eq!(review.release, Some(HoldRelease::Expire));
            (held.id, review.revision)
        };
        let (id, revision) = fresh().await;
        assert!(store
            .prepare_direct_wake(&holder, &id)
            .await
            .unwrap()
            .is_some());
        assert_stale(&store, &id, &revision, &registry, "wake").await;
        if store.cancel_for(&lead, &id).await.is_err() {
            store
                .reply(
                    &holder,
                    &id,
                    RequestStatus::Completed,
                    "done".into(),
                    vec![],
                )
                .await
                .unwrap();
        }
        let (id, revision) = fresh().await;
        store
            .mark_wake_notified(&id, OffsetDateTime::now_utc())
            .await
            .unwrap();
        assert_stale(&store, &id, &revision, &registry, "notified").await;
        if store.cancel_for(&lead, &id).await.is_err() {
            store
                .reply(
                    &holder,
                    &id,
                    RequestStatus::Completed,
                    "done".into(),
                    vec![],
                )
                .await
                .unwrap();
        }
        let (id, revision) = fresh().await;
        assert!(store
            .rebind_recipient(&id, &holder, agent("%45", "holder-2", &fx.home))
            .await
            .unwrap()
            .is_some());
        assert_stale(&store, &id, &revision, &registry, "rebind").await;
        store.cancel_for(&lead, &id).await.unwrap();
        let (id, revision) = fresh().await;
        store.claim_by_id(&holder, &id).await.unwrap();
        assert_stale(&store, &id, &revision, &registry, "claim").await;
        let revision = store.review_hold(&id, &registry).await.unwrap().revision;
        store
            .update_request(&holder, &id, "still at it".into())
            .await
            .unwrap();
        assert_stale(&store, &id, &revision, &registry, "update").await;
        store
            .reply(
                &holder,
                &id,
                RequestStatus::Completed,
                "done".into(),
                vec![],
            )
            .await
            .unwrap();
        let (id, revision) = fresh().await;
        store
            .reply(
                &holder,
                &id,
                RequestStatus::Completed,
                "done".into(),
                vec![],
            )
            .await
            .unwrap();
        assert!(matches!(
            store
                .release_hold(&id, "r", "e", Some(&revision), &registry, false)
                .await,
            Err(CollaborationError::AlreadyTerminal(_))
        ));
        assert_eq!(get(&store, &id).await.status, RequestStatus::Completed);
        // The gone session resumes in the same registry after the preview.
        let (id, revision) = fresh().await;
        resume(&registry, "holder").await;
        assert_stale(&store, &id, &revision, &registry, "resume").await;
    }

    /// The older cleanup paths never end a session's execute reservation:
    /// legacy expiry skips it, and the operator's retirement refuses it,
    /// except a row still addressed to a closed worker launch.
    #[tokio::test]
    async fn legacy_cleanup_leaves_execute_holds_to_the_reviewed_release() {
        let fx = fixture();
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let queued = store
            .create(lead.clone(), holder.clone(), task())
            .await
            .unwrap();
        let future = OffsetDateTime::now_utc() + time::Duration::days(1);
        assert!(store
            .expire_queued_filtered(future, false, false, Some(&queued.id))
            .await
            .unwrap()
            .is_empty());
        assert!(store
            .expire_queued_filtered(future, false, false, None)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(get(&store, &queued.id).await.status, RequestStatus::Queued);
        let claimed = store.create(lead, holder.clone(), task()).await;
        // Same recipient: queued in turn, not an overlap.
        let claimed = claimed.unwrap();
        store.claim_by_id(&holder, &claimed.id).await.unwrap();
        interrupt(&store, &claimed, "binding_unavailable").await;
        let refused = store
            .retire_request_by_operator(&claimed.id, "r", "e", &gone(), false)
            .await;
        assert!(
            matches!(&refused, Err(CollaborationError::InvalidRetirement(m)) if m.contains("release-hold")),
            "{refused:?}"
        );
        let mut launch = get(&store, &claimed.id).await;
        assert!(needs_reviewed_release(&launch));
        launch.to.agent_session_id = format!("{}l1", super::super::PENDING_LAUNCH_PREFIX);
        launch.interruption.as_mut().unwrap().reason =
            super::super::spawn_coordination::LAUNCH_CLOSED_AFTER_WAKE.into();
        assert!(!needs_reviewed_release(&launch));
        launch.to.agent_session_id = "pending-pane:%42".into();
        assert!(needs_reviewed_release(&launch));
        // Legacy expiry, exact or by age, leaves even a closed launch's row
        // whose delivery began (notified, or a wake in flight) alone.
        for wake in [false, true] {
            let mut row = launch.clone();
            row.id = format!("launch-{wake}");
            row.to.agent_session_id = format!("{}l{wake}", super::super::PENDING_LAUNCH_PREFIX);
            row.status = RequestStatus::Queued;
            row.claimed_at = None;
            row.interruption.as_mut().unwrap().action_request_id = None;
            if wake {
                row.wake_delivery = Some(WakeDeliveryState::Prepared);
            } else {
                row.notified_at = Some(OffsetDateTime::now_utc());
            }
            store.commit_request_rows(&[row.clone()]).await.unwrap();
            for exact in [Some(row.id.as_str()), None] {
                assert!(store
                    .expire_queued_filtered(future, false, false, exact)
                    .await
                    .unwrap()
                    .is_empty());
            }
            assert_eq!(get(&store, &row.id).await.status, RequestStatus::Queued);
        }
    }

    /// One recovery item can cover several interrupted requests to the same
    /// recipient: releasing one keeps the item for the others.
    #[tokio::test]
    async fn a_shared_recovery_item_survives_releasing_one_of_its_requests() {
        for first_released_first in [true, false] {
            let fx = fixture();
            let store = CollaborationStore::in_memory(CollaborationOptions::default());
            let lead = agent("%1", "lead", &fx.repo);
            let holder = agent("%42", "holder", &fx.home);
            let first = store
                .create(lead.clone(), holder.clone(), task())
                .await
                .unwrap();
            let second = store
                .create(lead.clone(), holder.clone(), task())
                .await
                .unwrap();
            store.claim_by_id(&holder, &first.id).await.unwrap();
            store.claim_by_id(&holder, &second.id).await.unwrap();
            interrupt(&store, &first, "binding_unavailable").await;
            let action = format!("action-{}", first.id);
            let mut covered = get(&store, &second.id).await;
            let mut info = get(&store, &first.id).await.interruption.unwrap();
            info.request_id = covered.id.clone();
            covered.interruption = Some(info);
            store.commit_request_rows(&[covered]).await.unwrap();
            let registry = gone();
            let order = if first_released_first {
                [&first.id, &second.id]
            } else {
                [&second.id, &first.id]
            };
            for (n, id) in order.into_iter().enumerate() {
                let review = store.review_hold(id, &registry).await.unwrap();
                assert_eq!(review.release, Some(HoldRelease::Retire), "{review:?}");
                store
                    .release_hold(
                        id,
                        "holder exited",
                        "pane gone",
                        Some(&review.revision),
                        &registry,
                        false,
                    )
                    .await
                    .unwrap();
                // Open while another request still needs the person's
                // choice; closed with the last of them.
                assert_eq!(
                    get(&store, &action).await.status.is_terminal(),
                    n == 1,
                    "order {first_released_first}, step {n}"
                );
            }
        }
    }

    /// A pathless request in or above home holds nothing (stored before
    /// that rule or after): it is not a hold, so the older cleanup paths
    /// handle it as before and it never blocks a writer.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_pathless_home_request_is_not_a_hold() {
        let fx = fixture();
        let _home = super::super::execute_overlap::set_test_home(fx.home.clone().into());
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let fresh = store
            .create(lead.clone(), holder.clone(), task())
            .await
            .unwrap();
        assert_eq!(fresh.execute_scope.as_deref(), Some(&[][..]));
        // As an older build stored it: the whole home.
        let mut legacy = fresh.clone();
        legacy.id = "legacy-home".into();
        legacy.execute_scope = Some(vec![fx.home.clone()]);
        store.commit_request_rows(&[legacy.clone()]).await.unwrap();
        for id in [&fresh.id, &legacy.id] {
            let row = get(&store, id).await;
            assert!(!is_hold(&row), "{id}");
            assert!(!needs_reviewed_release(&row), "{id}");
            let review = store.review_hold(id, &gone()).await.unwrap();
            assert!(review.scope.is_empty());
            assert!(review
                .blocked
                .is_some_and(|b| b.contains("not an open execute reservation")));
        }
        store
            .create(lead.clone(), agent("%43", "writer", &fx.repo), task())
            .await
            .unwrap();
        let future = OffsetDateTime::now_utc() + time::Duration::days(1);
        let expired = store
            .expire_queued_filtered(future, false, false, Some(&legacy.id))
            .await
            .unwrap();
        assert_eq!(expired.len(), 1);
    }

    /// The backlog sends every interrupted execute request to `tend msg
    /// hold`. One that holds no paths has nothing to release there, so the
    /// review names the command that does end it, and that command works.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_interrupted_request_that_holds_no_paths_is_pointed_to_retire() {
        let fx = fixture();
        let _home = super::super::execute_overlap::set_test_home(fx.home.clone().into());
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let sent = store
            .create(lead.clone(), holder.clone(), task())
            .await
            .unwrap();
        store.claim_by_id(&holder, &sent.id).await.unwrap();
        // Still running, as far as tend knows: nothing but a reply ends it.
        let running = store.review_hold(&sent.id, &gone()).await.unwrap();
        assert!(!running.next_step().contains("msg retire"), "{running:?}");

        interrupt(&store, &get(&store, &sent.id).await, "binding_unavailable").await;
        let blind = crate::state::Store::default();
        for registry in [&gone(), &blind] {
            let review = store.review_hold(&sent.id, registry).await.unwrap();
            assert!(review.scope.is_empty() && review.release.is_none());
            let next = review.next_step();
            assert!(
                next.contains(&format!("tend msg retire {}", sent.id)),
                "{next}"
            );
            assert!(next.contains("evidence"), "{next}");
        }
        // While its recipient is there, a reply is still what ends it.
        let live = gone();
        resume(&live, "holder").await;
        let alive = store.review_hold(&sent.id, &live).await.unwrap();
        assert!(!alive.next_step().contains("msg retire"), "{alive:?}");
        assert!(alive.next_step().contains("ask it to reply"), "{alive:?}");
        // The advice holds: the operator's preview accepts it.
        store
            .retire_request_by_operator(&sent.id, "stop", "holder exited", &gone(), true)
            .await
            .unwrap();
        // release-hold refuses it with the same way out.
        let refused = store
            .release_hold(&sent.id, "stop", "gone", None, &gone(), true)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("tend msg retire"), "{refused}");

        // A wake nobody confirmed: retire still ends it once the recipient
        // is not there, and is not named while it is.
        let mut woken = get(&store, &sent.id).await;
        woken.wake_delivery = Some(WakeDeliveryState::Prepared);
        store.commit_request_rows(&[woken]).await.unwrap();
        let review = store.review_hold(&sent.id, &gone()).await.unwrap();
        assert!(review.next_step().contains("msg retire"), "{review:?}");
        store
            .retire_request_by_operator(&sent.id, "stop", "gone", &gone(), true)
            .await
            .unwrap();
        let review = store.review_hold(&sent.id, &live).await.unwrap();
        assert!(!review.next_step().contains("msg retire"), "{review:?}");

        // A real reservation still goes through the reviewed release.
        let held = store
            .create(lead, agent("%43", "writer", &fx.repo), task())
            .await
            .unwrap();
        interrupt(&store, &get(&store, &held.id).await, "binding_unavailable").await;
        let review = store.review_hold(&held.id, &gone()).await.unwrap();
        assert!(!review.next_step().contains("msg retire"), "{review:?}");
    }

    /// A wake that an earlier tendd began and never confirmed. The operator
    /// may end that request once the recipient is not there and this tendd
    /// has not begun to type it; nothing is typed afterwards.
    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one row through a restart
    async fn a_wake_an_earlier_daemon_left_is_retired_only_without_its_recipient() {
        let fx = fixture();
        let holder = agent("%42", "holder", &fx.home);
        let question = || NewRequest {
            body: "look".into(),
            ..NewRequest::default()
        };
        let before = load(&fx.db).await;
        let sent = before
            .create(agent("%1", "lead", &fx.repo), holder.clone(), question())
            .await
            .unwrap();
        before
            .prepare_direct_wake(&holder, &sent.id)
            .await
            .unwrap()
            .unwrap();
        interrupt(
            &before,
            &get(&before, &sent.id).await,
            "binding_unavailable",
        )
        .await;
        let retire = |store: std::sync::Arc<CollaborationStore>,
                      registry: crate::state::Store,
                      execute: bool| {
            let id = sent.id.clone();
            async move {
                store
                    .retire_request_by_operator(&id, "stop", "pane closed", &registry, !execute)
                    .await
                    .map_err(|error| error.to_string())
            }
        };
        // The daemon that began it may still be typing.
        let refused = retire(before.clone(), gone(), true).await.unwrap_err();
        assert!(refused.contains("may still be typing"), "{refused}");
        assert!(refused.contains("once tendd has restarted"), "{refused}");
        drop(before);

        let store = load(&fx.db).await;
        let blind = crate::state::Store::default;
        let live = gone();
        resume(&live, "holder").await;
        let refused = retire(store.clone(), live, true).await.unwrap_err();
        assert!(refused.contains("its recipient is alive"), "{refused}");
        // Everything but the operator's own command still refuses it.
        assert!(store
            .retire_request(&sent.id, "stop", "pane closed", false)
            .await
            .is_err());
        retire(store.clone(), blind(), false).await.unwrap();
        retire(store.clone(), gone(), false).await.unwrap();

        // Text that waits for its Enter: only a recipient established gone.
        let stored = get(&store, &sent.id).await;
        let mut typed = stored.clone();
        typed.wake_delivery = Some(WakeDeliveryState::PromptWritten);
        store.commit_request_rows(&[typed]).await.unwrap();
        let refused = retire(store.clone(), blind(), true).await.unwrap_err();
        assert!(refused.contains("its recipient is unknown"), "{refused}");
        let shown = retire(store.clone(), gone(), false).await.unwrap();
        assert_eq!(
            shown.retirement.unwrap().unconfirmed_wake,
            Some(WakeDeliveryState::PromptWritten)
        );

        // An execute reservation stays with the reviewed release, also the
        // closed launch that `retire` takes without a wake.
        let mut held = stored.clone();
        held.work_mode = WorkMode::Execute;
        held.execute_scope = Some(vec![fx.repo.clone()]);
        held.to.agent_session_id = format!("{}l1", super::super::PENDING_LAUNCH_PREFIX);
        held.interruption.as_mut().unwrap().reason =
            super::super::spawn_coordination::LAUNCH_CLOSED_AFTER_WAKE.into();
        assert!(is_hold(&held) && !needs_reviewed_release(&held));
        store.commit_request_rows(&[held]).await.unwrap();
        assert!(retire(store.clone(), gone(), true).await.is_err());

        store
            .commit_request_rows(std::slice::from_ref(&stored))
            .await
            .unwrap();
        let retired = retire(store.clone(), blind(), true).await.unwrap();
        assert_eq!(retired.status, RequestStatus::Cancelled);
        assert_eq!(
            retired.retirement.as_ref().unwrap().unconfirmed_wake,
            Some(WakeDeliveryState::Prepared)
        );
        // Its session comes back: there is nothing to type, also for a
        // waker that read the row before.
        assert!(store.pending_unnotified().await.is_empty());
        assert!(store.resume_direct_wake(&sent.id).await.is_none());
        drop(store);
        let store = load(&fx.db).await;
        assert!(store.pending_unnotified().await.is_empty());
        assert_eq!(get(&store, &sent.id).await, retired);
        // A late answer is kept without reopening it.
        let _ = store
            .reply(
                &holder,
                &sent.id,
                RequestStatus::Completed,
                "late".into(),
                vec![],
            )
            .await;
        assert_eq!(get(&store, &sent.id).await.status, RequestStatus::Cancelled);
    }

    /// Once this tendd continues a left-over wake, the text may be on its
    /// way to the pane, so the operator's retirement waits again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_left_over_wake_this_daemon_continued_is_not_retired() {
        let fx = fixture();
        let holder = agent("%42", "holder", &fx.home);
        let before = load(&fx.db).await;
        let sent = before
            .create(
                agent("%1", "lead", &fx.repo),
                holder.clone(),
                NewRequest {
                    body: "look".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        before.prepare_direct_wake(&holder, &sent.id).await.unwrap();
        interrupt(
            &before,
            &get(&before, &sent.id).await,
            "binding_unavailable",
        )
        .await;
        drop(before);
        let store = load(&fx.db).await;
        let dry = |store: std::sync::Arc<CollaborationStore>| {
            let id = sent.id.clone();
            async move {
                store
                    .retire_request_by_operator(&id, "stop", "closed", &gone(), true)
                    .await
                    .map_err(|error| error.to_string())
            }
        };
        dry(store.clone()).await.unwrap();
        let row = store.resume_direct_wake(&sent.id).await.unwrap();
        assert_eq!(row.wake_delivery, Some(WakeDeliveryState::Prepared));
        let refused = dry(store.clone()).await.unwrap_err();
        assert!(refused.contains("may still be typing"), "{refused}");
        assert_eq!(get(&store, &sent.id).await, row);
    }

    /// A row stored without a scope holds what the filesystem makes of its
    /// directory now: a checkout appearing above it between preview and
    /// commit widens the hold, and the old revision is refused.
    #[tokio::test]
    async fn a_hold_widened_by_the_filesystem_needs_a_new_preview() {
        let fx = fixture();
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.repo);
        let held = store.create(lead, holder, task()).await.unwrap();
        let mut legacy = get(&store, &held.id).await;
        legacy.execute_scope = None;
        store.commit_request_rows(&[legacy]).await.unwrap();
        let registry = gone();
        let review = store.review_hold(&held.id, &registry).await.unwrap();
        assert_eq!(review.scope, std::slice::from_ref(&fx.repo));
        let workspace = std::path::Path::new(&fx.repo).parent().unwrap();
        std::fs::create_dir_all(workspace.join(".git")).unwrap();
        let widened = store.review_hold(&held.id, &registry).await.unwrap();
        assert_eq!(widened.scope, [workspace.to_string_lossy().into_owned()]);
        assert_stale(&store, &held.id, &review.revision, &registry, "widened").await;
    }

    #[tokio::test]
    async fn a_failed_commit_releases_nothing() {
        let fx = fixture();
        let store = load(&fx.db).await;
        let lead = agent("%1", "lead", &fx.repo);
        let holder = agent("%42", "holder", &fx.home);
        let held = store.create(lead, holder.clone(), task()).await.unwrap();
        store.claim_by_id(&holder, &held.id).await.unwrap();
        interrupt(&store, &held, "binding_unavailable").await;
        let registry = gone();
        let review = store.review_hold(&held.id, &registry).await.unwrap();
        let before = store.requests.read().await.clone();
        let changes = store.subscribe();
        let db = rusqlite::Connection::open(&fx.db).unwrap();
        db.execute_batch("CREATE TRIGGER reject_release BEFORE INSERT ON collaboration_requests WHEN NEW.id LIKE 'action-%' BEGIN SELECT RAISE(ABORT,'injected failure after parent write'); END;").unwrap();
        assert!(store
            .release_hold(&held.id, "r", "e", Some(&review.revision), &registry, false)
            .await
            .is_err());
        assert_eq!(*store.requests.read().await, before);
        assert!(!changes.has_changed().unwrap());
        let durable: String = db
            .query_row(
                "SELECT status FROM collaboration_requests WHERE id=?",
                [&held.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(durable, "claimed");
    }
}
