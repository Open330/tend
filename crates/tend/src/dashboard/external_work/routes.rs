//! Owner routes for the outbound relay (inside the operator write layer, like
//! [`crate::dashboard::external`]'s admin routes).
//!
//! | Route | What |
//! | --- | --- |
//! | `POST /api/external/assignments` | propose an assignment (`tend external assign`) |
//! | `GET /api/external/outbound` | recent outbound rows and inbound messages |
//! | `GET /api/external/outbound/{id}/status` | where one outbound row stands ([`status`]) |
use super::{Payload, Relay};
use crate::dashboard::server::AppState;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use serde_json::json;

mod status;

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(in crate::dashboard) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/external/assignments",
            post(assign).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/external/outbound/{id}/renew",
            post(super::renew::renew),
        )
        .route("/api/external/outbound/{id}/result", get(result))
        .route("/api/external/outbound", get(outbound))
        .route(
            "/api/external/outbound/{id}/status",
            get(status::outbound_status),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignBody {
    engagement: String,
    objective: String,
    acceptance_criteria: Vec<String>,
    #[serde(default)]
    basis_revision: Option<String>,
    #[serde(default)]
    inputs: Vec<super::Input>,
    #[serde(default)]
    brief: Option<String>,
}

async fn assign(State(state): State<AppState>, body: Bytes) -> Response {
    let body = match serde_json::from_slice::<AssignBody>(&body) {
        Ok(body) => body,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                &format!("expected {{\"engagement\", \"objective\", \"acceptance_criteria\", \"inputs\"?, \"basis_revision\"?, \"brief\"?}}: {e}"),
            )
        }
    };
    let Some(engagement) = state
        .external
        .engagements()
        .into_iter()
        .find(|e| e.id == body.engagement)
    else {
        return error(
            StatusCode::NOT_FOUND,
            "no such engagement; list them with `tend external engagements`",
        );
    };
    let name = state
        .external
        .participants()
        .into_iter()
        .find(|p| p.id == engagement.participant_id)
        .map(|p| p.name)
        .unwrap_or_default();
    let relay = Relay::from_state(&state);
    if engagement.input_level_unreadable {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "this engagement's stored input level cannot be read by this build",
        );
    }
    // Level check first: an excerpt input to a repo-level engagement is refused
    // for being above level before any file is read, so the error names the
    // level rather than a missing checkout.
    for input in &body.inputs {
        if input.level() > engagement.input_level {
            return error(
                StatusCode::CONFLICT,
                &format!(
                    "this engagement allows inputs up to `{}`; a {} input needs `{}`",
                    engagement.input_level.as_str(),
                    input.level().as_str(),
                    input.level().as_str()
                ),
            );
        }
    }
    // The server reads every excerpt itself, confined to the Work's checkout
    // binding (finding 4): the owner CLI sends only the relative path, never the
    // bytes, so the client cwd can never smuggle in a file outside the Work. A
    // Work with no checkout binding refuses the excerpt.
    let checkout = relay
        .work_checkout(&engagement.workspace_id, &engagement.work_id)
        .await;
    let mut inputs = Vec::with_capacity(body.inputs.len());
    for input in body.inputs {
        match input {
            super::Input::Excerpt { path, lines, .. } => {
                let Some(root) = checkout.clone() else {
                    return error(
                        StatusCode::CONFLICT,
                        "this Work has no checkout to read an excerpt from; send the input at repo level",
                    );
                };
                // The confined read opens files (O_NOFOLLOW) and may touch a slow
                // disk or a FIFO: run it off the async runtime.
                let read_path = path.clone();
                let read_lines = lines.clone();
                let read = tokio::task::spawn_blocking(move || {
                    super::read_excerpt(&root, &read_path, read_lines.as_deref())
                })
                .await;
                let text = match read {
                    Ok(Ok(text)) => text,
                    Ok(Err(message)) => return error(StatusCode::CONFLICT, &message),
                    Err(_) => return error(StatusCode::CONFLICT, "reading the excerpt failed"),
                };
                inputs.push(super::Input::Excerpt { path, lines, text });
            }
            other => inputs.push(other),
        }
    }
    let payload = Payload::Assignment {
        objective: body.objective,
        acceptance_criteria: body.acceptance_criteria,
        basis_revision: body.basis_revision,
        inputs,
        brief: body.brief,
    };
    match relay
        .propose(&super::relay_console(), &engagement, &name, payload, None)
        .await
    {
        Ok(receipt) => Json(receipt).into_response(),
        Err(message) => error(StatusCode::CONFLICT, &message),
    }
}

