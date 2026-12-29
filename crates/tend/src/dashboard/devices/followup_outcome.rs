//! What came of a follow-up after it reached its session.
//!
//! Delivery (a wake reached the session, or it took the request) is not the
//! outcome the person asked for. A follow-up accepted by this version is
//! tracked past delivery: Tend keeps reading its mailbox request back on
//! its host until the session replies (the reply's status is the agent's own
//! word, `reported_status`), and records what evidence the reply names. A
//! device reads delivery, the linked reply, who acts next and when Tend
//! looks again as separate fields ([`describe`]); a reply that names no
//! evidence says so.
//!
//! Repeats are told apart from new work: a retry with the same idempotency
//! key is the same follow-up (`same_key_resends`); the same text to the same
//! session under a new key is a new follow-up that names the earlier one
//! (`same_text_as`).
//!
//! When a tracked follow-up expires, fails after it was accepted, gets a
//! reply other than completed, is lost by its host, gets no reply within
//! [`REPLY_WAIT`], or is never confirmed by its host, the person gets exactly
//! one alert: a question in this dashboard's own Your turn (naming the
//! follow-up and its host, never the caller-given session id) (so every client
//! and push sees it), created under a dispatch id derived from the
//! follow-up, so a retry after a lost answer or a restart finds the same
//! item. The alert is recorded in the follow-up's durable row before it is
//! raised. Nothing is ever sent to the session again because of it.
//!
//! What a device reads is bounded: never the reply's text (it may name
//! paths and other agents' requests; the session shows it), only links to
//! known code hosts (the rest counted), and evidence as counts by kind.
use super::followup::{Followup, FollowupState, Reason};
use crate::collaboration::{CollaborationRequest, RequestStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// How long after delivery the person is owed a reply before the alert.
pub(in crate::dashboard) const REPLY_WAIT: i64 = 24 * 3600;
/// How long after delivery a late reply is still read back.
pub(in crate::dashboard) const LATE_REPLY_KEPT: i64 = 6 * 24 * 3600;
/// After this long a follow-up is read back until its host answers once, or
/// has not answered for a day (a host gone for good stops being asked; its
/// alert says so).
pub(in crate::dashboard) const MAX_TRACKED: i64 = 30 * 24 * 3600;
/// Read-backs of a delivered follow-up's reply: first wait, longest wait.
pub(in crate::dashboard) const REPLY_CHECKS: (i64, i64) = (30, 15 * 60);
const MAX_ARTIFACTS: usize = 10;

/// The outcome side of a follow-up, stored with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::dashboard) struct Outcome {
    /// Accepted by a tendd that tracks outcomes. Rows stored before are
    /// never tracked or alerted on, so an upgrade raises nothing old.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tracked: bool,
    /// The host request's status as last read after delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_status: Option<RequestStatus>,
    /// The session's terminal reply, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<ReplySummary>,
    /// The host closed the request without a reply from the agent (or the
    /// operator retired it): its status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<RequestStatus>,
    /// The host answered a read-back made after the read-back window
    /// (a delivered one's reply window, or six days for an `unknown` one):
    /// the last one owed, for what came while tendd was stopped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub final_read: bool,
    /// Past [`MAX_TRACKED`], when its host first failed to answer a
    /// read-back: a day of that (not one outage) ends the asking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_since: Option<i64>,
    /// The host answered, after delivery, that it has no such request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_lost: bool,
    /// The one alert to the person, recorded before it is raised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<OwnerAlert>,
    /// Sends repeated with this follow-up's own idempotency key.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub resends: u32,
    /// Earlier follow-ups from this device with the same text to the same
    /// session under other keys, when it was accepted; the earliest named.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub repeats: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_of: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A reply as a device may read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::dashboard) struct ReplySummary {
    /// The reply's status as the agent reported it.
    pub status: RequestStatus,
    pub at: i64,
    #[serde(default)]
    pub evidence: EvidenceCounts,
    /// GitHub pull request, commit and issue links ([`web_link`]), bounded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Artifacts not shown (local paths and other locators).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub withheld: u32,
}

/// What a reply names as evidence, by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::dashboard) struct EvidenceCounts {
    pub commits: u32,
    pub test_runs: u32,
    pub artifacts: u32,
    pub agent_events: u32,
}

