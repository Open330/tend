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
//! subject check's evidence for a permanent close ([`Purpose::Close`]), and
//! only while no other session holds its slot. Anything that carries a
//! person's decision, or was sent on a person's word, is never closed here.
use super::{
    sender_follow::{sender_whereabouts, SenderWhereabouts},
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
    /// Its sender is still there, was there recently, or a session took
    /// over its slot.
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

/// Whether a person decided, authorized or is being asked something on
/// `request` itself.
fn carries_decision(request: &CollaborationRequest) -> bool {
    request.human_action.is_some()
        || request.decision.is_some()
        || request.waiting_on_you.is_some()
        || request.system_ask.is_some()
        || request.user_authorized
        || request.from.console
        || request.to.console
        || request.verified_owner().is_some()
        || request
            .interruption
            .as_ref()
            .is_some_and(|info| info.decision.is_some())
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

type Children<'a> = HashMap<&'a str, Vec<&'a CollaborationRequest>>;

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

/// What the sender is judged against, read together.
struct Present<'a> {
    inputs: SubjectInputs<'a>,
    facts: Vec<crate::subject_evidence::SubjectFact>,
    participants: &'a [Participant],
    panes: &'a [PaneInfo],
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
    let parent = request
        .parent_request_id
        .as_ref()
        .and_then(|id| requests.get(id));
    if carries_decision(request)
        || parent.is_some_and(carries_decision)
        // A person answered something about it. Tend's own questions that
        // were withdrawn unanswered decided nothing.
        || below
            .iter()
            .any(|child| child.human_action.is_some() && child.reply.is_some())
    {
        return Judged::Kept(|kept| &mut kept.decision);
    }
    if is_assignment(request) {
        return Judged::Kept(|kept| &mut kept.assignment);
    }
    if below.iter().any(|child| !child.status.is_terminal()) {
        return Judged::Kept(|kept| &mut kept.open_follow_on);
    }
    // A session that stopped only recently may still be resumed.
    let recently_there = present.inputs.agents.iter().any(|agent| {
        agent.session_id == request.from.agent_session_id && now - agent.last_activity_at < quiet
    });
    if recently_there {
        return Judged::Kept(|kept| &mut kept.sender_present);
    }
    let causes = match subject_check::judge(
        &request.from,
        &request.subject_bindings,
        &present.inputs,
        &present.facts,
        now,
        Purpose::Close,
    ) {
        Verdict::Alive => return Judged::Kept(|kept| &mut kept.sender_present),
        Verdict::Unknown => return Judged::Kept(|kept| &mut kept.sender_unknown),
        Verdict::Gone { causes, .. } => causes,
    };
    // Its slot's successor would be given the reply.
    let named = request
        .sender_follow
        .as_ref()
        .is_some_and(|follow| follow.slot.is_some());
    if named && present.panes.is_empty() {
        return Judged::Kept(|kept| &mut kept.sender_unknown);
    }
    match sender_whereabouts(
        request,
        present.participants,
        present.inputs.agents,
        present.panes,
    ) {
        SenderWhereabouts::Gone => Judged::Orphan(causes),
        SenderWhereabouts::Present | SenderWhereabouts::Successor(_) => {
            Judged::Kept(|kept| &mut kept.sender_present)
        }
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
    /// `participants` and `panes` are the caller's current inventory.
    pub async fn close_orphans(
        &self,
        older_than_secs: u64,
        commit: Option<(&str, &str)>,
        registry: &crate::state::Store,
        participants: &[Participant],
        panes: &[PaneInfo],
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
            participants,
            panes,
        };
        let mut children: Children<'_> = HashMap::new();
        for request in requests.values() {
            if let Some(parent) = request.parent_request_id.as_deref() {
                children.entry(parent).or_default().push(request);
            }
        }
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
mod tests;
