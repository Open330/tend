//! `decision_submission_v1`: a decision is never lost on a bad connection.
//!
//! An answer (`POST /api/decisions/requests/{id}`) or a review decision
//! (`POST /api/decisions/reviews/{id}`) may carry two optional fields:
//!
//! - `submission`: a UUID the client makes for this decision and sends
//!   again, unchanged, with every retry of it. A new decision (or the same
//!   one with any field changed, an edited answer included) gets a new key.
//! - `generation`: the item's `generation` as the client read it. A
//!   question's grows when its asker adds to it; an answer to an older one
//!   is refused (409, nothing recorded) so the person reads the addition
//!   first. A review item's never changes; a mismatch is refused the same
//!   way.
//!
//! Every answer then carries a `receipt` whose `state` is what the client
//! shows:
//!
//! - `recorded`: this decision is recorded (now, or by an earlier try of
//!   this submission whose answer was lost).
//! - `recorded_earlier`: someone already decided it, and that was this same
//!   person and client in an earlier submission (an edited retry after a
//!   lost answer); the recorded decision is in `outcome`/`answer`/`note`.
//! - `answered_elsewhere`: someone else decided it first: `outcome`, `by`,
//!   `at` and the recorded `answer` or `note` when the host says them, else
//!   its words in `detail`. Nothing of this submission was recorded.
//! - `changed`: the item changed since it was read (`generation` is the
//!   current one). Nothing was recorded.
//! - `pending`: the same submission is being recorded right now (202).
//!
//! Without a receipt (a 5xx, a timeout, no response at all) the outcome is
//! unknown: the client keeps the draft and the key and retries; the retry
//! reads what is recorded before writing anything (see
//! [`super::devices::Begin`] and the stores' replay of an identical
//! decision), so the asker never gets a second reply.
use axum::{
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};
use std::future::Future;

use super::devices::{Begin, DeviceAuth};
use super::server::AppState;

/// How much of a recorded answer or note a receipt repeats.
const EXCERPT_CHARS: usize = 280;

pub(super) struct Submit<'a> {
    pub key: Option<&'a str>,
    pub actor: String,
    pub item: String,
    /// Everything the decision depends on, for the key's fingerprint.
    pub payload: Value,
}

/// Whose keys these are: a paired device's id, else the web operator's
/// label (`web:<email>`, `web:token`).
pub(super) fn actor(device: Option<&DeviceAuth>, by: &str) -> String {
    device.map_or_else(|| by.to_owned(), |device| format!("device:{}", device.id))
}

/// What a submission decides: `<host>/<kind>/<id>`, `local` for here.
pub(super) fn item(host: Option<&str>, kind: &str, id: &str) -> String {
    format!("{}/{kind}/{id}", host.unwrap_or("local"))
}

fn fingerprint(item: &str, payload: &Value) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [item.to_owned(), payload.to_string()] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().to_vec()
}

/// Responses worth keeping for a key: the decision's final outcome. Any
/// other (a host not answering, a store not open) leaves the submission
/// to be applied again on its next retry.
fn settles(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::OK | StatusCode::BAD_REQUEST | StatusCode::CONFLICT
    )
}

/// Apply `decide` under the submission's key, or answer for the key
/// without applying anything.
pub(super) async fn run<F>(state: &AppState, submit: Submit<'_>, decide: F) -> Response
where
    F: Future<Output = (StatusCode, Value)>,
{
    let Some(key) = submit.key else {
        let (status, body) = decide.await;
        return (status, Json(body)).into_response();
    };
    if uuid::Uuid::parse_str(key).is_err() {
        return refuse(StatusCode::BAD_REQUEST, "submission must be a UUID");
    }
    let print = fingerprint(&submit.item, &submit.payload);
    let begin = state
        .devices
        .begin_submission(&submit.actor, key, &print, &submit.item);
    match begin {
        // Nothing applied: without the reservation a lost answer could not
        // be told apart later.
        Err(error) => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("could not record this submission: {error}"),
        ),
        Ok(Begin::Settled(status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
            Json(body),
        )
            .into_response(),
        Ok(Begin::InFlight) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "error": "this decision is being recorded; ask again in a moment",
                "receipt": { "state": "pending", "submission": key },
            })),
        )
            .into_response(),
        Ok(Begin::Reused) => refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "this submission key was already used for a different decision",
        ),
        Ok(Begin::Apply) => {
            let (status, mut body) = decide.await;
            if let Some(receipt) = body.get_mut("receipt").and_then(Value::as_object_mut) {
                receipt.insert("submission".into(), json!(key));
                if receipt.get("state").and_then(Value::as_str) == Some("answered_elsewhere")
                    && state
                        .devices
                        .recorded_before(&submit.actor, key, &submit.item)
                {
                    receipt.insert("state".into(), json!("recorded_earlier"));
                }
            }
            if settles(status) {
                state
                    .devices
                    .settle_submission(&submit.actor, key, status.as_u16(), &body);
            } else {
                state.devices.release_submission(&submit.actor, key);
            }
            (status, Json(body)).into_response()
        }
    }
}

fn refuse(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

pub(super) fn recorded() -> Value {
    json!({ "state": "recorded" })
}

pub(super) fn changed(generation: u64) -> Value {
    json!({ "state": "changed", "generation": generation })
}

fn excerpt(text: &str) -> String {
    match text.char_indices().nth(EXCERPT_CHARS) {
        None => text.to_owned(),
        Some((end, _)) => format!("{}\u{2026}", text[..end].trim_end()),
    }
}

fn rfc3339(at: time::OffsetDateTime) -> Option<String> {
    at.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// A question someone answered first, as its reply records it.
pub(super) fn answer_elsewhere(reply: &crate::collaboration::CollaborationReply) -> Value {
    json!({
        "state": "answered_elsewhere",
        "outcome": reply.status,
        "answer": excerpt(&reply.body),
        "at": rfc3339(reply.at),
        "by": reply.operator_approval.as_ref().map(|approval| &approval.recorded_by),
    })
}

/// A review item someone decided first, as its disposition records it.
pub(super) fn review_elsewhere(recorded: &crate::review::ReviewDisposition) -> Value {
    json!({
        "state": "answered_elsewhere",
        "outcome": recorded.kind,
        "note": recorded.note.as_deref().map(excerpt),
        "at": rfc3339(recorded.at),
        "by": recorded.by.label,
    })
}

/// Decided first on another host, which said so only in words.
pub(super) fn elsewhere_said(message: &str) -> Value {
    json!({ "state": "answered_elsewhere", "detail": excerpt(message) })
}

#[cfg(test)]
#[path = "decision_submit_tests.rs"]
mod tests;
