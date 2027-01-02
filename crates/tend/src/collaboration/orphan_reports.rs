//! Reports nobody is waiting for any more.
//!
//! A read-only question or review whose recipient claimed it and never
//! filed a reply stays open for good: `expire` takes only unclaimed
//! requests, `retire` only interrupted ones, and `cancel` belongs to the
//! sender. When the sender's session is gone too, a reply would be read by
//! nobody and [`super::sender_follow`] would ask a person about it, one
//! item per vanished sender.
//!
//! [`CollaborationStore::close_orphans`] lets this host's operator close
//! them together, as `Cancelled` with the operator's reason and tendd's own
//! evidence in [`RequestRetirement`]. It writes no reply, so no wake and no
//! person's item follow, and a late reply is kept on the row without
//! reopening it. It previews unless given the revision a preview returned.
//!
//! Everything uncertain is kept. A sender counts as gone only by the
//! subject check's evidence for a permanent close ([`Purpose::Close`]), with
//! every agent running now accounted for, after a silence as long as the
//! request's own, and only while no other session holds its slot. Anything that carries a
//! person's decision, or was sent on a person's word, is never closed here.
use super::{
    sender_follow::{sender_whereabouts, slot_may_be_held, SenderWhereabouts},
    subject_check::{self, GoneCause, Purpose, SubjectInputs, Verdict},
    CollaborationError, CollaborationRequest, CollaborationStore, Participant, RequestKind,
    RequestRetirement, RequestStatus, WorkMode,
};
use crate::tmux::PaneInfo;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use time::OffsetDateTime;

/// `hello` capability: `collaboration_close_orphans` is served.
pub const CLOSE_ORPHANS_CAPABILITY: &str = "collaboration_close_orphans_v1";

/// The youngest silence that can be closed, whatever the caller asks for.
pub const MIN_QUIET: time::Duration = time::Duration::days(1);

/// Most requests one call closes; the preview lists exactly these.
const MAX_CLOSED: usize = 500;

/// Characters of a request's first line shown to tell reports apart.
const OPENING_CHARS: usize = 96;

/// One request that would be, or was, closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Orphan {
    pub request_id: String,
    pub kind: RequestKind,
    pub sender: String,
    pub recipient: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_activity_at: OffsetDateTime,
    /// How the sender's session is known to be gone.
    pub causes: Vec<GoneCause>,
    /// The start of its first line, to recognise it by. An agent's words.
    pub opening: String,
}

/// The quiet claimed requests that stay open, by the first rule that keeps
/// each.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    /// It carries a person's decision or was sent on a person's word.
    pub decision: usize,
    /// It is an assignment: work, a dispatch, or an external participant's.
    pub assignment: usize,
    /// Something below it is still open.
    pub open_follow_on: usize,
    /// Its sender is still there, did something recently, or one session
    /// took over its slot.
    pub sender_present: usize,
    /// Tend cannot establish whether its sender is gone.
    pub sender_unknown: usize,
}

/// A preview, or what a commit closed.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanReports {
    pub older_than_secs: u64,
    /// Oldest first.
    pub requests: Vec<Orphan>,
    /// Further requests that qualify, past the most one call closes.
    pub more: usize,
    pub kept: Kept,
    /// Pass this back to close exactly `requests`.
    pub revision: String,
    pub closed: bool,
}

enum Judged {
    Orphan(Vec<GoneCause>),
    Kept(fn(&mut Kept) -> &mut usize),
}

/// Whether a person sent or authorized `request`, or decided what becomes
/// of it.
fn on_a_persons_word(request: &CollaborationRequest) -> bool {
    request.user_authorized
        || request.from.console
        || request.verified_owner().is_some()
        || request
            .interruption
            .as_ref()
            .is_some_and(|info| info.decision.is_some())
}

/// Whether a person's word is on `request` itself, or it is for a person.
fn carries_decision(request: &CollaborationRequest) -> bool {
    on_a_persons_word(request)
        || request.human_action.is_some()
        || request.decision.is_some()
        || request.waiting_on_you.is_some()
        || request.system_ask.is_some()
        || request.to.console
}

/// Whether `request` is work somebody handed out rather than a report or a
/// question.
fn is_assignment(request: &CollaborationRequest) -> bool {
    !matches!(request.kind, RequestKind::Question | RequestKind::Review)
        || request.dispatch_id.is_some()
        || request.source_node_id.is_some()
        || request.delegation_parent.is_some()
        || request.initiator.is_some()
        || request.task_contract.is_some()
        || request.attempt.is_some()
        || request.protected_review.is_some()
        || super::involves_external(request)
}

