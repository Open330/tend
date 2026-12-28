//! Record outside work on the exact request visible to this operator.
use super::{home, person_sign, server::AppState};
use crate::collaboration::outside::{Change, OnHost};
use crate::fleet::{FleetHostState, FleetOperation, HostAccessMode};
use crate::home_board::triage::{Action, Batch, Receipt};
use crate::owner_attestation::person::PersonAction;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures::{stream, StreamExt};
use serde_json::{json, Value};

pub(super) async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(request): Json<Change>,
) -> Response {
    let Some((actor, decide_only)) = home::later_scope(&state, &headers, device.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let signer = person_sign::Signer::of(&state, &headers, device.as_deref());
    let set = set(
        &state,
        &actor,
        decide_only,
        device.is_some(),
        request,
        signer.as_ref(),
    );
    match set.await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => (StatusCode::CONFLICT, Json(json!({"error":error}))).into_response(),
    }
}

/// `device`: a paired device's change, resolved on the board that device is
/// shown (without external cards), like [`batch`]. The operator's resolves on
/// the default page, else on the expanded one ([`home::expanded_board`]).
/// `signer`: whom this dashboard's own route authenticated, to sign for a
/// card on another host.
pub(crate) async fn set(
    state: &AppState,
    profile: &str,
    decide_only: bool,
    device: bool,
    request: Change,
    signer: Option<&person_sign::Signer>,
) -> Result<(), String> {
    let board = if device {
        home::evaluate_snoozes(state, home::DEFAULT_LIMIT, profile).await;
        let (raw, _) = home::device_raw_board(state, home::DEFAULT_LIMIT, false).await;
        state
            .home_sources
            .device_view(raw, profile, decide_only, None)
            .await
    } else {
        let page = home::scoped_board(state, home::DEFAULT_LIMIT, profile, decide_only, None).await;
        let expanded = if question(&page, &request).is_some() {
            None
        } else {
            home::expanded_board(state, &page).await
        };
        match expanded {
            // Marks were evaluated on the default page: this only finds the card.
            Some(raw) => {
                state
                    .home_sources
                    .device_view(raw, profile, decide_only, None)
                    .await
            }
            None => page,
        }
    };
    let card = question(&board, &request)
        .ok_or("question changed or cannot be updated here; refresh Your turn")?;
    set_card(state, &board, card, request, signer).await?;
    state.home_sources.forget_boards().await;
    Ok(())
}

/// The question `request` names, at the generation it was shown.
fn question<'a>(board: &'a Value, request: &Change) -> Option<&'a Value> {
    ["needs_you", "waiting_on_you"]
        .into_iter()
        .flat_map(|lane| crate::home_board::cards(board, lane))
        .find(|card| {
            card["authority"].as_str() == Some(&request.authority)
                && card["entry"]["can_wait_outside"] == true
                && card["entry"]["generation"].as_u64() == Some(request.generation)
        })
}

async fn set_card(
    state: &AppState,
    board: &Value,
    card: &Value,
    request: Change,
    signer: Option<&person_sign::Signer>,
) -> Result<(), String> {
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
        let whole = PersonAction::Outside {
            request_id: id.into(),
            generation: request.generation,
            waiting: request.waiting.clone(),
        };
        let attempt = person_sign::send(state, host, Some(&node_id), &whole, signer).await;
        let untrusted = match attempt {
            person_sign::Attempt::Signed {
                attestation_id,
                sent,
            } => {
                let result = sent.and_then(|reply| accepted(*reply));
                if let (Some(attestation), Some(signer)) = (attestation_id, signer) {
                    audit_signed(state, host, &whole, signer, &attestation, &result).await;
                }
                return result;
            }
            person_sign::Attempt::Plain { untrusted } => untrusted,
        };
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
            .await
            .map_err(|error| person_sign::with_trust_hint(error, host, untrusted))?;
        accepted(reply)?;
    }
    Ok(())
}

/// One line for a signed change, in the shape of a Seen's. Only that there is
/// a note is said, not the note.
async fn audit_signed(
    state: &AppState,
    host: &str,
    action: &PersonAction,
    signer: &person_sign::Signer,
    attestation_id: &str,
    result: &Result<(), String>,
) {
    let (by, account) = signer.audited();
    let (generation, waiting) = match action {
        PersonAction::Outside {
            generation,
            waiting,
            ..
        } => (Some(*generation), waiting.is_some()),
        PersonAction::Seen { .. } => (None, false),
    };
    let (outcome, status) = match result {
        Ok(()) if waiting => ("waiting outside", StatusCode::NO_CONTENT),
        Ok(()) => ("brought back", StatusCode::NO_CONTENT),
        Err(error) => (error.as_str(), StatusCode::CONFLICT),
    };
    super::decisions::audit(
        state.decision_audit.as_ref(),
        json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": by, "account": account, "action": "outside", "id": action.request_id(),
            "host": host, "generation": generation, "waiting": waiting,
            "outcome": outcome, "status": status.as_u16(), "attestation_id": attestation_id,
        }),
    )
    .await;
}

