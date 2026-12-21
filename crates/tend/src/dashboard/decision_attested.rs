//! A paired device's approval decision on a card held by another Fleet
//! host: signed by this dashboard as the device's Fleet hub, verified and
//! recorded by that host's daemon (`docs/design/paired-device-provenance.md`,
//! remote approvals).
//!
//! Only an explicit decision (`approval: approved|declined`) from a device
//! holding `operate` takes this path, and only to a control host whose relay
//! verifies attestations and trusts this hub. Anything else keeps the
//! refusal it had, with what would make it work.

use super::{console_route, device_unknown_message, failure, AppState, Submission};
use crate::collaboration::ApprovalDecision;
use crate::dashboard::decision_submit;
use crate::dashboard::devices::{Device, DeviceAuth, Scope};
use crate::fleet::{FleetHostSnapshot, FleetOperation, HostAccessMode, NodeId};
use crate::owner_attestation as oa;
use axum::http::StatusCode;
use serde_json::{json, Value};

/// Why an explicit approval cannot go to `alias` from this caller, or
/// `None` when it can (the host is found and attested approvals apply).
fn refusal(
    state: &AppState,
    host: &FleetHostSnapshot,
    device: Option<&DeviceAuth>,
    hub: Option<&NodeId>,
) -> Option<(StatusCode, Value)> {
    let alias = &host.alias;
    let Some(device) = device else {
        return Some(failure(
            StatusCode::BAD_REQUEST,
            format!("record this approval on the request's host ({alias})"),
        ));
    };
    if device.scope != Scope::Operate {
        return Some(failure(
            StatusCode::FORBIDDEN,
            format!(
                "approving on another host needs a device with operate access; open the dashboard on {alias}"
            ),
        ));
    }
    if host.mode != HostAccessMode::Control {
        return Some(failure(
            StatusCode::FORBIDDEN,
            format!("{alias} is observe-only; answer it there, or set mode = \"control\""),
        ));
    }
    if host.node_id.is_none()
        || !host
            .capabilities
            .iter()
            .any(|capability| capability == oa::FLEET_APPROVAL_CAPABILITY)
    {
        return Some(failure(
            StatusCode::CONFLICT,
            format!(
                "{alias} cannot take an approval from this dashboard; upgrade tend on {alias}, or open its dashboard"
            ),
        ));
    }
    if state.owner_trust.is_none() || hub.is_none() {
        return Some(failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "this dashboard has no Fleet hub key; approve on the request's host",
        ));
    }
    None
}

fn trusts(host: &FleetHostSnapshot, hub: &NodeId) -> bool {
    host.trusted_hubs.contains(hub)
}

