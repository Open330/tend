//! `decision_submission_check_v1`: what became of a decision a client
//! saved before sending it, read without writing anything.
//!
//! A phone or a browser keeps `{key, decision id, generation, draft}` for a
//! keyed decision (`decision_submission_v1`, [`super::decision_submit`])
//! until it reads a receipt. When it is reopened with one still kept, it
//! asks `POST /api/decisions/submissions` with
//! `{kind: "request"|"review", id, host?, submission, generation?}`; the
//! answer is `{receipt}` read from the item's own record, never a resend:
//!
//! - `recorded`: this key, from this sender, is the decision recorded.
//! - `recorded_earlier` / `answered_elsewhere`: another decision is
//!   recorded (this sender's under another key, or anyone else's), as the
//!   submit receipts say it.
//! - `pending`: nothing is recorded yet and the item is still the
//!   `generation` the client read: the person may send it again.
//! - `changed`: the checked generation is stale (`generation` is the current
//!   one): read it before sending.
//! - `gone`: the item is no longer there, or closed without an answer.
//! - `unknown`: the owning Fleet daemon could not confirm the decision.
//!
//! The item may have left Your turn long before: a question is read from
//! its store (on a Fleet host, `CollaborationGet`), and a review item by
//! exact id in the owning daemon's review store. Older Fleet relays can
//! confirm a review while it is visible in their queue or history.
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{console, console_route, fleet_hosts, local_alias, FLEET_READ_TIMEOUT};
use crate::dashboard::decision_submit;
use crate::dashboard::server::AppState;
use crate::decision::{ReviewSubmissionCheck, Submission};
use crate::fleet::{
    FleetCommandResult, FleetHostSnapshot, FleetHostState, FleetOperation, FleetRuntime,
    HostAccessMode, NodeId,
};

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum CheckKind {
    Request,
    Review,
}

#[derive(Debug, Deserialize)]
pub(in crate::dashboard) struct SubmissionCheck {
    kind: CheckKind,
    id: String,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    host_node: Option<NodeId>,
    submission: String,
    #[serde(default)]
    generation: Option<u64>,
}

type Checked = (StatusCode, Value);

fn ok(receipt: Value) -> Checked {
    (StatusCode::OK, json!({ "receipt": receipt }))
}

fn refused(status: StatusCode, message: impl Into<String>) -> Checked {
    (status, json!({ "error": message.into() }))
}

fn gone() -> Checked {
    ok(json!({ "state": "gone" }))
}

/// Undecided: pending at the generation the client read, else changed.
fn undecided(seen: Option<u64>, now: u64) -> Checked {
    if seen.is_some_and(|seen| seen != now) {
        ok(decision_submit::changed(now))
    } else {
        ok(json!({ "state": "pending", "generation": now }))
    }
}

fn is_mine(recorded: Option<&Submission>, mine: &Submission) -> bool {
    recorded.is_some_and(|recorded| recorded.key == mine.key && recorded.actor == mine.actor)
}

/// A settled refusal's receipt, as a check answers it.
fn settled((_, body): (StatusCode, Value)) -> Checked {
    match body.get("receipt") {
        Some(receipt) => ok(receipt.clone()),
        None => (StatusCode::BAD_GATEWAY, body),
    }
}

fn request_state(
    request: &crate::collaboration::CollaborationRequest,
    mine: &Submission,
    seen: Option<u64>,
    device: bool,
) -> Checked {
    match &request.reply {
        Some(reply) if is_mine(reply.submission.as_deref(), mine) => {
            ok(decision_submit::recorded(Some(mine)))
        }
        Some(reply) => settled(decision_submit::answered(
            reply,
            Some(mine),
            format!("request {} is already answered", request.id),
            device,
        )),
        None if request.status.is_terminal() => gone(),
        None => undecided(seen, request.generation()),
    }
}

/// `POST /api/decisions/submissions`: read-only, so any paired device and
/// any operator may ask; the sender is the one keys are recorded under.
pub(in crate::dashboard) async fn check_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<crate::dashboard::devices::DeviceAuth>>,
    Json(check): Json<SubmissionCheck>,
) -> Response {
    let (by, account) = super::operator_identity(&state, &headers, device.as_deref());
    let actor = decision_submit::actor(device.as_deref(), &by, &account);
    let mine = match decision_submit::submission(Some(&check.submission), actor, &by) {
        Ok(Some(mine)) => mine,
        Ok(None) => {
            return decision_submit::refuse(StatusCode::BAD_REQUEST, "submission is required")
        }
        Err(response) => return *response,
    };
    let (code, body) = check_submission(&state, &check, &mine, device.is_some()).await;
    (code, Json(body)).into_response()
}

