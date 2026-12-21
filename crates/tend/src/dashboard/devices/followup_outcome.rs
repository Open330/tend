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
//! one alert: a question in this dashboard's own Your turn (so every client
//! and push sees it), created under a dispatch id derived from the
//! follow-up, so a retry after a lost answer or a restart finds the same
//! item. The alert is recorded in the follow-up's durable row before it is
//! raised. Nothing is ever sent to the session again because of it.
//!
//! What a device reads is bounded: the reply's first line with paths and
//! request ids masked, only `http(s)` artifact links (the rest counted), and
//! evidence as counts by kind.
use super::followup::{Followup, FollowupState, Reason};
use crate::collaboration::{CollaborationRequest, RequestStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// How long after delivery the person is owed a reply before the alert.
pub(in crate::dashboard) const REPLY_WAIT: i64 = 24 * 3600;
/// How long after delivery a late reply is still read back.
const LATE_REPLY_KEPT: i64 = 6 * 24 * 3600;
/// Read-backs of a delivered follow-up's reply: first wait, longest wait.
pub(in crate::dashboard) const REPLY_CHECKS: (i64, i64) = (30, 15 * 60);
const MAX_ARTIFACTS: usize = 10;
const EXCERPT_CHARS: usize = 300;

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
    /// The reply's first line, bounded, paths and request ids masked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub evidence: EvidenceCounts,
    /// `http(s)` artifact links, bounded.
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
    /// Its host never confirmed it.
    Unconfirmed,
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

/// Delivered, tracked, no terminal reply yet, and still read back.
pub(in crate::dashboard) fn awaiting(followup: &Followup, now: i64) -> bool {
    followup.state == FollowupState::Delivered
        && followup.outcome.tracked
        && followup.outcome.reply.is_none()
        && !followup.outcome.host_lost
        && followup
            .delivered_at
            .is_some_and(|at| now - at < LATE_REPLY_KEPT)
}

fn overdue(followup: &Followup, now: i64) -> bool {
    awaiting(followup, now)
        && followup
            .delivered_at
            .is_some_and(|at| now - at >= REPLY_WAIT)
}

/// Record what the host's request says after delivery.
pub(in crate::dashboard) fn capture(followup: &mut Followup, request: &CollaborationRequest) {
    if !followup.outcome.tracked || followup.state != FollowupState::Delivered {
        return;
    }
    followup.outcome.request_status = Some(request.status);
    if followup.outcome.reply.is_some() || !request.status.is_terminal() {
        return;
    }
    let reply = request.reply.as_ref();
    let mut evidence = EvidenceCounts::default();
    if let Some(report) = reply.and_then(|r| r.report.as_ref()) {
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
    for artifact in reply.map(|r| r.artifacts.as_slice()).unwrap_or_default() {
        evidence.artifacts += 1;
        let artifact = artifact.trim();
        let web = (artifact.starts_with("https://") || artifact.starts_with("http://"))
            && artifact.len() <= 500
            && !artifact
                .chars()
                .any(|c| c.is_control() || c.is_whitespace());
        if web && links.len() < MAX_ARTIFACTS {
            links.push(artifact.to_owned());
        } else {
            withheld += 1;
        }
    }
    followup.outcome.reply = Some(ReplySummary {
        status: reply.map_or(request.status, |r| r.status),
        at: reply.map_or_else(
            || time::OffsetDateTime::now_utc().unix_timestamp(),
            |r| r.at.unix_timestamp(),
        ),
        excerpt: reply.and_then(|r| excerpt(&r.body)),
        evidence,
        links,
        withheld,
    });
}

/// The host answered it has no such request after delivery.
pub(in crate::dashboard) fn lost(followup: &mut Followup) {
    if followup.outcome.tracked && followup.state == FollowupState::Delivered {
        followup.outcome.host_lost = true;
    }
}

/// The reply's first non-empty line, bounded, with paths and request ids
/// masked: a device sees what the agent said, not where things live.
fn excerpt(body: &str) -> Option<String> {
    let line = body.lines().map(str::trim).find(|l| !l.is_empty())?;
    let masked: Vec<String> = line
        .split_whitespace()
        .map(|word| {
            let bare = word.trim_start_matches(['(', '[', '"', '\'', '`']);
            if bare.starts_with('/') || bare.starts_with("~/") || bare.contains(":\\") {
                "[path]".to_owned()
            } else if bare.starts_with("req_") || bare.starts_with("dispatch-") {
                "[request]".to_owned()
            } else {
                word.chars().filter(|c| !c.is_control()).collect()
            }
        })
        .collect();
    let mut out: String = masked.join(" ").chars().take(EXCERPT_CHARS).collect();
    if out.chars().count() == EXCERPT_CHARS {
        out.push('…');
    }
    Some(out)
}

/// The alert a follow-up now calls for, if it has none yet.
fn cause(before: &Followup, after: &Followup, now: i64) -> Option<(AlertCause, Option<String>)> {
    if !after.outcome.tracked || after.outcome.alert.is_some() {
        return None;
    }
    match after.state {
        FollowupState::Failed if before.state != FollowupState::Failed => match after.reason {
            // The person (or the operator) turned it off.
            Some(Reason::Revoked) | None => None,
            Some(Reason::Expired) => Some((AlertCause::Expired, None)),
            Some(reason) => Some((
                AlertCause::Failed,
                serde_json::to_value(reason)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned)),
            )),
        },
        FollowupState::Delivered => {
            if after.outcome.host_lost {
                return Some((AlertCause::HostLost, None));
            }
            if let Some(reply) = &after.outcome.reply {
                return (reply.status != RequestStatus::Completed)
                    .then(|| (AlertCause::NotCompleted, Some(status_word(reply.status))));
            }
            overdue(after, now).then_some((AlertCause::NoReply, None))
        }
        _ => None,
    }
}

