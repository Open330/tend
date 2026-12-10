//! Owner routes for the outbound relay (inside the operator write layer, like
//! [`crate::dashboard::external`]'s admin routes).
//!
//! | Route | What |
//! | --- | --- |
//! | `POST /api/external/assignments` | propose an assignment (`tend external assign`) |
//! | `GET /api/external/outbound` | recent outbound rows and inbound messages |
use super::{Payload, Relay};
use crate::dashboard::server::AppState;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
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
    let payload = Payload::Assignment {
        objective: body.objective,
        acceptance_criteria: body.acceptance_criteria,
        basis_revision: body.basis_revision,
        inputs: body.inputs,
        brief: body.brief,
    };
    let relay = Relay::from_state(&state);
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
    match state.outbound.recent(since) {
        Ok(rows) => Json(json!({ "outbound": rows })).into_response(),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "the outbound store is unavailable",
        ),
    }
}