impl EvidenceCounts {
    fn total(self) -> u32 {
        self.commits + self.test_runs + self.artifacts + self.agent_events
    }
}

/// Why the person was alerted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum AlertCause {
    /// Not handed off before it expired.
    Expired,
    /// Failed after it was accepted (`reason`).
    Failed,
    /// Answered with something other than completed.
    NotCompleted,
    /// Delivered, and no reply within [`REPLY_WAIT`].
    NoReply,
    /// Delivered, then its host lost the request.
    HostLost,
    /// Its host never confirmed it, or (with a reason) holds it for a
    /// session that is gone and may still deliver it.
    Unconfirmed,
    /// Its host closed the request without a reply from the agent.
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::dashboard) struct OwnerAlert {
    pub cause: AlertCause,
    pub at: i64,
    /// The failure reason or reply status the alert names, fixed when it
    /// was recorded so a retried raise sends the same words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    /// The Your turn item, once raised.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// When the item was created (retention runs from here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_at: Option<i64>,
    /// Failed raises so far, and when the next is tried.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tries: u32,
    #[serde(default)]
    pub retry_at: i64,
}

fn status_word(status: RequestStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Delivered and tracked, and neither replied to, closed nor lost.
fn unanswered(followup: &Followup) -> bool {
    followup.state == FollowupState::Delivered
        && followup.outcome.tracked
        && followup.outcome.reply.is_none()
        && followup.outcome.closed.is_none()
        && !followup.outcome.host_lost
}

/// Unanswered and still read back.
pub(in crate::dashboard) fn awaiting(followup: &Followup, now: i64) -> bool {
    unanswered(followup)
        && followup
            .delivered_at
            .is_some_and(|at| now - at < LATE_REPLY_KEPT)
}

/// Unanswered past [`REPLY_WAIT`], however long tendd was stopped.
fn overdue(followup: &Followup, now: i64) -> bool {
    unanswered(followup)
        && followup
            .delivered_at
            .is_some_and(|at| now - at >= REPLY_WAIT)
}

/// Its reply is read back: while awaited, and once more, answered, after
/// the read-back window (after a long stop), alert or not; past
/// [`MAX_TRACKED`] once more, answered or not.
pub(in crate::dashboard) fn reading(followup: &Followup, now: i64) -> bool {
    awaiting(followup, now) || (unanswered(followup) && !followup.outcome.final_read)
}

/// How long a tracked follow-up still read back has waited: since its
/// delivery, or since it became unknown.
fn tracked_age(followup: &Followup, now: i64) -> Option<i64> {
    if !followup.outcome.tracked {
        return None;
    }
    match followup.state {
        FollowupState::Delivered => followup.delivered_at.map(|at| now - at),
        FollowupState::Unknown => Some(now - followup.updated_at),
        _ => None,
    }
}

/// A read-back was tried (`answered`: the host said something): past
/// [`MAX_TRACKED`] an answered one, or a day without answers, is the last.
pub(in crate::dashboard) fn looked(followup: &mut Followup, now: i64, answered: bool) {
    if tracked_age(followup, now).is_none_or(|age| age < MAX_TRACKED) {
        return;
    }
    let since = *followup.outcome.silent_since.get_or_insert(now);
    if answered || now - since >= super::followup::UNKNOWN_KEPT_ASKING {
        followup.outcome.final_read = true;
    }
}

/// The host answered a read-back of a delivered follow-up.
pub(in crate::dashboard) fn answered(followup: &mut Followup, now: i64) {
    if followup
        .delivered_at
        .is_some_and(|at| now - at >= LATE_REPLY_KEPT)
    {
        followup.outcome.final_read = true;
    }
}

/// Record what the host's request says after delivery. Only a reply the
/// agent wrote counts as its reply; a request closed without one (or
/// retired by the operator) is recorded as closed.
pub(in crate::dashboard) fn capture(followup: &mut Followup, request: &CollaborationRequest) {
    if !followup.outcome.tracked || followup.state != FollowupState::Delivered {
        return;
    }
    followup.outcome.request_status = Some(request.status);
    if followup.outcome.reply.is_some()
        || followup.outcome.closed.is_some()
        || !request.status.is_terminal()
    {
        return;
    }
    let Some(reply) = request
        .reply
        .as_ref()
        .filter(|reply| from_agent(request, reply))
    else {
        followup.outcome.closed = Some(request.status);
        return;
    };
    let mut evidence = EvidenceCounts::default();
    if let Some(report) = &reply.report {
        for item in report
            .evidence
            .iter()
            .chain(report.criteria.iter().flat_map(|c| c.evidence.iter()))
        {
            use crate::collaboration::EvidenceKind;
            match item.kind {
                EvidenceKind::Commit => evidence.commits += 1,
                EvidenceKind::TestRun => evidence.test_runs += 1,
                EvidenceKind::Artifact => evidence.artifacts += 1,
                EvidenceKind::AgentEvent => evidence.agent_events += 1,
            }
        }
    }
    let mut links = Vec::new();
    let mut withheld = 0u32;
    for artifact in reply.artifacts.iter().filter(|a| !a.trim().is_empty()) {
        evidence.artifacts += 1;
        match web_link(artifact) {
            Some(link) if links.len() < MAX_ARTIFACTS => links.push(link),
            _ => withheld += 1,
        }
    }
    followup.outcome.reply = Some(ReplySummary {
        status: reply.status,
        at: reply.at.unix_timestamp(),
        evidence,
        links,
        withheld,
    });
}

/// Whether a terminal reply is the agent's own: not an operator
/// retirement, and a status only the recipient's reply gives (the mailbox
/// itself closes a request cancelled or expired).
pub(in crate::dashboard) fn from_agent(
    request: &CollaborationRequest,
    reply: &crate::collaboration::CollaborationReply,
) -> bool {
    request.retirement.is_none()
        && matches!(
            reply.status,
            RequestStatus::Completed
                | RequestStatus::Blocked
                | RequestStatus::Declined
                | RequestStatus::Failed
        )
}

/// An artifact a device may follow: a GitHub pull request, commit or
/// issue, exactly `https://github.com/{owner}/{repo}/{pull|commit|issues}/{id}`
/// (query and fragment dropped). Every other locator is counted, not shown:
/// a longer path may name files.
fn web_link(artifact: &str) -> Option<String> {
    let rest = artifact.trim().strip_prefix("https://github.com/")?;
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    let name = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && !part.starts_with('.')
            && !names_request(part)
    };
    match parts.as_slice() {
        [owner, repo, kind, id]
            if name(owner)
                && name(repo)
                && matches!(*kind, "pull" | "commit" | "issues")
                && !id.is_empty()
                && id.len() <= 40
                && id.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            Some(format!("https://github.com/{owner}/{repo}/{kind}/{id}"))
        }
        _ => None,
    }
}