/// `device`: a paired device asking, which never learns anything about an
/// external participant's card ([`crate::collaboration::hidden_from_devices`]):
/// one reads as gone, here or on a Fleet host, its answer never returned.
pub(in crate::dashboard) async fn check_submission(
    state: &AppState,
    check: &SubmissionCheck,
    mine: &Submission,
    device: bool,
) -> Checked {
    let hosts = fleet_hosts(state).await;
    let remote = check
        .host
        .as_deref()
        .filter(|alias| *alias != local_alias(&hosts) && *alias != "this host");
    if remote.is_none() && check.host_node.is_some() {
        return ok(json!({ "state": "unknown" }));
    }
    match (check.kind, remote) {
        (CheckKind::Request, None) => request_local(state, check, mine, device).await,
        (CheckKind::Review, None) => review_local(state, check, mine, device).await,
        (kind, Some(alias)) => {
            let host = hosts.iter().find(|host| host.alias == alias && !host.local);
            if check.host_node.as_ref().is_some_and(|expected| {
                host.and_then(|host| host.node_id.as_ref()) != Some(expected)
            }) {
                return ok(json!({ "state": "unknown" }));
            }
            let Some(fleet) = &state.fleet else {
                return refused(StatusCode::NOT_FOUND, "Fleet is not enabled here");
            };
            let Some(host) = host else {
                return refused(StatusCode::NOT_FOUND, format!("no Fleet host {alias}"));
            };
            match kind {
                CheckKind::Request => request_remote(fleet, host, check, mine, device).await,
                CheckKind::Review => review_remote(fleet, host, check, mine, device).await,
            }
        }
    }
}

async fn request_local(
    state: &AppState,
    check: &SubmissionCheck,
    mine: &Submission,
    device: bool,
) -> Checked {
    use crate::collaboration::CollaborationError as E;
    match state.collaboration.peek_for(&console(), &check.id).await {
        // Sent by or to an external participant: no such request for a
        // device (the read never acknowledges a reply).
        Ok(request) if device && crate::collaboration::involves_external(&request) => gone(),
        Ok(request) => request_state(&request, mine, check.generation, device),
        Err(E::NotFound(_)) => gone(),
        Err(e @ E::NotParticipant(_)) => refused(StatusCode::FORBIDDEN, e.to_string()),
        Err(other) => refused(StatusCode::SERVICE_UNAVAILABLE, other.to_string()),
    }
}