/// Requests by what they hang below: their parent, and every request a
/// shared item of tend's covers.
type Children<'a> = HashMap<&'a str, Vec<&'a CollaborationRequest>>;

fn children(requests: &HashMap<String, CollaborationRequest>) -> Children<'_> {
    let mut children: Children<'_> = HashMap::new();
    for request in requests.values() {
        let covers = request.system_ask.iter().flat_map(|state| &state.covers);
        for above in request.parent_request_id.iter().chain(covers) {
            children.entry(above).or_default().push(request);
        }
    }
    children
}

/// Everything below `request`, tend's own items included.
fn below<'a>(
    request: &CollaborationRequest,
    children: &Children<'a>,
) -> Vec<&'a CollaborationRequest> {
    let mut seen = HashSet::from([request.id.as_str()]);
    let mut found = Vec::new();
    let mut frontier: Vec<&CollaborationRequest> = children
        .get(request.id.as_str())
        .cloned()
        .unwrap_or_default();
    while let Some(child) = frontier.pop() {
        if seen.insert(child.id.as_str()) {
            found.push(child);
            frontier.extend(children.get(child.id.as_str()).into_iter().flatten());
        }
    }
    found
}

/// Whether anything `request` was sent under carries a decision.
fn decided_above(
    request: &CollaborationRequest,
    requests: &HashMap<String, CollaborationRequest>,
) -> bool {
    let mut seen = HashSet::from([request.id.as_str()]);
    let mut above = request.parent_request_id.as_deref();
    while let Some(parent) = above
        .filter(|id| seen.insert(id))
        .and_then(|id| requests.get(id))
    {
        if carries_decision(parent) {
            return true;
        }
        above = parent.parent_request_id.as_deref();
    }
    false
}

/// A longer stretch without a single transition on the host is read as a
/// time nothing was recorded (`[activity]` off, a full disk), not as rest. A
/// weekend away stays below it.
const MAX_RECORD_GAP: time::Duration = time::Duration::days(3);

/// When each session last reported anything, for as long back as the
/// record reaches without a gap. The registry forgets a session soon after
/// its pane is gone; the activity ledger keeps it.
#[derive(Debug, Clone)]
pub struct SessionHistory {
    since: OffsetDateTime,
    last: HashMap<String, OffsetDateTime>,
}

impl SessionHistory {
    /// From the activity ledger at `path`; `None` when it
    /// cannot be read. A missing one reaches back no time at all.
    pub async fn read(path: &std::path::Path) -> Option<Self> {
        let entries = crate::activity::load(path).await.ok()?;
        Some(Self::from_entries(entries, OffsetDateTime::now_utc()))
    }

    fn from_entries(entries: Vec<crate::activity::ActivityEntry>, now: OffsetDateTime) -> Self {
        let mut last: HashMap<String, OffsetDateTime> = HashMap::new();
        let mut recorded = Vec::new();
        for entry in entries {
            if let crate::activity::ActivityEntry::StateTransition(entry) = entry {
                let at = entry.at;
                recorded.push(at);
                last.entry(entry.session_id)
                    .and_modify(|seen| *seen = (*seen).max(at))
                    .or_insert(at);
            }
        }
        recorded.sort_unstable_by(|a, b| b.cmp(a));
        let mut since = now;
        for at in recorded {
            if since - at > MAX_RECORD_GAP {
                break;
            }
            since = since.min(at);
        }
        Self { since, last }
    }
}

/// What the caller knows about this host now, beside the registry.
#[derive(Debug, Clone, Copy)]
pub struct HostView<'a> {
    pub participants: &'a [Participant],
    pub panes: &'a [PaneInfo],
    /// `None` when no activity is recorded: then no sender can be shown to
    /// have been away.
    pub history: Option<&'a SessionHistory>,
}

/// What the sender is judged against, read together.
struct Present<'a> {
    inputs: SubjectInputs<'a>,
    facts: Vec<crate::subject_evidence::SubjectFact>,
    view: HostView<'a>,
}

enum Sender {
    Gone(Vec<GoneCause>),
    Present,
    Unknown,
}