/// Record `decision` on approval card `id` held by `alias`, as the paired
/// device's own verified decision. `note` is the reply body as the person
/// gave it (already normalized); `generation` and `submission` are
/// required.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) async fn approve_remote(
    state: &AppState,
    hosts: &[FleetHostSnapshot],
    alias: &str,
    id: &str,
    decision: ApprovalDecision,
    note: &str,
    generation: Option<u64>,
    mine: Option<&Submission>,
    device: Option<&DeviceAuth>,
) -> (StatusCode, Value) {
    let Some(fleet) = &state.fleet else {
        return failure(StatusCode::NOT_FOUND, "Fleet is not enabled here");
    };
    let Some(host) = hosts.iter().find(|host| host.alias == alias && !host.local) else {
        return failure(StatusCode::NOT_FOUND, format!("no Fleet host {alias}"));
    };
    let paths = state.owner_trust.as_deref();
    let hub = paths.and_then(|paths| crate::fleet::load_or_create_node_id(&paths.node_id).ok());
    if let Some(refused) = refusal(state, host, device, hub.as_ref()) {
        return refused;
    }
    let (Some(device), Some(paths), Some(hub), Some(audience)) =
        (device, paths, hub, host.node_id.clone())
    else {
        unreachable!("refusal() checked the device, hub and node");
    };
    let (Some(generation), Some(mine)) = (generation, mine) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "an approval on another host needs the card's generation and a submission key",
        );
    };
    // The host's trust list may be newer than its last snapshot here.
    let mut host = host.clone();
    if !trusts(&host, &hub) {
        let _ = fleet
            .execute_on_node(
                alias.to_owned(),
                audience.clone(),
                FleetOperation::Refresh,
                super::FLEET_WRITE_TIMEOUT,
            )
            .await;
        if let Some(now) = fleet
            .store
            .snapshot_selected(None)
            .await
            .hosts
            .into_iter()
            .find(|now| now.alias == alias && now.node_id.as_ref() == Some(&audience))
        {
            host = now;
        }
    }
    if !trusts(&host, &hub) {
        return failure(
            StatusCode::CONFLICT,
            format!(
                "{alias} does not trust this dashboard as your Fleet hub; run `tend fleet hub-key` here, then `tend fleet trust-hub add …` on {alias}"
            ),
        );
    }
    let Ok(key) = oa::HubKey::load_or_create(paths) else {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "this dashboard's Fleet hub key is unavailable; approve on the request's host",
        );
    };
    let input = oa::ApprovalInput {
        request_id: id.to_owned(),
        decision,
        note: note.to_owned(),
        generation,
        submission_key: mine.key.clone(),
    };
    let status = input.status();
    let issuer_label = crate::fleet::local_hostname().unwrap_or_else(|| "this dashboard".into());
    // Signed only for a device that holds `operate` now, under the lock
    // that removes or limits devices.
    let Some(attestation) = state.devices.attest_operate(&device.id, |device| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        Some(
            key.sign(&oa::Claims {
                v: oa::VERSION,
                op: oa::AttestedOp::Approval,
                jti: input.submission_key.clone(),
                issuer_node: hub.clone(),
                issuer_label: issuer_label.clone(),
                audience_node: audience.clone(),
                device_id: device.id.clone(),
                device_label: Device::label(&device.name, &device.id),
                owner: device
                    .approved_by
                    .email
                    .clone()
                    .or_else(|| device.approved_by.subject.clone())
                    .unwrap_or_else(|| {
                        format!("the dashboard {} holder", device.approved_by.credential)
                    }),
                scope: device.scope.as_str().to_owned(),
                iat: now,
                exp: now + oa::LIFETIME_SECS,
                request_id: input.request_id.clone(),
                session: None,
                content_sha256: oa::content_digest(&input.note),
                scope_sha256: Some(oa::approval_scope(status, decision, Some(generation))),
                decision: Some(decision),
                generation: Some(generation),
            }),
        )
    }) else {
        return failure(
            StatusCode::FORBIDDEN,
            "this device no longer holds operate access; nothing was recorded",
        );
    };
    let read_back = || async {
        fleet
            .execute_on_node(
                alias.to_owned(),
                audience.clone(),
                FleetOperation::CollaborationGet {
                    pane: console_route(),
                    request_id: id.to_owned(),
                    peek: true,
                    device: true,
                },
                super::FLEET_WRITE_TIMEOUT,
            )
            .await
            .map(|result| result.collaboration_request)
    };
    let unknown = || {
        failure(
            StatusCode::NOT_FOUND,
            format!("{alias} has no request {id}"),
        )
    };
    let result = fleet
        .execute_on_node(
            alias.to_owned(),
            audience.clone(),
            FleetOperation::DecisionApprovalAttested { input, attestation },
            super::FLEET_WRITE_TIMEOUT,
        )
        .await;
    match result {
        Ok(result) => {
            let proven = result
                .collaboration_request
                .as_ref()
                .filter(|request| request.id == id)
                .and_then(|request| request.reply.as_ref())
                .is_some_and(|reply| {
                    reply.submission.as_ref().is_some_and(|recorded| {
                        recorded.key == mine.key && recorded.actor == mine.actor
                    }) && reply.operator_approval.as_ref().is_some_and(|approval| {
                        approval.decision == decision
                            && approval.attested.as_ref().is_some_and(|stamp| {
                                stamp.hub_node == hub
                                    && stamp.attestation_id == mine.key
                                    && stamp.device_id == device.id
                            })
                    })
                });
            if proven {
                (
                    StatusCode::OK,
                    json!({
                        "request_id": id, "host": alias, "status": status,
                        "receipt": decision_submit::recorded(Some(mine)),
                        "verified": true,
                    }),
                )
            } else {
                failure(
                    StatusCode::BAD_GATEWAY,
                    format!("{alias} reported request {id} without this approval"),
                )
            }
        }
        Err(error) if error.contains("changed since it was read") => match read_back().await {
            Ok(Some(now)) => (
                StatusCode::CONFLICT,
                json!({ "error": error, "receipt": decision_submit::changed(now.generation()) }),
            ),
            _ => failure(StatusCode::CONFLICT, error),
        },
        Err(error) if error.contains("already terminal") => match read_back().await {
            Ok(Some(now)) => match now.reply {
                Some(reply) => decision_submit::answered(&reply, Some(mine), error, true),
                None => failure(StatusCode::CONFLICT, error),
            },
            _ => decision_submit::elsewhere_said(error),
        },
        Err(error) if device_unknown_message(&error, id) => unknown(),
        Err(error) if error.contains(oa::REFUSED) => failure(
            StatusCode::CONFLICT,
            format!(
                "{alias} did not accept this dashboard's approval ({error}); nothing was recorded"
            ),
        ),
        Err(error) => failure(StatusCode::BAD_GATEWAY, format!("{alias}: {error}")),
    }
}

/// A non-approval answer to an approval card on another host: what to do
/// instead.
pub(super) fn plain_answer_hint(host: &FleetHostSnapshot, id: &str, operate: bool) -> String {
    if operate
        && host
            .capabilities
            .iter()
            .any(|capability| capability == oa::FLEET_APPROVAL_CAPABILITY)
    {
        format!("approve or decline approval {id}; a plain answer is not an approval")
    } else {
        format!(
            "open the authenticated dashboard on {} for approval {id}",
            host.alias
        )
    }
}
