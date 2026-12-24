//! Sign a person's Seen or "waiting outside Tend" on a card another Fleet
//! host holds, as the hub that authenticated them
//! (`docs/design/fleet-person-cleanup.md`).
//!
//! Only this dashboard's own HTTP routes build a [`Signer`], from the request
//! they just authenticated. The Mac app and the CLI reach the same actions
//! over IPC and are never signed for: their check here is weaker than what a
//! signature would claim on the other host.
use super::devices::{Device, DeviceAuth};
use super::operator::{authenticate, OperatorAuth};
use super::server::AppState;
use crate::collaboration::ApprovalCredential;
use crate::fleet::{FleetCommandResult, FleetHostSnapshot, FleetOperation, HostAccessMode, NodeId};
use crate::fleet_decisions::FLEET_WRITE_TIMEOUT;
use crate::owner_attestation::{
    self as oa,
    person::{PersonAction, PersonClaims, PersonOp, FLEET_CAPABILITY},
};
use axum::http::HeaderMap;

/// Who this dashboard authenticated for the current request.
pub(crate) struct Signer {
    credential: ApprovalCredential,
    actor: String,
    /// Who that is in this dashboard's own decision audit.
    account: serde_json::Value,
    device_id: Option<String>,
}

impl Signer {
    /// `None` for a request nobody was authenticated for (no token is set),
    /// and for a remote MCP client: it is paired like a device, but an agent
    /// uses it, not a person.
    pub(super) fn of(
        state: &AppState,
        headers: &HeaderMap,
        device: Option<&DeviceAuth>,
    ) -> Option<Self> {
        let credential = match device {
            Some(device) if device.client.is_some() => return None,
            Some(_) => ApprovalCredential::PairedDevice,
            None => match authenticate(state.config.token.as_deref(), &state.operator, headers)? {
                OperatorAuth::Session => ApprovalCredential::OperatorSession,
                OperatorAuth::Bearer => ApprovalCredential::OperatorToken,
            },
        };
        let (actor, account) = super::decisions::operator_identity(state, headers, device);
        Some(Self {
            credential,
            actor,
            account,
            device_id: device.map(|device| device.id.clone()),
        })
    }

    /// `by` and `account` of this person's audit entries here.
    pub(super) fn audited(&self) -> (&str, &serde_json::Value) {
        (&self.actor, &self.account)
    }
}

/// How a signed action went.
pub(super) enum Attempt {
    /// Not signed: send the plain request, as before. `untrusted`: the host
    /// could verify a signature but does not trust this dashboard.
    Plain { untrusted: bool },
    /// Final: signed, and what the host answered, or refused here before
    /// anything was signed or sent (no `attestation_id`). A refusal is never
    /// retried unsigned.
    Signed {
        /// The signature's id, which the host audits too.
        attestation_id: Option<String>,
        sent: Result<Box<FleetCommandResult>, String>,
    },
}

/// What to add when an untrusting host refused the plain request because it
/// could not tell that a person sent it.
pub(super) fn with_trust_hint(error: String, alias: &str, untrusted: bool) -> String {
    let who_asked = error.contains("not from an agent") || error.contains("could not tell");
    if untrusted && who_asked {
        format!(
            "{error}. To allow it from this dashboard, run `tend fleet hub-key` here, then `tend fleet trust-hub add …` on {alias}"
        )
    } else {
        error
    }
}

fn host_of<'a>(
    hosts: &'a [FleetHostSnapshot],
    alias: &str,
) -> Option<(&'a FleetHostSnapshot, NodeId)> {
    let host = hosts.iter().find(|host| {
        host.alias == alias
            && !host.local
            && host.mode == HostAccessMode::Control
            && host.capabilities.iter().any(|c| c == FLEET_CAPABILITY)
    })?;
    Some((host, host.node_id.clone()?))
}

/// Refused here: nothing was signed or sent.
fn refused(error: String) -> Attempt {
    Attempt::Signed {
        attestation_id: None,
        sent: Err(error),
    }
}

/// Send `action` to `alias` under this dashboard's signature, if that host
/// verifies one and trusts this dashboard. `node` is the machine the card was
/// found on: an alias that has moved to another one is never signed for.
pub(super) async fn send(
    state: &AppState,
    alias: &str,
    node: Option<&NodeId>,
    action: &PersonAction,
    signer: Option<&Signer>,
) -> Attempt {
    let plain = Attempt::Plain { untrusted: false };
    let (Some(signer), Some(fleet), Some(paths), Some(node)) =
        (signer, &state.fleet, state.owner_trust.as_deref(), node)
    else {
        return plain;
    };
    let hosts = fleet.store.snapshot_selected(None).await.hosts;
    let Some((host, audience)) = host_of(&hosts, alias) else {
        return plain;
    };
    if audience != *node {
        return refused(format!(
            "{alias} is another machine now; refresh Your turn. Nothing was sent"
        ));
    }
    let Ok(hub) = crate::fleet::load_or_create_node_id(&paths.node_id) else {
        return plain;
    };
    // A host never takes its own key for a person (`verify_person`). Fleet
    // does not connect this node to itself; this keeps it so here.
    if audience == hub {
        return plain;
    }
    if !host.trusted_hubs.contains(&hub) {
        // The host's trust list may be newer than its last snapshot here.
        let _ = fleet
            .execute_on_node(
                alias.to_owned(),
                audience.clone(),
                FleetOperation::Refresh,
                FLEET_WRITE_TIMEOUT,
            )
            .await;
        let hosts = fleet.store.snapshot_selected(None).await.hosts;
        if !host_of(&hosts, alias)
            .is_some_and(|(host, node)| node == audience && host.trusted_hubs.contains(&hub))
        {
            return Attempt::Plain { untrusted: true };
        }
    }
    let Ok(key) = oa::HubKey::load_or_create(paths) else {
        return plain;
    };
    let text = action.encode();
    let jti = uuid::Uuid::new_v4().to_string();
    let claims = |device: Option<&Device>| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        PersonClaims {
            v: oa::VERSION,
            op: PersonOp::Cleanup,
            jti: jti.clone(),
            issuer_node: hub.clone(),
            issuer_label: crate::fleet::local_hostname().unwrap_or_else(|| "this dashboard".into()),
            audience_node: audience.clone(),
            iat: now,
            exp: now + oa::LIFETIME_SECS,
            kind: action.kind(),
            credential: signer.credential,
            actor: signer.actor.clone(),
            device_id: device.map(|device| device.id.clone()),
            scope: device.map(|device| device.scope.as_str().to_owned()),
            action_sha256: oa::content_digest(&text),
        }
    };
    let attestation = match &signer.device_id {
        // Under the lock that removes or limits devices.
        Some(id) => {
            let Some(attestation) = state
                .devices
                .attest(id, |device| Some(key.sign_person(&claims(Some(device)))))
            else {
                return refused("this device is no longer paired; nothing was recorded".into());
            };
            attestation
        }
        None => key.sign_person(&claims(None)),
    };
    let sent = fleet
        .execute_on_node(
            alias.to_owned(),
            audience,
            FleetOperation::PersonCleanupAttested {
                action: text,
                attestation,
            },
            FLEET_WRITE_TIMEOUT,
        )
        .await
        .map(Box::new);
    Attempt::Signed {
        attestation_id: Some(jti),
        sent,
    }
}