/// Whether `request`'s sender is gone, and has been silent for `quiet`.
fn judge_sender(
    request: &CollaborationRequest,
    present: &Present<'_>,
    quiet: time::Duration,
    now: OffsetDateTime,
) -> Sender {
    let sender = &request.from;
    let session = sender.agent_session_id.as_str();
    let causes = match subject_check::judge(
        sender,
        &request.subject_bindings,
        &present.inputs,
        &present.facts,
        now,
        Purpose::Close,
    ) {
        Verdict::Alive => return Sender::Present,
        Verdict::Unknown => return Sender::Unknown,
        Verdict::Gone { causes, .. } => causes,
    };
    // An end recorded earlier does not say the session was not picked up
    // again without its id (`claude --continue`): every agent running now
    // must be accounted for.
    if !subject_check::every_agent_accounted_for(&present.inputs, sender.agent_kind, now) {
        return Sender::Unknown;
    }
    // One that did something lately may only be away: its pane was closed,
    // or the host restarted and nothing is restored yet.
    let Some(history) = present
        .view
        .history
        .filter(|history| now - history.since >= quiet)
    else {
        return Sender::Unknown;
    };
    let row = present
        .inputs
        .agents
        .iter()
        .filter(|agent| agent.session_id == session)
        .map(|agent| agent.last_activity_at);
    let facts = present
        .facts
        .iter()
        .filter(|fact| fact.session_id == session)
        .map(|fact| fact.observed_at);
    if row
        .chain(facts)
        .chain(history.last.get(session).copied())
        .any(|at| now - at < quiet)
    {
        return Sender::Present;
    }
    // A session in its slot would be given the reply.
    let HostView {
        participants,
        panes,
        ..
    } = present.view;
    match sender_whereabouts(request, participants, present.inputs.agents, panes) {
        SenderWhereabouts::Present | SenderWhereabouts::Successor(_) => Sender::Present,
        SenderWhereabouts::Gone if slot_may_be_held(request, participants, panes) => {
            Sender::Unknown
        }
        SenderWhereabouts::Gone => Sender::Gone(causes),
    }
}

fn judge(
    request: &CollaborationRequest,
    requests: &HashMap<String, CollaborationRequest>,
    children: &Children<'_>,
    present: &Present<'_>,
    quiet: time::Duration,
    now: OffsetDateTime,
) -> Judged {
    let below = below(request, children);
    if carries_decision(request)
        || decided_above(request, requests)
        // A person answered something about it, or followed it up. Tend's
        // own questions that were withdrawn unanswered decided nothing.
        || below.iter().any(|child| {
            on_a_persons_word(child) || child.human_action.is_some() && child.reply.is_some()
        })
    {
        return Judged::Kept(|kept| &mut kept.decision);
    }
    if is_assignment(request) {
        return Judged::Kept(|kept| &mut kept.assignment);
    }
    if below.iter().any(|child| !child.status.is_terminal()) {
        return Judged::Kept(|kept| &mut kept.open_follow_on);
    }
    match judge_sender(request, present, quiet, now) {
        Sender::Gone(causes) => Judged::Orphan(causes),
        Sender::Present => Judged::Kept(|kept| &mut kept.sender_present),
        Sender::Unknown => Judged::Kept(|kept| &mut kept.sender_unknown),
    }
}

/// A claimed read-only request that waits on nothing but its reply, with
/// nothing on it for `quiet`. The rest is not counted: other commands end
/// it, or it is in progress.
fn quiet_claimed(
    request: &CollaborationRequest,
    quiet: time::Duration,
    now: OffsetDateTime,
) -> bool {
    request.status == RequestStatus::Claimed
        && request.work_mode == WorkMode::ReadOnly
        && request.expects_reply
        && !request.peer_interrupted()
        && request.wake_delivery.is_none()
        && now - super::request_latest_activity(request) >= quiet
}

fn orphan(request: &CollaborationRequest, causes: Vec<GoneCause>) -> Orphan {
    let line = request
        .body
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    Orphan {
        request_id: request.id.clone(),
        kind: request.kind,
        sender: request.from.label().chars().take(OPENING_CHARS).collect(),
        recipient: request.to.label().chars().take(OPENING_CHARS).collect(),
        created_at: request.created_at,
        last_activity_at: super::request_latest_activity(request),
        causes,
        opening: line.trim().chars().take(OPENING_CHARS).collect(),
    }
}

