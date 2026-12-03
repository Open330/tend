//! Record outside work on the exact request visible to this operator.
use super::{home, server::AppState};
use crate::collaboration::outside::{Change, OnHost};
use crate::fleet::{FleetHostState, FleetOperation, HostAccessMode};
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
    Json(request): Json<Change>,
) -> Response {
    let Some((actor, decide_only)) = home::later_scope(&state, &headers, device.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match set(&state, &actor, decide_only, request).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => (StatusCode::CONFLICT, Json(json!({"error":error}))).into_response(),
    }
}

pub(crate) async fn set(
    state: &AppState,
    profile: &str,
    decide_only: bool,
    request: Change,
) -> Result<(), String> {
    let board = home::scoped_board(state, 100, profile, decide_only, None).await;
    let card = ["needs_you", "waiting_on_you"]
        .into_iter()
        .flat_map(|lane| crate::home_board::cards(&board, lane))
        .find(|card| {
            card["authority"].as_str() == Some(&request.authority)
                && card["entry"]["can_wait_outside"] == true
                && card["entry"]["generation"].as_u64() == Some(request.generation)
        })
        .ok_or("question changed or cannot be updated here; refresh Your turn")?;
    let id = card["entry"]["request_id"]
        .as_str()
        .ok_or("missing question ID")?;
    if card["local"] == true {
        state
            .collaboration
            .set_waiting_outside(id, request.generation, request.waiting)
            .await
            .map_err(|e| e.to_string())?;
    } else {
        let host = card["host"].as_str().ok_or("missing host")?;
        let node_id = board["decision_hosts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|h| h["alias"] == host)
            .and_then(|h| serde_json::from_value(h["node_id"].clone()).ok())
            .ok_or("missing host identity")?;
        let fleet = state.fleet.as_ref().ok_or("Fleet unavailable")?;
        let snapshot = fleet.store.snapshot_selected(None).await;
        if !snapshot.hosts.iter().any(|h| {
            h.alias == host
                && h.node_id.as_ref() == Some(&node_id)
                && h.state == FleetHostState::Online
                && h.mode == HostAccessMode::Control
        }) {
            return Err("host is unreachable or cannot be controlled".into());
        }
        let action = OnHost {
            node_id,
            id: id.into(),
            generation: request.generation,
            waiting: request.waiting,
        };
        let reply = fleet
            .execute(
                host.to_owned(),
                FleetOperation::DecisionOutside { action },
                crate::fleet_decisions::FLEET_WRITE_TIMEOUT,
            )
            .await?;
        if !reply.accepted {
            return Err(reply
                .message
                .unwrap_or_else(|| "host refused waiting status".into()));
        }
    }
    *state.home_sources.last_board.lock().await = None;
    Ok(())
}
