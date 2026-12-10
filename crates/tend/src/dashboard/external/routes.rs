//! Owner-only HTTP routes for external participants and engagements.
//!
//! | Route | Who | What |
//! | --- | --- | --- |
//! | `GET /api/external/participants` | operator | every participant, revoked ones included |
//! | `POST /api/external/participants/{id}/revoke` | operator | revoke one participant and close its engagements |
//! | `GET /api/external/engagements` | operator | every engagement, closed ones included |
//! | `POST /api/external/engagements` | operator | open one engagement for a participant on a Work |
//!
//! These are mounted inside the operator write layer (`server.rs`), so they
//! need the dashboard token or an operator session with the CSRF proof, just
//! like the device admin routes. Participant creation is not here: a
//! participant is minted by approving a remote MCP authorization as external
//! in the OAuth flow (`POST /api/devices/approve` with `external: true`).
//! Approvals, revocations and openings are written to the decision audit
//! (never a token, never a request body).

use super::{Action, InputLevel};
use crate::dashboard::server::AppState;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::Deserialize;
use serde_json::json;

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn audit(state: &AppState, entry: serde_json::Value) {
    let mut entry = entry;
    entry["at"] = json!(time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok());
    crate::dashboard::decisions::audit(state.decision_audit.as_ref(), entry).await;
}

/// Who is acting: the token or the signed-in operator. Mirrors the device
/// admin routes' `approved_by`, reduced to the label this module records.
fn created_by(state: &AppState, headers: &HeaderMap) -> String {
    match crate::dashboard::operator::authenticate(
        state.config.token.as_deref(),
        &state.operator,
        headers,
    ) {
        Some(crate::dashboard::operator::OperatorAuth::Session) => "owner-session".to_owned(),
        _ => "owner-cli".to_owned(),
    }
}

/// Operator management of external participants and engagements. Mounted
/// inside the operator write layer, so these need the dashboard token or an
/// operator session with the CSRF proof.
pub(in crate::dashboard) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/api/external/participants", get(list_participants))
        .route(
            "/api/external/participants/{id}/revoke",
            post(revoke_participant),
        )
        .route("/api/external/engagements", get(list_engagements))
        .route(
            "/api/external/engagements",
            post(open_engagement).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .layer(middleware::map_response(no_store))
}

async fn list_participants(State(state): State<AppState>) -> Response {
    Json(json!({ "participants": state.external.participants() })).into_response()
}

async fn list_engagements(State(state): State<AppState>) -> Response {
    Json(json!({ "engagements": state.external.engagements() })).into_response()
}

async fn revoke_participant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    match state.external.revoke_participant(&id) {
        Ok(true) => {
            tracing::info!(participant = %id, "external participant revoked");
            audit(
                &state,
                json!({
                    "by": created_by(&state, &headers),
                    "action": "external_participant_revoked", "id": id, "status": 200,
                }),
            )
            .await;
            Json(json!({ "revoked": id })).into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "no such live external participant"),
        Err(e) => {
            tracing::warn!(error = %e, "external participant store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the external participant store is unavailable",
            )
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenBody {
    /// The participant's id or name.
    participant: String,
    /// The host the engagement runs on. Absent is the configured node or
    /// `"local"`.
    #[serde(default)]
    host_node: Option<String>,
    workspace: String,
    work: String,
    /// When the engagement stops working, unix seconds.
    expires_at: i64,
    /// Allowed actions: `converse`, `text_result`, `patch`.
    #[serde(default)]
    actions: Vec<String>,
    /// What may go out as the Work's input: `repo`, `excerpts` (default) or
    /// `private_repo`.
    #[serde(default)]
    input_level: Option<String>,
}

async fn open_engagement(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(body) = serde_json::from_slice::<OpenBody>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "expected {\"participant\":..., \"workspace\":..., \"work\":..., \"expires_at\":..., \"actions\":[...], \"input_level\":...}",
        );
    };
    let Some(participant) = state.external.find_participant(&body.participant) else {
        return error(
            StatusCode::NOT_FOUND,
            "no such external participant; list them with `tend external list`",
        );
    };
    if participant.revoked_at.is_some() {
        return error(
            StatusCode::CONFLICT,
            "that external participant is revoked; approve a new one",
        );
    }
    let mut actions = Vec::new();
    for name in &body.actions {
        match Action::parse_public(name) {
            Some(action) => actions.push(action),
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "actions must be any of converse, text_result, patch",
                )
            }
        }
    }
    if actions.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "name at least one action: converse, text_result or patch",
        );
    }
    let input_level = InputLevel::from_stored(body.input_level.as_deref().unwrap_or("excerpts"));
    let host_node = body.host_node.unwrap_or_else(|| "local".to_owned());
    let by = created_by(&state, &headers);
    match state.external.open_engagement(
        &participant.id,
        &host_node,
        &body.workspace,
        &body.work,
        body.expires_at,
        actions,
        input_level,
        &by,
    ) {
        Ok(Some(engagement)) => {
            tracing::info!(
                engagement = %engagement.id,
                participant = %participant.id,
                "external engagement opened"
            );
            audit(
                &state,
                json!({
                    "by": by, "action": "external_engagement_opened",
                    "id": engagement.id, "participant": participant.id,
                    "host_node": engagement.host_node, "workspace": engagement.workspace_id,
                    "work": engagement.work_id, "input_level": engagement.input_level.as_str(),
                    "status": 200,
                }),
            )
            .await;
            Json(json!({ "engagement": engagement })).into_response()
        }
        Ok(None) => error(
            StatusCode::CONFLICT,
            "that external participant is revoked; approve a new one",
        ),
        Err(e) => {
            tracing::warn!(error = %e, "external engagement store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the external participant store is unavailable",
            )
        }
    }
}
