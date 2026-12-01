//! Operator-authenticated Bulk Older across the controller's Fleet.

use std::{
    collections::{BTreeMap, HashSet},
    sync::LazyLock,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac as _};
use time::OffsetDateTime;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::collaboration::older::{
    Fence, HostReceipt, Kind, OnHost, Outcome, Receipt, Request, Selection, Status, Target,
};
use crate::fleet::{
    FleetHostSnapshot, FleetHostState, FleetOperation, HostAccessMode,
    FLEET_DECISION_OLDER_CAPABILITY,
};
use crate::fleet_decisions::{local_alias, FLEET_WRITE_TIMEOUT};

use super::{decisions, home, server::AppState};

/// A preview receipt authorizes only this profile, credential, scope and
/// exact list. It can be retried for the same items while it is valid.
#[derive(Clone, Copy)]
pub(crate) struct Operator<'a> {
    pub profile: &'a str,
    pub decide_only: bool,
    pub actor: &'a str,
    pub credential: &'a str,
    pub surface: &'a str,
}

static PREVIEW_KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut key = [0; 32];
    key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key
});

const PREVIEW_LIFETIME: i64 = 3600;

fn preview_mac(operator: &Operator<'_>, expires: i64, items: &[Target]) -> Hmac<sha2::Sha256> {
    let mut mac = Hmac::new_from_slice(&*PREVIEW_KEY).expect("valid HMAC key length");
    let material = (
        operator.profile,
        operator.decide_only,
        operator.credential,
        operator.surface,
        expires,
        items,
    );
    mac.update(&serde_json::to_vec(&material).expect("Older targets serialize"));
    mac
}

pub(super) fn sign(operator: &Operator<'_>, items: &[Target]) -> String {
    let expires = OffsetDateTime::now_utc().unix_timestamp() + PREVIEW_LIFETIME;
    let signature = URL_SAFE_NO_PAD.encode(
        preview_mac(operator, expires, items)
            .finalize()
            .into_bytes(),
    );
    format!("{expires}.{signature}")
}

fn validates(operator: &Operator<'_>, items: &[Target], confirmation: &str) -> bool {
    let Some((expires, signature)) = confirmation.split_once('.') else {
        return false;
    };
    let (Ok(expires), Ok(signature)) = (expires.parse::<i64>(), URL_SAFE_NO_PAD.decode(signature))
    else {
        return false;
    };
    expires > OffsetDateTime::now_utc().unix_timestamp()
        && preview_mac(operator, expires, items)
            .verify_slice(&signature)
            .is_ok()
}

pub(super) async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    device: Option<axum::Extension<super::devices::DeviceAuth>>,
    Json(request): Json<Request>,
) -> Response {
    let Some((profile, decide_only)) = home::later_scope(&state, &headers, device.as_deref())
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (actor, credential) = decisions::operator_identity(&state, &headers, device.as_deref());
    let operator = Operator {
        profile: &profile,
        decide_only,
        actor: &actor,
        credential: &credential.to_string(),
        surface: if device.is_some() { "ios" } else { "web" },
    };
    match run(&state, &operator, request).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response(),
    }
}

pub(crate) async fn run(
    state: &AppState,
    operator: &Operator<'_>,
    request: Request,
) -> Result<Outcome, String> {
    let hosts = match &state.fleet {
        Some(fleet) => fleet.store.snapshot_selected(None).await.hosts,
        None => Vec::new(),
    };
    let local = local_alias(&hosts);
    let (confirm, groups) = match request {
        Request::Preview { selection } => {
            let board =
                home::scoped_board(state, 100, operator.profile, operator.decide_only).await;
            (false, preview_groups(&board, selection, &local))
        }
        Request::Confirm {
            items,
            confirmation,
        } => {
            if !validates(operator, &items, &confirmation) {
                return Err(
                    "This Older preview is invalid or expired. Preview the items again.".into(),
                );
            }
            let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
            let mut seen = HashSet::new();
            for target in items {
                let host = if target.host == "this host" {
                    local.clone()
                } else {
                    target.host
                };
                if !seen.insert((host.clone(), target.item.id.clone())) {
                    return Err("each question may be listed once per host".into());
                }
                groups.entry(host).or_default().push(target.item);
            }
            (true, groups)
        }
    };
    let replies = futures::future::join_all(groups.into_iter().map(|(alias, items)| {
        let host = hosts.iter().find(|host| host.alias == alias);
        let is_local = alias == local;
        async move {
            let action = OnHost {
                items,
                confirm,
                actor: operator.actor.into(),
                surface: operator.surface.into(),
            };
            let items = on_host(state, is_local, host, action).await;
            HostReceipt { host: alias, items }
        }
    }))
    .await;
    let mut outcome = Outcome::new(replies);
    if confirm {
        decisions::audit(state.decision_audit.as_ref(), json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": operator.actor, "action": "close_older", "surface": operator.surface, "outcome": outcome,
        })).await;
    } else {
        outcome.confirmation = Some(sign(operator, &outcome.eligible()));
    }
    Ok(outcome)
}

