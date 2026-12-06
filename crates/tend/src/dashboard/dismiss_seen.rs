//! Dismiss seen (`POST /api/home/dismiss-seen`, IPC `home_dismiss_seen`):
//! fold the Older and Unknown rows the person has seen, with receipts and
//! Undo. See [`crate::home_board::dismiss`].
use super::{home, server::AppState};
use crate::home_board::dismiss::{Outcome, Request};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

pub(super) async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(request): Json<Request>,
) -> Response {
    let Some((actor, decide_only)) = home::later_scope(&state, &headers, device.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match run(&state, &actor, decide_only, request).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(error) => (StatusCode::CONFLICT, Json(json!({ "error": error }))).into_response(),
    }
}

pub(crate) async fn run(
    state: &AppState,
    actor: &str,
    decide_only: bool,
    request: Request,
) -> Result<Outcome, String> {
    let raw = home::board(state, home::DEFAULT_LIMIT).await;
    let board = state
        .home_sources
        .operator_board(raw, actor, decide_only, None)
        .await;
    // Unknown rows are this host's agents; a decide-only device sees none.
    let agents = if decide_only {
        Vec::new()
    } else {
        state.store.snapshot().await
    };
    let outcome = state
        .home_sources
        .dismiss_seen(&board, &agents, actor, request)
        .await?;
    if outcome.dismissed + outcome.restored > 0 {
        *state.home_sources.last_board.lock().await = None;
    }
    Ok(outcome)
}
