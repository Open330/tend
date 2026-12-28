//! Operator-authenticated Bulk Older across the controller's Fleet.

use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, LazyLock},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac as _};
use time::OffsetDateTime;
use tokio::sync::Mutex;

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
// The surface a paired device's Older is recorded under.
use crate::collaboration_audit::DEVICE_SURFACE;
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

impl Operator<'_> {
    /// A paired device (the route marks it with the `ios` surface).
    fn device(&self) -> bool {
        self.surface == DEVICE_SURFACE
    }
}

static PREVIEW_KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut key = [0; 32];
    key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key
});

const PREVIEW_LIFETIME: i64 = 3600;

// The signature expires with the process key or its timestamp. Keep the owner's
// receipts for that same window, serializing retries only for the same host/batch.
type HostReceipts = Arc<Mutex<Vec<Receipt>>>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
struct PreviewId {
    expires: i64,
    nonce: uuid::Uuid,
}

#[derive(Default)]
pub(super) struct ConfirmationReceipts {
    hosts: Mutex<BTreeMap<(PreviewId, String), HostReceipts>>,
}

impl ConfirmationReceipts {
    async fn for_host(&self, preview: PreviewId, host: &str) -> HostReceipts {
        let mut hosts = self.hosts.lock().await;
        let now = OffsetDateTime::now_utc().unix_timestamp();
        while hosts
            .first_key_value()
            .is_some_and(|((id, _), _)| id.expires <= now)
        {
            hosts.pop_first();
        }
        hosts.entry((preview, host.into())).or_default().clone()
    }
}

fn preview_mac(operator: &Operator<'_>, id: PreviewId, items: &[Target]) -> Hmac<sha2::Sha256> {
    let mut mac = Hmac::new_from_slice(&*PREVIEW_KEY).expect("valid HMAC key length");
    let material = (
        operator.profile,
        operator.decide_only,
        operator.credential,
        operator.surface,
        id,
        items,
    );
    mac.update(&serde_json::to_vec(&material).expect("Older targets serialize"));
    mac
}

fn sign(operator: &Operator<'_>, items: &[Target]) -> String {
    let id = PreviewId {
        expires: OffsetDateTime::now_utc().unix_timestamp() + PREVIEW_LIFETIME,
        nonce: uuid::Uuid::new_v4(),
    };
    let signature =
        URL_SAFE_NO_PAD.encode(preview_mac(operator, id, items).finalize().into_bytes());
    format!("{}.{}.{signature}", id.expires, id.nonce)
}

fn verify(operator: &Operator<'_>, items: &[Target], confirmation: &str) -> Option<PreviewId> {
    let (expires, rest) = confirmation.split_once('.')?;
    let (nonce, signature) = rest.split_once('.')?;
    let id = PreviewId {
        expires: expires.parse().ok()?,
        nonce: nonce.parse().ok()?,
    };
    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    (id.expires > OffsetDateTime::now_utc().unix_timestamp()
        && preview_mac(operator, id, items)
            .verify_slice(&signature)
            .is_ok())
    .then_some(id)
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
        surface: if device.is_some() {
            DEVICE_SURFACE
        } else {
            "web"
        },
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
    if let Request::Suggest { selection } = request {
        if selection.len() < 5 || state.home_sources.suggested_older(operator.profile).await {
            return Ok(Outcome::new(Vec::new()));
        }
        let preview = run_with_board(
            state,
            operator,
            Request::Preview {
                selection: Some(selection),
            },
            None,
            None,
        )
        .await?;
        if preview.eligible().len() >= 5
            && state
                .home_sources
                .claim_older_suggestion(operator.profile)
                .await?
        {
            return Ok(preview);
        }
        return Ok(Outcome::new(Vec::new()));
    }
    if let Request::PreviewStale { cards } = request {
        if cards.is_empty() || cards.len() > 200 {
            return Err("Select from 1 to 200 Stale cards to preview.".into());
        }
        let (board, selection) =
            resolve(state, operator, |board| stale_selection(board, &cards)).await?;
        return run_with_board(
            state,
            operator,
            Request::Preview {
                selection: Some(selection),
            },
            Some(&board),
            None,
        )
        .await;
    }
    run_with_board(state, operator, request, None, None).await
}