async fn review_local(
    state: &AppState,
    check: &SubmissionCheck,
    mine: &Submission,
    device: bool,
) -> Checked {
    match review_check(check, mine)
        .read_for(&state.reviews, device)
        .await
    {
        Ok(receipt) => ok(receipt),
        Err(error) => refused(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

fn review_check(check: &SubmissionCheck, mine: &Submission) -> ReviewSubmissionCheck {
    ReviewSubmissionCheck {
        id: check.id.clone(),
        submission: mine.clone(),
        generation: check.generation,
    }
}

async fn request_remote(
    fleet: &FleetRuntime,
    host: &FleetHostSnapshot,
    check: &SubmissionCheck,
    mine: &Submission,
    device: bool,
) -> Checked {
    let alias = &host.alias;
    // A paired device's check goes only to a host that reads without
    // acknowledging a reply and treats it as a device's: elsewhere every id
    // reads alike, as not known. The owner reads as before.
    let unknown = || ok(json!({ "state": "unknown" }));
    if device && !crate::dashboard::decisions::device_decisions(host) {
        return unknown();
    }
    let read = read_on_host(
        fleet,
        host,
        FleetOperation::CollaborationGet {
            pane: console_route(),
            request_id: check.id.clone(),
            peek: device,
            device,
        },
    )
    .await;
    match read {
        Ok(result) => match result.collaboration_request {
            // Sent by or to an external participant: no such request for a
            // device, whoever it was addressed to.
            Some(request)
                if request.id == check.id
                    && device
                    && crate::collaboration::involves_external(&request) =>
            {
                gone()
            }
            Some(request) if request.id == check.id => {
                if request.to.console {
                    let (code, mut body) = request_state(&request, mine, check.generation, device);
                    if crate::collaboration::start_failed::is_start_item(&request) {
                        if let Some(receipt) = body.get_mut("receipt") {
                            receipt["host"] = json!(alias);
                        }
                    }
                    (code, body)
                } else {
                    refused(
                        StatusCode::FORBIDDEN,
                        "that request is not addressed to you",
                    )
                }
            }
            // A device's read never tells an id the host would not show it
            // from one it does not have.
            Some(_) if device => gone(),
            Some(_) => refused(
                StatusCode::BAD_GATEWAY,
                format!("{alias} answered for another request"),
            ),
            None => gone(),
        },
        // The Fleet manager refused a device's read to a relay that does
        // not take one (newer than the snapshot said): as on such a host.
        Err(error) if device && error.contains(crate::fleet::DEVICE_DECISION_REFUSED) => unknown(),
        // The source daemon refuses a device's read of an external row as
        // an unknown id; a refusal for not being addressed reads the same.
        Err(error) if error.contains("not found") => gone(),
        Err(error) if device && error.contains("does not belong to the calling participant") => {
            gone()
        }
        Err(error) => refused(StatusCode::BAD_GATEWAY, format!("{alias}: {error}")),
    }
}

/// `device`: a paired device's check goes only to a host whose decision
/// reads leave external cards out at the source
/// ([`crate::dashboard::decisions::filters_external`]), as every other device
/// read does; elsewhere every id reads alike, as not known. Its fallback
/// lists are read without external cards, so they cannot push a review past
/// a page. The owner reads as before.
async fn review_remote(
    fleet: &FleetRuntime,
    host: &FleetHostSnapshot,
    check: &SubmissionCheck,
    mine: &Submission,
    device: bool,
) -> Checked {
    if device && !crate::dashboard::decisions::filters_external(host) {
        return ok(json!({ "state": "unknown" }));
    }
    if !host
        .capabilities
        .iter()
        .any(|capability| capability == crate::decision::SUBMISSION_CHECK_CAPABILITY)
    {
        if host.state == FleetHostState::Online && host.mode == HostAccessMode::Control {
            return review_from_lists(fleet, host, check, mine, device).await;
        }
        return ok(json!({ "state": "unknown" }));
    }
    let result = read_on_host(
        fleet,
        host,
        FleetOperation::ReviewSubmissionCheck {
            check: review_check(check, mine),
            device,
        },
    )
    .await;
    ok(result
        .ok()
        .and_then(|result| result.review_submission_check)
        .map(|receipt| *receipt)
        .filter(|receipt| match receipt["state"].as_str() {
            Some("recorded") => receipt["submission"] == mine.key,
            // An older client has no owner to prove a missing exact row against.
            Some("gone") => check.host_node.is_some(),
            _ => true,
        })
        .unwrap_or_else(|| json!({ "state": "unknown" })))
}

async fn read_on_host(
    fleet: &FleetRuntime,
    host: &FleetHostSnapshot,
    operation: FleetOperation,
) -> Result<FleetCommandResult, String> {
    if let Some(node) = &host.node_id {
        fleet
            .execute_on_node(&host.alias, node.clone(), operation, FLEET_READ_TIMEOUT)
            .await
    } else {
        fleet
            .execute(&host.alias, operation, FLEET_READ_TIMEOUT)
            .await
    }
}

async fn review_from_lists(
    fleet: &FleetRuntime,
    host: &FleetHostSnapshot,
    check: &SubmissionCheck,
    mine: &Submission,
    device: bool,
) -> Checked {
    use crate::decision_queue::{DecidedItem, PendingItem, MAX_QUEUE_LIMIT};

    let queue = read_on_host(
        fleet,
        host,
        FleetOperation::DecisionQueue {
            limit: MAX_QUEUE_LIMIT,
            external: if device {
                crate::collaboration::ExternalCards::Hide
            } else {
                crate::collaboration::ExternalCards::Include
            },
        },
    )
    .await;
    if let Ok(FleetCommandResult {
        accepted: true,
        decision_queue: Some(queue),
        ..
    }) = queue
    {
        if let Some(generation) = queue.items.iter().find_map(|entry| match entry {
            PendingItem::Review(item) if item.id == check.id && item.is_open() => {
                Some(item.generation)
            }
            _ => None,
        }) {
            return undecided(check.generation, generation);
        }
    }

    // Either list can be incomplete. A history hit can still confirm the
    // disposition when the queue read failed or the item was past its cut.
    let history = read_on_host(
        fleet,
        host,
        FleetOperation::DecisionHistory {
            limit: MAX_QUEUE_LIMIT,
            include_closures: false,
            hide_external: device,
        },
    )
    .await;
    if let Ok(FleetCommandResult {
        accepted: true,
        decision_history: Some(history),
        ..
    }) = history
    {
        for entry in &history.items {
            let DecidedItem::Review(item) = entry else {
                continue;
            };
            if item.id != check.id {
                continue;
            }
            let Some(recorded) = &item.disposition else {
                continue;
            };
            if check.generation.is_some_and(|seen| seen != item.generation) {
                return ok(decision_submit::changed(item.generation));
            }
            if is_mine(recorded.submission.as_ref(), mine) {
                return ok(decision_submit::recorded(Some(mine)));
            }
            // A relay predating keyed submissions can omit the stored key.
            if recorded.submission.is_some() || super::checks_submissions(host) {
                return settled(decision_submit::disposed(
                    recorded,
                    Some(mine),
                    format!("review {} is already decided", item.id),
                    device,
                ));
            }
        }
    }
    ok(json!({ "state": "unknown" }))
}

#[cfg(test)]
#[path = "decision_check_tests.rs"]
mod tests;
