//! `decision_submission_v1`: a decision is never lost on a bad connection.
//!
//! An answer (`POST /api/decisions/requests/{id}`) or a review decision
//! (`POST /api/decisions/reviews/{id}`) may carry two optional fields:
//!
//! - `submission`: a UUID the client makes for this decision and sends
//!   again, unchanged, with every retry of it. A new decision (or the same
//!   one with any field changed, an edited answer included) gets a new key.
//! - `generation`: the item's `generation` as the client read it. A
//!   question's grows when its asker adds to it (the queue lists the
//!   additions); an answer to an older one is refused (409, nothing
//!   recorded) so the person reads them first. A review item's never
//!   changes; a mismatch is refused the same way.
//!
//! The key is recorded **with the decision itself** (the question's reply,
//! the review item's disposition), with the authenticated sender, in the
//! same store transaction that checks the generation, on the host that
//! holds the item (over Fleet, `fleet_decision_submission_v1`). A retry is
//! therefore proven by the record: the same key, sender and content is a
//! replay; anything else already recorded is someone's earlier decision.
//! Nothing is kept beside the stores, so a cut-off request, a restart or a
//! dropped handler leaves nothing to reconcile: the next try reads the
//! record. The store write runs in its own task, so a client that goes away
//! mid-write never cancels it half-way.
//!
//! Every keyed answer carries a `receipt` whose `state` is what the client
//! shows:
//!
//! - `recorded`: this decision is recorded under this key (now, or by an
//!   earlier try whose answer was lost).
//! - `recorded_earlier` (409): the same sender's earlier decision, under
//!   another key, is what is recorded (an edited retry after a lost
//!   answer); `outcome`/`answer`/`note` say what it was.
//! - `answered_elsewhere` (409): someone else decided first: `outcome`,
//!   `by`, `at`, the recorded `answer` or `note`, or the host's words in
//!   `detail`. Nothing of this submission was recorded.
//! - `changed` (409): the item changed since it was read (`generation` is
//!   the current one). Nothing was recorded.
//!
//! Without a receipt (no answer, a 5xx) the outcome is unknown: the client
//! keeps the draft and the key and sends it again. The same key and sender
//! with another decision is a 422. A keyed decision for a Fleet host too
//! old to check it is refused (409, nothing sent): decide it there, or
//! upgrade it. An unkeyed one is decided as before.
use axum::{
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};
use std::future::Future;

use crate::decision::Submission;

/// The authenticated sender, for keys: a device by id, a signed-in
/// operator by issuer and subject, else the token. `account` is the audit
/// identity [`super::decisions::operator_identity`] returns.
pub(super) fn actor(
    device: Option<&super::devices::DeviceAuth>,
    by: &str,
    account: &Value,
) -> String {
    if let Some(device) = device {
        return format!("device:{}", device.id);
    }
    match (
        account.get("issuer").and_then(Value::as_str),
        account.get("subject").and_then(Value::as_str),
    ) {
        (Some(issuer), Some(subject)) => format!("oidc:{issuer}#{subject}"),
        _ => by.to_owned(),
    }
}

/// The submission a request names, checked; `Err` is the response.
pub(super) fn submission(
    key: Option<&str>,
    actor: String,
    by: &str,
) -> Result<Option<Submission>, Box<Response>> {
    let Some(key) = key else { return Ok(None) };
    let submission = Submission {
        key: key.to_ascii_lowercase(),
        actor,
        by: Some(by.to_owned()),
    };
    if submission.valid() {
        Ok(Some(submission))
    } else {
        Err(Box::new(refuse(
            StatusCode::BAD_REQUEST,
            "submission must be a UUID",
        )))
    }
}