fn preview_groups(
    board: &Value,
    selection: Option<Vec<Selection>>,
    local: &str,
) -> BTreeMap<String, Vec<Fence>> {
    let selected = selection.map(|items| {
        items
            .into_iter()
            .map(|item| {
                let host = if item.host == "this host" {
                    local.into()
                } else {
                    item.host
                };
                (host, item.id)
            })
            .collect::<HashSet<_>>()
    });
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for card in crate::home_board::cards(board, "needs_you")
        .chain(crate::home_board::cards(board, "fyi"))
        .filter(|card| card["older"] == true)
    {
        let entry = &card["entry"];
        let kind = match entry["kind"].as_str() {
            Some("review") => Kind::Result,
            _ if entry["attention"] == "fyi" => Kind::Fyi,
            _ if entry["action"] == "approval" => Kind::Approval,
            _ => Kind::Question,
        };
        let Some(id) = entry[if kind == Kind::Result {
            "id"
        } else {
            "request_id"
        }]
        .as_str() else {
            continue;
        };
        let Some(generation) = card["entry"]["generation"].as_u64() else {
            continue;
        };
        let host = card["host"]
            .as_str()
            .filter(|host| !host.is_empty())
            .unwrap_or(local);
        if selected
            .as_ref()
            .is_none_or(|set| set.contains(&(host.into(), id.into())))
        {
            groups.entry(host.to_owned()).or_default().push(Fence {
                id: id.into(),
                kind,
                generation,
            });
        }
    }
    groups
}

async fn on_host(
    state: &AppState,
    local: bool,
    host: Option<&FleetHostSnapshot>,
    action: OnHost,
) -> Vec<Receipt> {
    let failure = |reason: &str, unconfirmed: bool| {
        action
            .items
            .iter()
            .cloned()
            .map(|item| {
                let mut receipt = Receipt::kept(item, reason);
                if unconfirmed {
                    receipt.status = Status::Unconfirmed;
                }
                receipt
            })
            .collect()
    };
    if local {
        return match crate::collaboration::older::on_host(
            &state.collaboration,
            &state.store,
            &state.reviews,
            action.clone(),
        )
        .await
        {
            Ok(receipts) => receipts,
            Err(error) => failure(&error, false),
        };
    }
    let Some((fleet, host)) = state.fleet.as_ref().zip(host) else {
        return failure("host no longer configured", false);
    };
    if host.state != FleetHostState::Online {
        return failure("host is unreachable", false);
    }
    if host.mode != HostAccessMode::Control
        || !host
            .capabilities
            .iter()
            .any(|cap| cap == FLEET_DECISION_OLDER_CAPABILITY)
    {
        return failure("host does not allow Bulk Older over Fleet", false);
    }
    match fleet
        .execute(
            host.alias.clone(),
            FleetOperation::DecisionOlder {
                action: action.clone(),
            },
            FLEET_WRITE_TIMEOUT,
        )
        .await
    {
        Ok(result) if result.accepted => result
            .decision_older
            .filter(|receipts| exact_receipts(&action, receipts))
            .map_or_else(
                || {
                    failure(
                        "host did not account for the listed questions",
                        action.confirm,
                    )
                },
                <[_]>::into_vec,
            ),
        Ok(_) => failure("host refused the request", false),
        Err(error) => failure(&error, action.confirm),
    }
}

fn exact_receipts(action: &OnHost, receipts: &[Receipt]) -> bool {
    if receipts.len() != action.items.len() {
        return false;
    }
    receipts.iter().zip(&action.items).all(|(receipt, item)| {
        receipt.item == *item
            && match receipt.status {
                Status::Eligible => !action.confirm && receipt.title.is_some(),
                Status::Removed => action.confirm,
                Status::Kept => true,
                Status::Unconfirmed => false,
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_preview_is_bound_to_its_exact_operator_and_scope() {
        let operator = Operator {
            profile: "owner",
            decide_only: false,
            actor: "web:owner",
            credential: "signed-in-account",
            surface: "web",
        };
        let items = vec![Target {
            host: "local".into(),
            item: Fence {
                id: "rv_result".into(),
                kind: Kind::Result,
                generation: 4,
            },
        }];
        let confirmation = sign(&operator, &items);
        assert!(validates(&operator, &items, &confirmation));
        assert!(!validates(&operator, &[], &confirmation));
        for other in [
            Operator {
                profile: "other",
                ..operator
            },
            Operator {
                decide_only: true,
                ..operator
            },
            Operator {
                credential: "paired-device",
                ..operator
            },
            Operator {
                surface: "mac",
                ..operator
            },
        ] {
            assert!(!validates(&other, &items, &confirmation));
        }
    }
}