/// Whether text names a mailbox request (another agent's work).
fn names_request(text: &str) -> bool {
    // ASCII case ignored, as the mailbox's own external-id check does.
    let text = text.to_ascii_lowercase();
    text.contains("req_") || text.contains("dispatch-")
}

/// The host answered it has no such request after delivery.
pub(in crate::dashboard) fn lost(followup: &mut Followup) {
    if followup.outcome.tracked && followup.state == FollowupState::Delivered {
        followup.outcome.host_lost = true;
    }
}

/// How long a session is gone before a request its host still holds for it
/// is reported, in seconds.
const GONE_FOR: i64 = 10 * 60;

/// The alert a tracked follow-up calls for now, read from its state alone
/// (so a row whose change was stored before its alert, by a tendd that then
/// stopped, still gets it). `read`: this pass just looked it up on its host
/// (`Some`) and whether the host answered. A no-reply alert needs an
/// answer; an unconfirmed one a lookup, answered or (after a second day)
/// not, so a restart always looks before it judges.
fn cause(
    followup: &Followup,
    now: i64,
    read: Option<bool>,
) -> Option<(AlertCause, Option<String>)> {
    if !followup.outcome.tracked || followup.outcome.alert.is_some() {
        return None;
    }
    let outcome = &followup.outcome;
    match followup.state {
        FollowupState::Failed => match followup.reason {
            None => None,
            Some(Reason::Expired) => Some((AlertCause::Expired, None)),
            Some(reason) => Some((
                AlertCause::Failed,
                serde_json::to_value(reason)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned)),
            )),
        },
        FollowupState::Delivered if outcome.host_lost => Some((AlertCause::HostLost, None)),
        FollowupState::Delivered => {
            if let Some(reply) = &outcome.reply {
                return (reply.status != RequestStatus::Completed)
                    .then(|| (AlertCause::NotCompleted, Some(status_word(reply.status))));
            }
            if let Some(status) = outcome.closed {
                return Some((AlertCause::Closed, Some(status_word(status))));
            }
            // After the last read-back, a host that did not answer gets it
            // too: it is not asked again.
            let judged = match read {
                Some(answered) => answered || followup.outcome.final_read,
                None => false,
            };
            (judged && overdue(followup, now)).then_some((AlertCause::NoReply, None))
        }
        FollowupState::Unknown => {
            use super::followup::UNKNOWN_KEPT_ASKING as DAY;
            let age = now - followup.updated_at;
            // The host has it and its session is gone: said after a while,
            // so one look between two sessions raises nothing.
            if let Some(reason) = followup.reason {
                return (read == Some(true) && age >= GONE_FOR).then(|| {
                    let what = serde_json::to_value(reason).ok();
                    let what = what.and_then(|v| v.as_str().map(str::to_owned));
                    (AlertCause::Unconfirmed, what)
                });
            }
            let judged = match read {
                Some(answered) => age >= DAY && (answered || age >= 2 * DAY),
                None => false,
            };
            judged.then_some((AlertCause::Unconfirmed, None))
        }
        FollowupState::Accepted => None,
    }
}