/// Record the alert a change calls for (at most one per follow-up).
pub(in crate::dashboard) fn flag(before: &Followup, after: &mut Followup, now: i64) {
    if let Some((cause, what)) = cause(before, after, now) {
        after.outcome.alert = Some(OwnerAlert {
            cause,
            at: now,
            what,
            item: None,
            tries: 0,
            retry_at: 0,
        });
    }
}

/// A tracked `unknown` follow-up Tend stopped asking about: one alert.
pub(in crate::dashboard) fn flag_unconfirmed(followup: &mut Followup, now: i64) -> bool {
    if followup.outcome.tracked
        && followup.outcome.alert.is_none()
        && followup.state == FollowupState::Unknown
    {
        followup.outcome.alert = Some(OwnerAlert {
            cause: AlertCause::Unconfirmed,
            at: now,
            what: None,
            item: None,
            tries: 0,
            retry_at: 0,
        });
        return true;
    }
    false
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
    let happened = match alert.cause {
        AlertCause::Expired => "was not handed off before it expired".to_owned(),
        AlertCause::Failed => format!("failed before it reached the session ({what})"),
        AlertCause::NotCompleted => format!("was answered {what}, not completed"),
        AlertCause::NoReply => "was delivered, and the session has not replied in 24 hours".into(),
        AlertCause::HostLost => "was delivered, then its host lost the request".into(),
        AlertCause::Unconfirmed => "was never confirmed by its host".into(),
    };
    let accepted = super::followup::rfc3339(followup.created_at).unwrap_or_default();
    format!(
        "Your follow-up {id} to session {session} on {host} (accepted {accepted}) {happened}. \
         Tend did not send it again. Read it with get_followup {id}: delivery, the reply and its \
         evidence are shown separately. If you still want it done, send it again with a new \
         idempotency_key or start new work; answer here to close this.",
        id = followup.id,
        session = followup.session_id,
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
        if let Some(excerpt) = &reply.excerpt {
            view["excerpt"] = json!(excerpt);
        }
        if !reply.links.is_empty() {
            view["links"] = json!(reply.links);
        }
        if reply.withheld > 0 {
            view["withheld_artifacts"] = json!(reply.withheld);
        }
        return view;
    }
    if outcome.host_lost {
        return json!({ "state": "host_lost", "evidence": { "missing": true, "label": "missing: no reply" } });
    }
    let state = if overdue(followup, now) {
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
            "reads it back from its host; it is never sent again",
            check(followup.next_check_at.or(Some(now))),
        ),
        FollowupState::Delivered if overdue(followup, now) => (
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
            None if followup.outcome.tracked => (
                "person",
                "no reply was read back; look at the session",
                None,
            ),
            None => ("none", "delivered", None),
        },
        FollowupState::Failed if followup.reason == Some(Reason::Revoked) => {
            ("none", "turned off before it was sent", None)
        }
        FollowupState::Failed | FollowupState::Unknown => (
            "person",
            "decide whether to send it again with a new key or start new work",
            None,
        ),
    };
    json!({ "actor": actor, "action": action, "check_at": at })
}