fn accepted(reply: crate::fleet::FleetCommandResult) -> Result<(), String> {
    if reply.accepted {
        return Ok(());
    }
    Err(reply
        .message
        .unwrap_or_else(|| "host refused waiting status".into()))
}

pub(super) async fn batch_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(request): Json<Batch>,
) -> Response {
    let Some((actor, decide_only)) = home::later_scope(&state, &headers, device.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match batch(&state, &actor, decide_only, device.is_some(), request).await {
        Ok(receipts) => Json(receipts).into_response(),
        Err(error) => (StatusCode::CONFLICT, Json(json!({"error":error}))).into_response(),
    }
}

/// How many of the batch's cards are in Your turn on `board` as the operator
/// saw them: at their revision and, for a snooze, their project's.
fn as_shown(board: &Value, request: &Batch) -> usize {
    let shown: std::collections::HashMap<_, _> = crate::home_board::cards(board, "needs_you")
        .filter_map(|card| Some((card["authority"].as_str()?, card)))
        .collect();
    let snooze = matches!(request.action, Action::SnoozeProject);
    request
        .cards
        .iter()
        .filter(|target| {
            shown.get(target.authority.as_str()).is_some_and(|card| {
                card["later_revision"] == target.revision.as_str()
                    && (!snooze
                        || card["triage"]["project_revision"].as_str()
                            == target.project_revision.as_deref())
            })
        })
        .count()
}

/// `device`: a paired device's batch, checked against the board it was shown
/// (without external cards, so its project revisions are that board's). The
/// operator's is checked against the default page, or the expanded one
/// ([`home::expanded_board`]) when that holds more of the cards as shown: a
/// project revision covers the page it was read from, so all of a batch is
/// checked on one page, which is also a snooze's baseline.
pub(crate) async fn batch(
    state: &AppState,
    actor: &str,
    decide_only: bool,
    device: bool,
    request: Batch,
) -> Result<Vec<Receipt>, String> {
    use std::collections::{HashMap, HashSet};
    let mut seen = HashSet::new();
    if request.cards.is_empty()
        || request.cards.len() > 200
        || !request.cards.iter().all(|t| seen.insert(&t.authority))
    {
        return Err("select from 1 to 200 distinct cards".into());
    }
    let (raw, board) = if device {
        home::evaluate_snoozes(state, home::DEFAULT_LIMIT, actor).await;
        let (raw, _) = home::device_raw_board(state, home::DEFAULT_LIMIT, false).await;
        let board = state
            .home_sources
            .device_view(raw.clone(), actor, decide_only, None)
            .await;
        (raw, board)
    } else {
        let raw = home::board(state, home::DEFAULT_LIMIT).await;
        let board = state
            .home_sources
            .operator_board(raw.clone(), actor, decide_only, None)
            .await;
        let held = as_shown(&board, &request);
        let expanded = if held == request.cards.len() {
            None
        } else {
            home::expanded_board(state, &board).await
        };
        match expanded {
            Some(wide) => {
                // Marks were evaluated on the default page: this only finds the cards.
                let shown = state
                    .home_sources
                    .device_view(wide.clone(), actor, decide_only, None)
                    .await;
                if as_shown(&shown, &request) > held {
                    (wide, shown)
                } else {
                    (raw, board)
                }
            }
            None => (raw, board),
        }
    };
    let Action::Waiting(plan) = request.action else {
        // A snooze's baseline is the operator's board, whoever sets it:
        // every snooze is evaluated on that board, so a device's page, cut
        // or wording never seeds one.
        let baseline = if device {
            home::board(state, home::DEFAULT_LIMIT).await
        } else {
            raw
        };
        return state
            .home_sources
            .snooze(&board, actor, request.cards, &baseline, device)
            .await;
    };
    let eligible: HashMap<_, _> = crate::home_board::cards(&board, "needs_you")
        .filter_map(|card| Some((card["authority"].as_str()?, card)))
        .collect();
    let apply = |target: crate::home_board::triage::Target| {
        let card = eligible.get(target.authority.as_str()).copied();
        let waiting = Some(plan.clone());
        let board = &board;
        async move {
            let result = if card.is_none_or(|card| card["later_revision"] != target.revision) {
                Err("changed since shown".into())
            } else if let Some((card, generation)) = card
                .filter(|card| card["entry"]["can_wait_outside"] == true)
                .and_then(|c| Some((c, c["entry"]["generation"].as_u64()?)))
            {
                let change = Change {
                    authority: target.authority.clone(),
                    generation,
                    waiting,
                };
                // Several cards at once are never signed for.
                set_card(state, board, card, change, None).await
            } else {
                Err("this card cannot wait outside Tend; refresh Your turn".into())
            };
            Receipt {
                authority: target.authority,
                error: result.err(),
            }
        }
    };
    let receipts = stream::iter(request.cards.into_iter().map(apply))
        .buffered(8)
        .collect()
        .await;
    state.home_sources.forget_boards().await;
    Ok(receipts)
}
