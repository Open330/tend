//! Owner recovery of one expired, unsent text assignment. A renewal never
//! reuses a decision, even after another assignment on the same successor.
use super::{
    assignment_request, is_local, now_unix, store::Store, Engagement, Relay, Row, SendFailure,
    State, CARD_CLOSED_WITH_ENGAGEMENT, ENGAGEMENT_CLOSED,
};
use crate::dashboard::{
    external::routes::{audit, created_by},
    server::AppState,
};
use axum::{
    extract::{Path, State as App},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde_json::{json, Value};

fn terms(relay: &Relay, row: &Row) -> Option<Engagement> {
    if row.request_id.is_some()
        || !row.payload.text_only()
        || !matches!(
            (row.state, row.note.as_deref()),
            (State::Expired, Some(CARD_CLOSED_WITH_ENGAGEMENT))
                | (State::Refused, Some(ENGAGEMENT_CLOSED))
        )
    {
        return None;
    }
    let (next, _) = relay.external.renewal_terms(&row.engagement_id)?;
    (next.participant_id == row.participant_id
        && next.workspace_id == row.workspace_id
        && next.work_id == row.work_id
        && is_local(&next.host_node, relay.local_node.as_deref()))
    .then_some(next)
}

// Caller dispatch ids are UUIDs. This reserved key lasts across restarts.
fn key(row: &Row) -> String {
    format!("renew:{}", row.id)
}

/// The row `row` was renewed as, if it was. It may have gone out since.
pub(super) fn successor(store: &Store, row: &Row) -> std::io::Result<Option<Row>> {
    store.by_dispatch(&row.participant_id, &key(row))
}

pub(super) fn eligible(relay: &Relay, row: &Row) -> bool {
    terms(relay, row).is_some() && matches!(successor(&relay.store, row), Ok(None))
}

type Failure = (StatusCode, Json<Value>);

fn conflict(message: impl ToString) -> Failure {
    (
        StatusCode::CONFLICT,
        Json(json!({"error":message.to_string()})),
    )
}

fn unavailable(error: std::io::Error) -> Failure {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error":error.to_string()})),
    )
}

pub(super) async fn renew(
    App(state): App<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, Failure> {
    let relay = Relay::from_state(&state);
    let old = relay.store.get(&id).map_err(unavailable)?.ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"no such outbound assignment"})),
        )
    })?;
    let denied = || {
        conflict("only expired, unsent text assignments on a non-revoked local engagement can be renewed")
    };
    let next = terms(&relay, &old).ok_or_else(denied)?;
    if let Some(existing) = successor(&relay.store, &old).map_err(unavailable)? {
        return Ok(Json(super::receipt(&existing, "already renewed")));
    }
    if relay.open_assignments(&next.id).await.map_err(conflict)?
        >= usize::try_from(next.max_concurrent).unwrap_or(0)
    {
        return Err(conflict(
            "the renewed engagement has reached its open assignment limit",
        ));
    }
    if relay
        .committed_dispatch(&old)
        .await
        .map_err(SendFailure::into_message)
        .map_err(conflict)?
        .is_some()
    {
        return Err(conflict(
            "the original assignment already reached the mailbox",
        ));
    }
    // Preflight the exact successor card before granting anything. Bypass
    // propose's standing-text and identical-text shortcuts deliberately.
    old.payload.validate(next.input_level).map_err(conflict)?;
    old.payload.sendable().map_err(conflict)?;
    let (proposer, _, _) = assignment_request(&old)
        .map_err(SendFailure::into_message)
        .map_err(conflict)?;
    let reason = "renewing an expired assignment requires a new decision";
    let now = now_unix();
    let mut row = Row {
        id: format!("xo_{}", uuid::Uuid::new_v4().simple()),
        engagement_id: next.id.clone(),
        dispatch_id: Some(key(&old)),
        state: State::AwaitingApproval,
        created_at: now,
        updated_at: now,
        request_id: None,
        approval_request_id: None,
        note: None,
        approval_reason: Some(reason.to_owned()),
        card_body: None,
        ..old.clone()
    };
    let card = Relay::card(&row, &next, &proposer, reason).map_err(conflict)?;
    relay.check_card_fits(&card.body).map_err(conflict)?;
    row.card_body = Some(card.body);

    let by = created_by(&state, &headers);
    let (opened, fresh) = relay
        .external
        .renew_engagement(&old.engagement_id, &by)
        .map_err(unavailable)?
        .ok_or_else(denied)?;
    if fresh {
        audit(&state, json!({
            "by": by, "action": "external_engagement_renewed", "previous": old.engagement_id,
            "id": opened.id, "participant": opened.participant_id, "host_node": opened.host_node,
            "workspace": opened.workspace_id, "work": opened.work_id,
            "input_level": opened.input_level.as_str(), "expires_at": opened.expires_at, "status": 200,
        })).await;
    }
    let (stored, inserted) = relay.store.insert_deduped(&row).map_err(unavailable)?;
    relay
        .route(&stored, inserted, &by)
        .await
        .map(Json)
        .map_err(conflict)
}