fn sent_id(row: &super::Row) -> Option<&str> {
    row.request_id
        .as_deref()
        .filter(|id| row.state == super::State::Sent && !id.trim().is_empty())
}

fn assignment_id(row: &super::Row) -> Option<&str> {
    sent_id(row).filter(|_| matches!(row.payload, Payload::Assignment { .. }))
}

async fn outbound(State(state): State<AppState>) -> Response {
    let since = time::OffsetDateTime::now_utc().unix_timestamp() - 30 * 24 * 60 * 60;
    let read = state.outbound.recent(since).and_then(|rows| {
        Ok((
            rows,
            state.outbound.charged_rows()?,
            state.outbound.ask_findings()?,
        ))
    });
    match read {
        Ok((rows, charged, mut findings)) => {
            // `unasked`: it went out under the participant's standing text
            // setting. A row is charged before it is sent, so that alone does
            // not say so. `ask_findings`: what the text check found when that
            // setting was on and the owner was asked instead (kinds only).
            let relay = Relay::from_state(&state);
            let keys: Vec<_> = rows
                .iter()
                .filter_map(|row| {
                    Some((
                        assignment_id(row)?,
                        row.participant_id.as_str(),
                        row.engagement_id.as_str(),
                    ))
                })
                .collect();
            let progress = state.collaboration.external_progress(&keys).await;
            let mut values = Vec::with_capacity(rows.len());
            for row in &rows {
                let mut value = json!(row);
                value["renewable"] = json!(super::renew::eligible(&relay, row));
                if let Some((status, received, read)) =
                    assignment_id(row).and_then(|id| progress.get(id))
                {
                    value["mailbox_status"] = json!(status);
                    value["reply_received"] = json!(received);
                    value["reply_read"] = json!(read);
                }
                value["ask_findings"] = json!(findings.remove(&row.id).unwrap_or_default());
                if sent_id(row).is_some() && charged.contains(&row.id) {
                    value["unasked"] = json!(true);
                }
                values.push(value);
            }
            Json(json!({ "outbound": values })).into_response()
        }
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "the outbound store is unavailable",
        ),
    }
}

// A dashboard view must not acknowledge a reply on the requester's behalf.
async fn sent_request(
    state: &AppState,
    row: &super::Row,
) -> Option<crate::collaboration::CollaborationRequest> {
    use crate::collaboration::{CollaborationStore, Participant};
    let id = assignment_id(row)?;
    let request = state
        .collaboration
        .peek_for(&super::relay_console(), id)
        .await
        .ok()?;
    let (from, input, _) = super::assignment_request(row).ok()?;
    let to = Participant::external(&row.participant_id, &row.engagement_id);
    CollaborationStore::is_external_dispatch_of(&request, &from, &to, &input).then_some(request)
}

async fn result(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let row = match state.outbound.get(&id) {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "unknown outbound row"),
        Err(_) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the outbound store is unavailable",
            )
        }
    };
    let Some(request) = sent_request(&state, &row).await else {
        return error(StatusCode::NOT_FOUND, "sent assignment unavailable");
    };
    let Some(reply) = request.reply else {
        return error(StatusCode::CONFLICT, "no reply yet");
    };
    Json(json!({"request_id":request.id, "status":reply.status, "body":reply.body, "untrusted":true})).into_response()
}