fn revision(rows: &[&CollaborationRequest]) -> String {
    use std::fmt::Write as _;
    let mut hash = Sha256::new();
    for row in rows {
        let bytes = serde_json::to_vec(row).unwrap_or_default();
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(&bytes);
    }
    hash.finalize()[..12]
        .iter()
        .fold(String::from("orphans_"), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn evidence(orphan: &Orphan, session: &str) -> String {
    let causes = orphan
        .causes
        .iter()
        .map(|cause| cause.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "tend: sender session {session} is gone ({causes}); claimed by {} and quiet since {}; closed without a reply",
        orphan.recipient,
        orphan
            .last_activity_at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    )
}

impl CollaborationStore {
    /// Preview (`commit` is `None`) or close the claimed read-only requests
    /// with no activity for `older_than_secs` whose sender is gone.
    /// `commit` is the operator's reason and the revision a preview
    /// returned; a set that changed since is refused and nothing closes.
    pub async fn close_orphans(
        &self,
        older_than_secs: u64,
        commit: Option<(&str, &str)>,
        registry: &crate::state::Store,
        view: HostView<'_>,
    ) -> Result<OrphanReports, CollaborationError> {
        self.ensure_enabled()?;
        let quiet = time::Duration::seconds(i64::try_from(older_than_secs).unwrap_or(i64::MAX));
        if quiet < MIN_QUIET {
            return Err(CollaborationError::InvalidRetirement(
                "only requests quiet for at least 24h are closed here".into(),
            ));
        }
        if commit.is_some_and(|(reason, _)| reason.trim().is_empty() || reason.len() > 1024) {
            return Err(CollaborationError::InvalidRetirement(
                "a nonempty reason (max 1024 bytes) is required".into(),
            ));
        }
        let _transaction = self.transaction_lock.lock().await;
        let requests = self.requests.read().await;
        // Lock order as in Close all and `release_hold`: the mailbox's,
        // then the registry's, held still through the commit, so a sender
        // that comes back lands before this judgement or after the commit.
        let hold = registry.hold().await;
        let now = OffsetDateTime::now_utc();
        let agents = hold.agents();
        let observations = hold.observations();
        let scan = observations.scan();
        let bindings = observations.bindings();
        let mut facts = self.subject.facts();
        facts.extend(observations.peek_facts());
        let present = Present {
            inputs: SubjectInputs {
                agents: &agents,
                scan: scan.as_deref(),
                bindings: &bindings,
            },
            facts,
            view,
        };
        let children = children(&requests);
        let mut kept = Kept::default();
        let mut found: Vec<(&CollaborationRequest, Vec<GoneCause>)> = Vec::new();
        for request in requests
            .values()
            .filter(|request| quiet_claimed(request, quiet, now))
        {
            match judge(request, &requests, &children, &present, quiet, now) {
                Judged::Orphan(causes) => found.push((request, causes)),
                Judged::Kept(count) => *count(&mut kept) += 1,
            }
        }
        found.sort_by(|(a, _), (b, _)| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        let more = found.len().saturating_sub(MAX_CLOSED);
        found.truncate(MAX_CLOSED);
        let rows: Vec<&CollaborationRequest> = found.iter().map(|(row, _)| *row).collect();
        let mut result = OrphanReports {
            older_than_secs,
            revision: revision(&rows),
            requests: found
                .iter()
                .map(|(row, causes)| orphan(row, causes.clone()))
                .collect(),
            more,
            kept,
            closed: false,
        };
        let Some((reason, expected)) = commit else {
            return Ok(result);
        };
        if expected != result.revision {
            return Err(CollaborationError::InvalidRetirement(format!(
                "the requests changed since the preview ({} now); preview them again",
                result.requests.len()
            )));
        }
        let closed: Vec<CollaborationRequest> = rows
            .iter()
            .zip(&result.requests)
            .map(|(row, orphan)| {
                let mut closed = (*row).clone();
                closed.status = RequestStatus::Cancelled;
                closed.retirement = Some(RequestRetirement {
                    reason: reason.into(),
                    evidence: evidence(orphan, &row.from.agent_session_id),
                    at: now,
                    unconfirmed_wake: None,
                });
                closed
            })
            .collect();
        drop(requests);
        if !closed.is_empty() {
            self.commit_request_rows(&closed).await?;
            self.publish_change();
        }
        drop(hold);
        result.closed = true;
        Ok(result)
    }
}

#[cfg(test)]
impl CollaborationStore {
    /// Backdate a claimed request, for tests that go through the socket.
    pub(crate) async fn age_for_test(&self, id: &str, by: time::Duration) {
        let mut row = self.requests.read().await[id].clone();
        row.created_at -= by;
        row.claimed_at = Some(row.created_at);
        row.notified_at = None;
        self.commit_request_rows(&[row]).await.unwrap();
    }
}

#[cfg(test)]
#[path = "orphan_reports_tests.rs"]
pub(crate) mod tests;
