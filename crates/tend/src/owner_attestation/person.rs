//! A person's Seen or "waiting outside Tend" on a card held by another Fleet
//! host, signed by the dashboard (the hub) that authenticated the person.
//!
//! See `docs/design/fleet-person-cleanup.md`. The claims are a type of their
//! own with an `op` of their own, so a follow-up or approval attestation never
//! reads as one of these, nor the reverse. The action travels beside the
//! attestation as the exact JSON the hub signed a digest of; the host parses
//! those same bytes, and only after the digest matches.
use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{content_digest, CLOCK_SKEW_SECS, REFUSED};
use crate::collaboration::{outside::Plan, ApprovalCredential};
use crate::fleet::NodeId;

/// The daemon verifies an attested Seen or "waiting outside" on its socket.
pub const DAEMON_CAPABILITY: &str = "person_cleanup_attested_v1";
/// The relay carries one to a daemon that verifies it.
pub const FLEET_CAPABILITY: &str = "fleet_person_cleanup_v1";
/// Largest action accepted: a 1 KiB note, escaped, with room to spare.
const MAX_ACTION_BYTES: usize = 16 * 1024;

/// The one card a person cleared. Unknown fields are refused: a host never
/// applies part of what was signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PersonAction {
    /// One FYI was seen, on `surface`.
    Seen { request_id: String, surface: String },
    /// One question waits outside Tend; no `waiting` brings it back.
    Outside {
        request_id: String,
        generation: u64,
        waiting: Option<Plan>,
    },
}

impl PersonAction {
    #[must_use]
    pub fn kind(&self) -> PersonActionKind {
        match self {
            Self::Seen { .. } => PersonActionKind::Seen,
            Self::Outside { .. } => PersonActionKind::Outside,
        }
    }

    #[must_use]
    pub fn request_id(&self) -> &str {
        match self {
            Self::Seen { request_id, .. } | Self::Outside { request_id, .. } => request_id,
        }
    }

    /// The bytes to sign and send.
    #[must_use]
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("a person's action serializes")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonActionKind {
    Seen,
    Outside,
}

/// The only `op` of [`PersonClaims`]; no [`super::AttestedOp`] has this name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonOp {
    Cleanup,
}

/// What the hub asserts. Every field is bound by the signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonClaims {
    pub v: u32,
    pub op: PersonOp,
    /// Random, new for every attempt; spent once ([`SpentIds`]).
    pub jti: String,
    pub issuer_node: NodeId,
    /// The hub's name, for display only.
    pub issuer_label: String,
    pub audience_node: NodeId,
    pub iat: i64,
    pub exp: i64,
    pub kind: PersonActionKind,
    /// How the hub authenticated the person.
    pub credential: ApprovalCredential,
    /// The person or device, as the hub's own audit names them.
    pub actor: String,
    /// A paired device only: its id and its scope when the hub signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// SHA-256 (hex) of the exact action bytes sent beside the attestation.
    pub action_sha256: String,
}

impl PersonClaims {
    /// A paired device never touches an external participant's card.
    #[must_use]
    pub fn from_device(&self) -> bool {
        self.credential == ApprovalCredential::PairedDevice
    }
}

/// Bindings beyond the signature: who may do this, and that `action` is the
/// very text the hub signed. Returns it parsed.
pub fn check(claims: &PersonClaims, action: &str) -> Result<PersonAction, String> {
    let device_fields = claims.device_id.is_some() && claims.scope.is_some();
    let no_device_fields = claims.device_id.is_none() && claims.scope.is_none();
    if (claims.from_device() && !device_fields) || (!claims.from_device() && !no_device_fields) {
        return Err(format!("{REFUSED}its credential and device do not agree"));
    }
    if claims
        .scope
        .as_deref()
        .is_some_and(|scope| !matches!(scope, "decide" | "operate"))
    {
        return Err(format!("{REFUSED}the device may not decide"));
    }
    if action.len() > MAX_ACTION_BYTES {
        return Err(format!("{REFUSED}its action is too large"));
    }
    if content_digest(action) != claims.action_sha256 {
        return Err(format!("{REFUSED}the action differs from what was signed"));
    }
    let action: PersonAction = serde_json::from_str(action)
        .map_err(|_| format!("{REFUSED}this host does not know the action"))?;
    if action.kind() != claims.kind {
        return Err(format!("{REFUSED}it is for another action"));
    }
    Ok(action)
}

/// Attestation ids already used, so each acts once. In memory: anything
/// issued before this daemon started is refused instead of remembered.
#[derive(Debug)]
pub struct SpentIds {
    since: i64,
    spent: Mutex<HashMap<(NodeId, String), i64>>,
}

impl SpentIds {
    #[must_use]
    pub fn new(now: OffsetDateTime) -> Self {
        Self {
            since: now.unix_timestamp(),
            spent: Mutex::default(),
        }
    }

    /// Spend a verified attestation's id, or refuse it.
    pub fn spend(&self, claims: &PersonClaims, now: OffsetDateTime) -> Result<(), String> {
        if claims.iat < self.since {
            return Err(format!(
                "{REFUSED}it was issued before tendd started here; try again"
            ));
        }
        let at = now.unix_timestamp();
        let mut spent = self
            .spent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Kept for as long as `verify` would still take it.
        spent.retain(|_, until| *until >= at);
        let id = (claims.issuer_node.clone(), claims.jti.clone());
        if spent.contains_key(&id) {
            return Err(format!("{REFUSED}it was already used"));
        }
        spent.insert(id, claims.exp.saturating_add(CLOCK_SKEW_SECS));
        Ok(())
    }
}
