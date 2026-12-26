//! Owner routes for the outbound relay (inside the operator write layer, like
//! [`crate::dashboard::external`]'s admin routes).
//!
//! | Route | What |
//! | --- | --- |
//! | `POST /api/external/assignments` | propose an assignment (`tend external assign`) |
//! | `GET /api/external/outbound` | recent outbound rows and inbound messages |
//! | `POST /api/external/engagements/{id}/end-text-allowance` | end an engagement's text allowance, leaving it open |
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

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(in crate::dashboard) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/external/assignments",
            post(assign).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/external/outbound", get(outbound))
        .route(
            "/api/external/engagements/{id}/end-text-allowance",
            post(end_text_allowance),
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

async fn outbound(State(state): State<AppState>) -> Response {
    let since = time::OffsetDateTime::now_utc().unix_timestamp() - 30 * 24 * 60 * 60;
    let read = state
        .outbound
        .recent(since)
        .and_then(|rows| Ok((rows, state.outbound.allowance_uses()?)));
    match read {
        Ok((rows, uses)) => {
            // A send under the text allowance says so, with how many were
            // left after it.
            let rows: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|row| {
                    let used = uses.get(&row.id);
                    let mut value = json!(row);
                    if let Some(used) = used {
                        value["text_allowance"] = json!(used);
                    }
                    value
                })
                .collect();
            Json(json!({ "outbound": rows })).into_response()
        }
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "the outbound store is unavailable",
        ),
    }
}

async fn end_text_allowance(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match Relay::from_state(&state).end_text_allowance(&id).await {
        Ok(true) => {
            crate::dashboard::decisions::audit(
                state.decision_audit.as_ref(),
                json!({
                    "at": time::OffsetDateTime::now_utc()
                        .format(&time::format_description::well_known::Rfc3339).ok(),
                    "by": "owner", "action": "external_text_allowance_ended", "id": id,
                    "status": 200,
                }),
            )
            .await;
            Json(json!({ "ended": id })).into_response()
        }
        Ok(false) => error(
            StatusCode::NOT_FOUND,
            "that engagement has no text allowance in force",
        ),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "the outbound store is unavailable; the allowance is not ended (retry, or revoke the engagement)",
        ),
    }
}