/// Run the decision in its own task: a client that disconnects drops this
/// handler, never a store write half-way through.
///
/// A decision that went through forgets the board kept for paired devices,
/// so their next read (and its `external_waiting`) shows it at once.
pub(super) async fn detached<F>(state: &super::server::AppState, decide: F) -> Response
where
    F: Future<Output = (StatusCode, Value)> + Send + 'static,
{
    let sources = state.home_sources.clone();
    let decide = async move {
        let (status, body) = decide.await;
        if status.is_success() {
            sources.forget_device_board().await;
        }
        (status, body)
    };
    match tokio::spawn(decide).await {
        Ok((status, body)) => (status, Json(body)).into_response(),
        Err(error) => refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the decision did not finish: {error}"),
        ),
    }
}

pub(super) fn refuse(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

pub(super) fn recorded(submission: Option<&Submission>) -> Value {
    json!({ "state": "recorded", "submission": submission.map(|s| &s.key) })
}

pub(super) fn changed(generation: u64) -> Value {
    json!({ "state": "changed", "generation": generation })
}

fn rfc3339(at: time::OffsetDateTime) -> Option<String> {
    at.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// Whose decision is recorded, against this submission.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Whose {
    /// This sender under another key.
    Earlier,
    /// This key and sender, with another decision: a client bug.
    Reused,
    /// Anyone else, or a decision without a key.
    Elsewhere,
}

pub(super) fn whose(recorded: Option<&Submission>, mine: Option<&Submission>) -> Whose {
    match (recorded, mine) {
        (Some(recorded), Some(mine)) if recorded.actor == mine.actor => {
            if recorded.key == mine.key {
                Whose::Reused
            } else {
                Whose::Earlier
            }
        }
        _ => Whose::Elsewhere,
    }
}

fn state(whose: &Whose) -> &'static str {
    match whose {
        Whose::Earlier => "recorded_earlier",
        _ => "answered_elsewhere",
    }
}

/// The 409 (or 422) for a question already answered, from its reply.
/// `device`: a paired device reads it, and its answer excerpt is classified
/// whole ([`crate::decision::receipt_excerpt_for`]).
pub(super) fn answered(
    reply: &crate::collaboration::CollaborationReply,
    mine: Option<&Submission>,
    message: String,
    device: bool,
) -> (StatusCode, Value) {
    let whose = whose(reply.submission.as_deref(), mine);
    if whose == Whose::Reused {
        return reused();
    }
    let by = reply
        .submission
        .as_ref()
        .and_then(|s| s.by.clone())
        .or_else(|| {
            reply
                .operator_approval
                .as_ref()
                .map(|a| a.recorded_by.clone())
        });
    (
        StatusCode::CONFLICT,
        json!({
            "error": message,
            "receipt": {
                "state": state(&whose),
                "outcome": reply.status,
                "answer": crate::decision::receipt_excerpt_for(&reply.body, device),
                "at": rfc3339(reply.at),
                "by": by,
            },
        }),
    )
}

/// The 409 (or 422) for a review item already decided, from its
/// disposition.
pub(super) fn disposed(
    recorded: &crate::review::ReviewDisposition,
    mine: Option<&Submission>,
    message: String,
    device: bool,
) -> (StatusCode, Value) {
    let whose = whose(recorded.submission.as_ref(), mine);
    if whose == Whose::Reused {
        return reused();
    }
    (
        StatusCode::CONFLICT,
        json!({
            "error": message,
            "receipt": {
                "state": state(&whose),
                "outcome": recorded.kind,
                "note": recorded
                    .note
                    .as_deref()
                    .map(|note| crate::decision::receipt_excerpt_for(note, device)),
                "at": rfc3339(recorded.at),
                "by": recorded.by.label,
            },
        }),
    )
}

fn reused() -> (StatusCode, Value) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({ "error": "this submission key was already used for a different decision" }),
    )
}

/// Decided first on another host, which said so only in words.
pub(super) fn elsewhere_said(message: String) -> (StatusCode, Value) {
    let detail = crate::decision::receipt_excerpt(&message);
    (
        StatusCode::CONFLICT,
        json!({ "error": message, "receipt": { "state": "answered_elsewhere", "detail": detail } }),
    )
}

#[cfg(test)]
#[path = "decision_submit_tests.rs"]
mod tests;