/// Record the alert a follow-up calls for (at most one, ever). `true` when
/// it recorded one.
pub(in crate::dashboard) fn flag(followup: &mut Followup, now: i64, read: Option<bool>) -> bool {
    let Some((cause, what)) = cause(followup, now, read) else {
        return false;
    };
    followup.outcome.alert = Some(OwnerAlert {
        cause,
        at: now,
        what,
        item: None,
        raised_at: None,
        tries: 0,
        retry_at: 0,
    });
    true
}

/// Keep an alert already recorded (alerts are written once): a copy taken
/// before it was recorded or raised never erases it or its item.
pub(in crate::dashboard) fn keep_alert(stored: &Outcome, incoming: &mut Outcome) {
    let Some(kept) = &stored.alert else {
        return;
    };
    match &mut incoming.alert {
        Some(alert) if alert.cause == kept.cause && alert.at == kept.at => {
            if alert.item.is_none() {
                alert.item.clone_from(&kept.item);
                alert.raised_at = kept.raised_at;
            }
        }
        other => *other = Some(kept.clone()),
    }
}

/// Whether a follow-up has an alert to record or raise.
pub(in crate::dashboard) fn owes_alert(followup: &Followup, now: i64) -> bool {
    match &followup.outcome.alert {
        Some(alert) => alert.item.is_none(),
        None => cause(followup, now, None).is_some(),
    }
}