/// The Your turn board an Older preview picks from: a paired device's own
/// (without external cards, which it can never preview, see or close; the
/// signed preview then covers only what it showed), else the operator's.
async fn turn_board(state: &AppState, operator: &Operator<'_>) -> Value {
    if operator.device() {
        home::evaluate_snoozes(state, 100, operator.profile).await;
        let (raw, _) = home::device_raw_board(state, 100, false).await;
        state
            .home_sources
            .device_view(raw, operator.profile, operator.decide_only, None)
            .await
    } else {
        home::scoped_board(state, 100, operator.profile, operator.decide_only, None).await
    }
}

/// What `pick` finds on [`turn_board`], with the board it was found on. When
/// the operator's page lacks a card the request names, the whole request is
/// picked again from one larger read, made only if that page was cut
/// ([`home::expanded_board`]). A paired device's stays on its own page.
async fn resolve<T>(
    state: &AppState,
    operator: &Operator<'_>,
    pick: impl Fn(&Value) -> Result<T, String>,
) -> Result<(Value, T), String> {
    let page = turn_board(state, operator).await;
    let refused = match pick(&page) {
        Ok(picked) => return Ok((page, picked)),
        Err(refused) => refused,
    };
    if operator.device() {
        return Err(refused);
    }
    let Some(raw) = home::expanded_board(state, &page).await else {
        return Err(refused);
    };
    // Marks were evaluated on the default page: this only finds the cards.
    let board = state
        .home_sources
        .device_view(raw, operator.profile, operator.decide_only, None)
        .await;
    let picked = pick(&board)?;
    Ok((board, picked))
}

fn stale_selection(
    board: &Value,
    targets: &[crate::home_board::triage::Target],
) -> Result<Vec<Selection>, String> {
    let eligible: std::collections::HashMap<_, _> = crate::home_board::cards(board, "needs_you")
        .filter(|card| card["stale_close"] == true)
        .filter_map(|card| Some((card["authority"].as_str()?, card)))
        .collect();
    let mut seen = HashSet::new();
    targets
        .iter()
        .map(|target| {
            let card = eligible
                .get(target.authority.as_str())
                .filter(|card| {
                    card["later_revision"] == target.revision && seen.insert(&target.authority)
                })
                .ok_or("The Stale selection changed or cannot be closed. Refresh Your turn.")?;
            let entry = &card["entry"];
            let id = entry[if entry["kind"] == "review" {
                "id"
            } else {
                "request_id"
            }]
            .as_str()
            .ok_or("Missing decision ID")?;
            let host = card["host"].as_str().ok_or("Missing decision host")?;
            Ok(Selection {
                host: host.into(),
                id: id.into(),
            })
        })
        .collect()
}

/// Count safe items from the same board sample and signing budget as Review.
pub(crate) async fn why(state: &AppState, aliases: Option<&[String]>) -> Result<Value, String> {
    let operator = Operator {
        profile: "owner",
        decide_only: false,
        actor: "owner",
        credential: "local_socket",
        surface: "cli",
    };
    let board = state
        .home_sources
        .preview_turn(home::shared_board(state, 100).await, operator.profile)
        .await;
    let preview = run_with_board(
        state,
        &operator,
        Request::Preview { selection: None },
        Some(&board),
        aliases,
    )
    .await?;
    Ok(crate::home_board::queue_counts(
        &board,
        aliases,
        preview.eligible().len(),
        OffsetDateTime::now_utc(),
    ))
}