/// The Your turn item's dispatch id: one per follow-up, so every raise of
/// its alert is the same item.
pub(in crate::dashboard) fn alert_dispatch_id(followup_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("tend-followup-alert\0{followup_id}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// The alert's words: what happened, that nothing was sent again, and what
/// the person can do. Built only from what does not change once alerted.
pub(in crate::dashboard) fn alert_body(followup: &Followup, alert: &OwnerAlert) -> String {
    let what = alert.what.as_deref().unwrap_or("");
    // Refused for scope: the device that sent it may no longer read it
    // back, so the words say why instead of pointing at get_followup.
    let refused = alert.cause == AlertCause::Failed && what == "revoked";
    // Other work on that host held its files at the last try: the person can
    // look at what does, and end it, there.
    let held = alert.cause == AlertCause::Expired && followup.conflict.is_some();
    let happened = match alert.cause {
        _ if refused => "was refused: follow-ups off or device not operate".to_owned(),
        AlertCause::Expired if held => "expired unsent: files held".to_owned(),
        AlertCause::Expired => "expired unsent".to_owned(),
        AlertCause::Failed => format!("failed ({what})"),
        AlertCause::NotCompleted => format!("was answered {what}"),
        AlertCause::NoReply => "got no reply in 24h".into(),
        AlertCause::HostLost => "was lost by its host".into(),
        AlertCause::Unconfirmed => "was never confirmed".into(),
        AlertCause::Closed => format!("closed unanswered ({what})"),
    };
    let sent = time::OffsetDateTime::from_unix_timestamp(followup.created_at)
        .ok()
        .and_then(|at| {
            at.format(time::macros::format_description!(
                "[year]-[month]-[day] [hour]:[minute]Z"
            ))
            .ok()
        })
        .unwrap_or_default();
    // Not a failure: a second copy could run beside this one.
    if alert.cause == AlertCause::Unconfirmed && alert.what.is_some() {
        return format!(
            "Follow-up {id} on {host} (sent {sent}) waits for its session ({what}); \
             close it there before resending, or both may run. Answer to close.",
            id = followup.id,
            host = followup.host,
        );
    }
    let details = match alert.cause {
        _ if refused => "",
        _ if held => "See tend msg hold there; ",
        _ => "See get_followup; ",
    };
    // Kept under 256 bytes: it has to fit a mailbox's message limit
    // (16 KiB by default; one below 256 bytes is not supported, and the
    // alert then stays recorded on the follow-up, unraised).
    format!(
        "Follow-up {id} on {host} (sent {sent}) {happened}; not resent. {details}\
         to redo it, resend with a new key. Answer to close.",
        id = followup.id,
        host = followup.host,
    )
}

/// Delivery, the linked reply, who acts next, when Tend looks again,
/// repeats and the alert, as a device reads them.
pub(in crate::dashboard) fn describe(followup: &Followup, now: i64, out: &mut Value) {
    let delivery = match followup.state {
        FollowupState::Accepted => "pending",
        FollowupState::Delivered => "delivered",
        FollowupState::Failed => "failed",
        FollowupState::Unknown => "unconfirmed",
    };
    out["delivery"] = json!({
        "state": delivery,
        "delivered_at": followup.delivered_at.and_then(super::followup::rfc3339),
    });
    out["reply"] = reply_view(followup, now);
    out["next"] = next_view(followup, now);
    out["repeats"] = json!({
        "same_key_resends": followup.outcome.resends,
        "earlier_same_text": followup.outcome.repeats,
        "same_text_as": followup.outcome.repeat_of,
        "handoff_refusals": followup.conflict.map_or(0, |c| c.attempts),
    });
    if let Some(alert) = &followup.outcome.alert {
        out["alert"] = json!({
            "cause": alert.cause,
            "at": super::followup::rfc3339(alert.at),
            "raised": alert.item.is_some(),
            "item_id": alert.item,
        });
    }
}

fn reply_view(followup: &Followup, now: i64) -> Value {
    let outcome = &followup.outcome;
    if followup.state != FollowupState::Delivered {
        return json!({ "state": "not_delivered" });
    }
    if !outcome.tracked {
        return json!({ "state": "not_tracked" });
    }
    if let Some(reply) = &outcome.reply {
        let missing = reply.evidence.total() == 0;
        let mut view = json!({
            "state": "replied",
            "reported_status": reply.status,
            "reported_by": "the agent (its own word, not checked by Tend)",
            "replied_at": super::followup::rfc3339(reply.at),
            "evidence": {
                "count": reply.evidence.total(),
                "commits": reply.evidence.commits,
                "test_runs": reply.evidence.test_runs,
                "artifacts": reply.evidence.artifacts,
                "agent_events": reply.evidence.agent_events,
                "missing": missing,
            },
        });
        if missing {
            view["evidence"]["label"] =
                json!("missing: the reply names no commit, test run, artifact or link");
        }
        if !reply.links.is_empty() {
            view["links"] = json!(reply.links);
        }
        if reply.withheld > 0 {
            view["withheld_artifacts"] = json!(reply.withheld);
        }
        return view;
    }
    if let Some(status) = outcome.closed {
        return json!({
            "state": "closed_without_reply",
            "request_status": status,
            "evidence": { "missing": true, "label": "missing: the session never replied" },
        });
    }
    if outcome.host_lost {
        return json!({ "state": "host_lost", "evidence": { "missing": true, "label": "missing: no reply" } });
    }
    let state = if overdue(followup, now) && reading(followup, now) {
        "overdue"
    } else if awaiting(followup, now) {
        "awaiting"
    } else {
        "no_reply"
    };
    json!({
        "state": state,
        "request_status": outcome.request_status,
        "reply_due_at": followup.delivered_at.and_then(|at| super::followup::rfc3339(at + REPLY_WAIT)),
        "evidence": { "missing": true, "label": "missing: no reply yet" },
    })
}

fn next_view(followup: &Followup, now: i64) -> Value {
    let check = |at: Option<i64>| at.map(|at| at.max(now)).and_then(super::followup::rfc3339);
    let (actor, action, at) = match followup.state {
        FollowupState::Accepted if followup.phase == Some(super::followup::Phase::HandedOff) => (
            "host",
            "delivers it at the session's next idle turn",
            check(followup.next_check_at.or(Some(now))),
        ),
        FollowupState::Accepted => (
            "tend",
            "hands it off when the session is idle and nothing holds its files",
            check(Some(
                followup
                    .conflict
                    .map_or(now, |c| c.retry_at)
                    .max(followup.next_check_at.unwrap_or(now)),
            )),
        ),
        FollowupState::Unknown if followup.open(now) => (
            "tend",
            "reads it back from its host; offers it again only if the host never got it",
            check(followup.next_check_at.or(Some(now))),
        ),
        FollowupState::Delivered if overdue(followup, now) && reading(followup, now) => (
            "person",
            "no reply yet: look at the session, or send it again with a new key",
            check(followup.next_check_at.or(Some(now))),
        ),
        FollowupState::Delivered if awaiting(followup, now) => (
            "agent",
            "works on it and replies; Tend reads the reply back",
            check(followup.next_check_at.or(Some(now))),
        ),
        FollowupState::Delivered => match &followup.outcome.reply {
            Some(reply) if reply.status == RequestStatus::Completed => {
                if reply.evidence.total() == 0 {
                    ("person", "review the reply; it names no evidence", None)
                } else {
                    ("person", "review the reply and its evidence", None)
                }
            }
            Some(_) => (
                "person",
                "the session did not complete it; decide what next",
                None,
            ),
            None if followup.outcome.closed.is_some() => (
                "person",
                "its host closed it without a reply; decide what next",
                None,
            ),
            None if followup.outcome.tracked => (
                "person",
                "no reply was read back; look at the session",
                None,
            ),
            None => ("none", "delivered", None),
        },
        FollowupState::Failed | FollowupState::Unknown => (
            "person",
            "decide whether to send it again with a new key or start new work",
            None,
        ),
    };
    json!({ "actor": actor, "action": action, "check_at": at })
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn only_public_https_links_without_private_paths_reach_a_device() {
        let shown = |a: &str| web_link(a);
        assert_eq!(
            shown("https://github.com/o/r/pull/9?x=/Users/j#f").as_deref(),
            Some("https://github.com/o/r/pull/9")
        );
        for hidden in [
            "http://github.com/o/r",
            "https://localhost.localdomain/reports/result",
            "https://github.com/org/repo/blob/main/Users/june/private/report.txt",
            "https://gitlab.com/o/r/-/merge_requests/1",
            "https://github.com/o/r/pull/9/files",
            "https://github.com/org/req_18e7f3fc81ee47e8_36/pull/9",
            "https://github.com/org/XREQ_18e7f3fc81ee47e8_36_x/pull/9",
            "https://github.com/Dispatch-1/repo/pull/9",
            "https://build.corp.internal/logs/result",
            "https://files.example.org/mnt/private-project/results.log",
            "https://localhost:8000/r.html",
            "https://127.0.0.1/r",
            "https://mac.local/r",
            "https://[::1]/r",
            "https://user@github.com/r",
            "https://files.example.org/Users/june/r.html",
            "https://files.example.org/home/june/r",
            "https://example.org/log/req_1_2",
            "https://example.org/a%2Fb",
            "file:///Users/june/r",
            "/Users/june/r",
        ] {
            assert_eq!(shown(hidden), None, "{hidden}");
        }
    }

    #[test]
    fn a_recorded_alert_is_never_erased_by_an_older_copy() {
        let alert = OwnerAlert {
            cause: AlertCause::Failed,
            at: 10,
            what: Some("session_ended".into()),
            item: Some("dispatch-x".into()),
            raised_at: None,
            tries: 0,
            retry_at: 0,
        };
        let stored = Outcome {
            alert: Some(alert.clone()),
            ..Outcome::default()
        };
        let mut older = Outcome::default();
        keep_alert(&stored, &mut older);
        assert_eq!(older.alert, Some(alert.clone()));
        let mut unraised = Outcome {
            alert: Some(OwnerAlert {
                item: None,
                ..alert.clone()
            }),
            ..Outcome::default()
        };
        keep_alert(&stored, &mut unraised);
        assert_eq!(unraised.alert, Some(alert.clone()));
        let mut other = Outcome {
            alert: Some(OwnerAlert {
                what: Some("audit_unavailable".into()),
                at: 11,
                item: None,
                ..alert.clone()
            }),
            ..Outcome::default()
        };
        keep_alert(&stored, &mut other);
        assert_eq!(other.alert, Some(alert), "the first words stand");
    }
}

#[cfg(test)]
mod body {
    #[test]
    fn every_alert_fits_a_256_byte_limit_with_the_longest_host_alias() {
        let mut followup: super::Followup = serde_json::from_value(serde_json::json!({
            "id": "0b7c2a51-2f0e-4c49-9a0e-5f3c1d2e4b6a", "device": "d", "key": "k",
            "fingerprint": "f", "host": "h".repeat(63), "session_id": "s",
            "state": "failed", "text_bytes": 1, "created_at": 0, "updated_at": 0,
            "expires_at": 0
        }))
        .unwrap();
        followup.outcome.tracked = true;
        for (cause, what) in [
            (super::AlertCause::Expired, None),
            (super::AlertCause::NoReply, None),
            (super::AlertCause::HostLost, None),
            (super::AlertCause::Unconfirmed, None),
            (super::AlertCause::Failed, Some("audit_unavailable")),
            (super::AlertCause::Failed, Some("session_replaced")),
            (super::AlertCause::Failed, Some("revoked")),
            (super::AlertCause::NotCompleted, Some("declined")),
            (super::AlertCause::Closed, Some("cancelled")),
        ] {
            let alert = super::OwnerAlert {
                cause,
                at: 0,
                what: what.map(str::to_owned),
                item: None,
                raised_at: None,
                tries: 0,
                retry_at: 0,
            };
            let body = super::alert_body(&followup, &alert);
            assert!(body.len() <= 256, "{} bytes: {body}", body.len());
            assert!(body.contains(&followup.id) && body.contains("(sent 1970-01-01 00:00Z)"));
            // A refused one cannot be read back by its device: no pointer.
            assert_eq!(
                body.contains("get_followup"),
                what != Some("revoked"),
                "{body}"
            );
        }
        // Its host may still deliver it: never told to just send it again.
        for what in ["session_ended", "session_replaced"] {
            let waiting = super::OwnerAlert {
                cause: super::AlertCause::Unconfirmed,
                at: 0,
                what: Some(what.to_owned()),
                item: None,
                raised_at: None,
                tries: 0,
                retry_at: 0,
            };
            let body = super::alert_body(&followup, &waiting);
            assert!(body.len() <= 256, "{} bytes: {body}", body.len());
            assert!(body.contains("close it there before resending"), "{body}");
            assert!(!body.contains("failed"), "{body}");
        }
        // Held files: named, with the command that shows what holds them.
        followup.conflict = serde_json::from_value(serde_json::json!({
            "since": 0, "attempts": 54, "retry_at": 0
        }))
        .unwrap();
        let expired = super::OwnerAlert {
            cause: super::AlertCause::Expired,
            at: 0,
            what: None,
            item: None,
            raised_at: None,
            tries: 0,
            retry_at: 0,
        };
        let body = super::alert_body(&followup, &expired);
        assert!(body.len() <= 256, "{} bytes: {body}", body.len());
        assert!(
            body.contains("files held") && body.contains("tend msg hold there"),
            "{body}"
        );
    }
}