async fn run_with_board(
    state: &AppState,
    operator: &Operator<'_>,
    request: Request,
    board: Option<&Value>,
    aliases: Option<&[String]>,
) -> Result<Outcome, String> {
    let hosts = match &state.fleet {
        Some(fleet) => fleet.store.snapshot_selected(None).await.hosts,
        None => Vec::new(),
    };
    let local = local_alias(&hosts);
    let (confirmation, groups) = match request {
        Request::Suggest { .. } | Request::PreviewStale { .. } => unreachable!("handled by run"),
        Request::Preview { selection } => {
            let pick = |board: &Value| preview_groups(board, selection.as_deref(), &local);
            let picked = match board {
                Some(board) => pick(board)?,
                None => resolve(state, operator, pick).await?.1,
            };
            let groups = picked
                .into_iter()
                .filter(|(host, _)| aliases.is_none_or(|selected| selected.contains(host)))
                .map(|(alias, items)| {
                    let node = hosts
                        .iter()
                        .find(|h| h.alias == alias)
                        .and_then(|h| h.node_id.clone());
                    ((alias, node), items)
                })
                .collect();
            (None, groups)
        }
        Request::Confirm {
            items,
            confirmation,
        } => {
            let preview = verify(operator, &items, &confirmation)
                .ok_or("This Older preview is invalid or expired. Preview the items again.")?;
            let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
            let mut seen = HashSet::new();
            for target in items {
                if !seen.insert((target.host.clone(), target.item.id.clone())) {
                    return Err("each question may be listed once per host".into());
                }
                groups
                    .entry((target.host, target.node_id))
                    .or_default()
                    .push(target.item);
            }
            (Some(preview), groups)
        }
    };
    let replies = futures::future::join_all(groups.into_iter().map(|((alias, node_id), items)| {
        let host = hosts.iter().find(|host| host.alias == alias);
        let is_local = alias == local;
        async move {
            let action = OnHost {
                node_id: node_id.clone(),
                items,
                confirm: confirmation.is_some(),
                actor: operator.actor.into(),
                surface: operator.surface.into(),
            };
            let items = match confirmation {
                Some(preview) => {
                    let cache = state.older_receipts.for_host(preview, &alias).await;
                    confirm_on_host(state, is_local, host, action, &cache).await
                }
                None => on_host(state, is_local, host, action).await,
            };
            HostReceipt {
                host: alias,
                node_id,
                items,
            }
        }
    }))
    .await;
    let mut outcome = Outcome::new(replies);
    if confirmation.is_some() {
        state.home_sources.forget_boards().await;
        decisions::audit(state.decision_audit.as_ref(), json!({
            "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
            "by": operator.actor, "action": "close_older", "surface": operator.surface, "outcome": outcome,
        })).await;
    } else {
        sign_preview(operator, &mut outcome);
    }
    Ok(outcome)
}

fn sign_preview(operator: &Operator<'_>, outcome: &mut Outcome) {
    use super::server::CONTROL_BODY_LIMIT_BYTES;

    // Include the signature and request envelope in the same body limit
    // enforced by the confirmation endpoint.
    let envelope = serde_json::to_vec(&Request::Confirm {
        items: Vec::new(),
        confirmation: sign(operator, &[]),
    })
    .expect("Older confirmation serializes");
    let mut remaining = CONTROL_BODY_LIMIT_BYTES - envelope.len();
    let eligible = outcome.eligible();
    let mut signed = Vec::new();
    for (receipt, target) in outcome
        .hosts
        .iter_mut()
        .flat_map(|host| host.items.iter_mut())
        .filter(|receipt| receipt.status == Status::Eligible)
        .zip(eligible)
    {
        let body = serde_json::to_string(&target).expect("Older target serializes");
        // Allow a comma and clients that escape slashes or Unicode.
        let bytes = 1 + body
            .chars()
            .map(|ch| match ch {
                '/' => 2,
                ascii if ascii.is_ascii() => 1,
                other => 6 * other.len_utf16(),
            })
            .sum::<usize>();
        if bytes <= remaining {
            remaining -= bytes;
            signed.push(target);
        } else {
            receipt.status = Status::Kept;
            receipt.reason =
                Some("This batch is full. Preview the remaining items afterward.".into());
            outcome.kept += 1;
        }
    }
    outcome.confirmation = Some(sign(operator, &signed));
}

fn preview_groups(
    board: &Value,
    selection: Option<&[Selection]>,
    local: &str,
) -> Result<BTreeMap<String, Vec<Fence>>, String> {
    let selected = selection.map(|items| {
        items
            .iter()
            .map(|item| {
                let host = if item.host == "this host" {
                    local.to_owned()
                } else {
                    item.host.clone()
                };
                (host, item.id.clone())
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
    if let Some(selected) = selected {
        let found: usize = groups.values().map(Vec::len).sum();
        if found != selected.len() {
            return Err(
                "The Older selection changed or could not be verified. Refresh and preview again."
                    .into(),
            );
        }
    }
    Ok(groups)
}

async fn confirm_on_host(
    state: &AppState,
    local: bool,
    host: Option<&FleetHostSnapshot>,
    mut action: OnHost,
    cache: &Mutex<Vec<Receipt>>,
) -> Vec<Receipt> {
    let mut prior = cache.lock().await;
    if prior.is_empty() {
        *prior = on_host(state, local, host, action).await;
    } else {
        action.items = prior
            .iter()
            .filter(|r| r.status == Status::Unconfirmed)
            .map(|r| r.item.clone())
            .collect();
        if !action.items.is_empty() {
            let replies = on_host(state, local, host, action).await;
            for (slot, receipt) in prior
                .iter_mut()
                .filter(|r| r.status == Status::Unconfirmed)
                .zip(replies)
            {
                *slot = receipt;
            }
        }
    }
    prior.clone()
}

pub(super) async fn on_host(
    state: &AppState,
    local: bool,
    host: Option<&FleetHostSnapshot>,
    action: OnHost,
) -> Vec<Receipt> {
    let failure = |reason: &str| {
        action
            .items
            .iter()
            .cloned()
            .map(|item| Receipt::unavailable(item, reason, action.confirm))
            .collect()
    };
    // Only the in-process, standalone dashboard can act without a Fleet node.
    if let Some(host) = host {
        let current = host.node_id.as_ref().map(crate::NodeId::as_str);
        if let Err(reason) = action.verify_fleet_node(current) {
            return failure(reason);
        }
    } else if state.fleet.is_some() || action.node_id.is_some() {
        return failure("host no longer configured");
    }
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
            Err(error) => failure(&error),
        };
    }
    let Some((fleet, host)) = state.fleet.as_ref().zip(host) else {
        return failure("host no longer configured");
    };
    if host.state != FleetHostState::Online {
        return failure("host is unreachable");
    }
    if host.mode != HostAccessMode::Control
        || !host
            .capabilities
            .iter()
            .any(|cap| cap == FLEET_DECISION_OLDER_CAPABILITY)
    {
        return failure("host does not allow Bulk Older over Fleet");
    }
    // A host that does not classify its own text for a paired device
    // (`fleet_decision_external_filter_v1`) gives such a preview only
    // generic titles: it would send a stored wake summary as it is.
    let generic_titles = action.surface == DEVICE_SURFACE && !decisions::filters_external(host);
    let receipts = match fleet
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
                || failure("host did not account for the listed questions"),
                <[_]>::into_vec,
            ),
        Ok(_) => failure("host refused the request"),
        Err(error) => failure(&error),
    };
    if generic_titles {
        generic_receipt_titles(receipts)
    } else {
        receipts
    }
}

/// `receipts` with each title generic: a result's
/// ([`crate::review::GENERIC_SUMMARY`]) or a question's
/// ([`crate::collaboration::older::GENERIC_QUESTION_TITLE`]).
fn generic_receipt_titles(mut receipts: Vec<Receipt>) -> Vec<Receipt> {
    for receipt in &mut receipts {
        if let Some(title) = receipt.title.as_mut() {
            title.clear();
            title.push_str(if receipt.item.kind == Kind::Result {
                crate::review::GENERIC_SUMMARY
            } else {
                crate::collaboration::older::GENERIC_QUESTION_TITLE
            });
        }
    }
    receipts
}

fn exact_receipts(action: &OnHost, receipts: &[Receipt]) -> bool {
    if receipts.len() != action.items.len() {
        return false;
    }
    receipts.iter().zip(&action.items).all(|(receipt, item)| {
        receipt.item == *item
            && match receipt.status {
                Status::Eligible => !action.confirm && receipt.title.is_some(),
                Status::Removed | Status::Unconfirmed => action.confirm,
                Status::Kept => true,
            }
    })
}

#[cfg(test)]
mod expanded_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_preview_requires_the_exact_visible_revision() {
        let mut board = json!({ "lanes": { "needs_you": { "groups": [{ "items": [{
            "authority": "authority", "later_revision": "shown", "stale_close": true, "host": "local",
            "entry": { "kind": "review", "id": "rv_1", "generation": 7 }
        }] }] } } });
        let target = crate::home_board::triage::Target {
            authority: "authority".into(),
            revision: "shown".into(),
            project_revision: None,
        };
        let targets = [target];
        let selected = stale_selection(&board, &targets).unwrap();
        assert_eq!(selected[0].id, "rv_1");
        board["lanes"]["needs_you"]["groups"][0]["items"][0]["later_revision"] = json!("changed");
        assert!(stale_selection(&board, &targets).is_err());
    }

    #[test]
    fn older_preview_accounts_for_every_explicit_selection() {
        let board = json!({"lanes": {"needs_you": {"groups": [{"items": [{
            "older": true, "host": "here",
            "entry": {"kind": "human_request", "request_id": "rq_local", "generation": 7}
        }]}]}}});
        let present = Selection {
            host: "this host".into(),
            id: "rq_local".into(),
        };
        let missing = Selection {
            host: "offline".into(),
            id: "rq_unavailable".into(),
        };
        let selection = [present, missing];
        let preview = preview_groups(&board, Some(&selection[..1]), "here").unwrap();
        assert_eq!(preview["here"].len(), 1);
        assert!(preview_groups(&board, Some(&selection), "here").is_err());
    }

    #[test]
    fn a_large_older_preview_signs_only_a_confirmable_batch() {
        let operator = Operator {
            profile: "owner",
            decide_only: false,
            actor: "web:owner",
            credential: "signed-in-account",
            surface: "web",
        };
        let hosts = (0..8)
            .map(|host_index| HostReceipt {
                host: format!("fixture-호스트-{host_index:02}"),
                node_id: Some(crate::NodeId::generate()),
                items: (0..100)
                    .map(|item_index| Receipt {
                        item: Fence {
                            id: format!("fixture-question-with-a-long-id-{item_index:04}"),
                            kind: Kind::Question,
                            generation: 7,
                        },
                        status: Status::Eligible,
                        title: Some("Older question".into()),
                        reason: None,
                    })
                    .collect(),
            })
            .collect();
        let mut outcome = Outcome::new(hosts);
        sign_preview(&operator, &mut outcome);
        let items = outcome.eligible();
        let confirmation = outcome.confirmation.unwrap();
        assert!(outcome.kept > 0);
        assert_eq!(items.len() + outcome.kept, 800);
        assert!(verify(&operator, &items, &confirmation).is_some());
        let request = Request::Confirm {
            items,
            confirmation,
        };
        let body = serde_json::to_string(&request).unwrap();
        let escaped = body.replace("호스트", "\\ud638\\uc2a4\\ud2b8");
        assert!(escaped.len() <= super::super::server::CONTROL_BODY_LIMIT_BYTES);
    }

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
            node_id: Some(crate::NodeId::generate()),
            item: Fence {
                id: "rv_result".into(),
                kind: Kind::Result,
                generation: 4,
            },
        }];
        let confirmation = sign(&operator, &items);
        assert!(verify(&operator, &items, &confirmation).is_some());
        assert!(verify(&operator, &[], &confirmation).is_none());
        assert_ne!(sign(&operator, &items), confirmation);
        let mut changed = items.clone();
        for node in [None, Some(crate::NodeId::generate())] {
            changed[0].node_id = node;
            assert!(verify(&operator, &changed, &confirmation).is_none());
        }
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
            assert!(verify(&other, &items, &confirmation).is_none());
        }
    }
}
