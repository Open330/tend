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

/// How each refusal starts, after [`REFUSED`]: what the host's log says of it.
const LOGGED: [&str; 28] = [
    "only the operator console sends an attested command",
    "this daemon does not verify owner attestations",
    "this daemon was built without verification",
    "unsupported version",
    "unsupported claims version",
    "it is too large",
    "its payload is not base64url",
    "its claims do not parse",
    "this host has no node id",
    "it is for another host",
    "this host has no hub key of its own",
    "the trusted hubs file is unreadable",
    "this host does not trust hub",
    "the trusted key for that hub is not valid",
    "its signature does not parse",
    "the signature does not match the hub's key",
    "its validity window is not allowed",
    "it was issued in the future",
    "it expired",
    "a host does not sign for its own cards",
    "its credential and device do not agree",
    "the device may not decide",
    "its action is too large",
    "the action differs from what was signed",
    "this host does not know the action",
    "it is for another action",
    "it was issued before tendd started here",
    "it was already used",
];

/// `refusal` as fixed text for the log. The whole message may quote the
/// attestation (the issuer it claims), which nobody has verified.
#[must_use]
pub fn logged(refusal: &str) -> &'static str {
    let reason = refusal.strip_prefix(REFUSED).unwrap_or(refusal);
    LOGGED
        .into_iter()
        .find(|known| reason.starts_with(known))
        .unwrap_or("another reason")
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

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn at(second: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(second).unwrap()
    }

    fn claims(kind: PersonActionKind, action: &str) -> PersonClaims {
        PersonClaims {
            v: super::super::VERSION,
            op: PersonOp::Cleanup,
            jti: "jti-1".into(),
            issuer_node: NodeId::generate(),
            issuer_label: "hub".into(),
            audience_node: NodeId::generate(),
            iat: NOW,
            exp: NOW + super::super::LIFETIME_SECS,
            kind,
            credential: ApprovalCredential::OperatorSession,
            actor: "web:operator".into(),
            device_id: None,
            scope: None,
            action_sha256: content_digest(action),
        }
    }

    /// [`check`] of an action the hub did sign, byte for byte.
    fn signed(kind: PersonActionKind, action: &str) -> Result<PersonAction, String> {
        check(&claims(kind, action), action)
    }

    #[test]
    fn a_signed_action_with_unknown_or_repeated_fields_is_refused() {
        use PersonActionKind::{Outside, Seen};
        let seen = r#"{"kind":"seen","request_id":"r","surface":"web"}"#;
        assert!(signed(Seen, seen).is_ok());
        let outside = r#"{"kind":"outside","request_id":"r","generation":1,"waiting":{"recheck_at":"2027-01-01T00:00:00Z"}}"#;
        assert!(signed(Outside, outside).is_ok());
        for (kind, action) in [
            (
                Seen,
                r#"{"kind":"seen","request_id":"r","surface":"web","force":true}"#,
            ),
            (
                Seen,
                r#"{"kind":"seen","request_id":"r","request_id":"s","surface":"web"}"#,
            ),
            (
                Seen,
                r#"{"kind":"seen","kind":"seen","request_id":"r","surface":"web"}"#,
            ),
            (
                Outside,
                r#"{"kind":"outside","request_id":"r","generation":1,"generation":2,"waiting":null}"#,
            ),
            (
                Outside,
                r#"{"kind":"outside","request_id":"r","generation":1,"waiting":{"recheck_at":"2027-01-01T00:00:00Z","also":"x"}}"#,
            ),
            (Seen, r#"{"kind":"close","request_id":"r"}"#),
        ] {
            let error = signed(kind, action).unwrap_err();
            assert!(
                error.contains("does not know the action"),
                "{action}: {error}"
            );
        }
    }

    #[test]
    fn an_action_is_at_most_16_kib() {
        let seen = r#"{"kind":"seen","request_id":"r","surface":"web"}"#;
        // Trailing spaces are still JSON: only the size decides.
        let largest = format!("{seen:<16384}");
        assert_eq!(largest.len(), MAX_ACTION_BYTES);
        assert!(signed(PersonActionKind::Seen, &largest).is_ok());
        let error = signed(PersonActionKind::Seen, &format!("{largest} ")).unwrap_err();
        assert!(error.contains("action is too large"), "{error}");
    }

    #[test]
    fn spent_ids_are_kept_exactly_as_long_as_they_could_be_used() {
        let ids = SpentIds::new(at(NOW));
        let kept = || ids.spent.lock().unwrap().len();
        let first = claims(PersonActionKind::Seen, "{}");
        ids.spend(&first, at(NOW)).unwrap();
        // The last second `verify` would take it.
        let last = first.exp + CLOCK_SKEW_SECS;
        let error = ids.spend(&first, at(last)).unwrap_err();
        assert!(error.contains("already used"), "{error}");
        // Another hub may use the same id.
        let mut second = claims(PersonActionKind::Seen, "{}");
        second.exp = last + 100;
        assert_ne!(second.issuer_node, first.issuer_node);
        ids.spend(&second, at(last)).unwrap();
        assert_eq!(kept(), 2);
        // Later, the first is forgotten.
        let mut third = second.clone();
        third.jti = "jti-3".into();
        ids.spend(&third, at(last + 1)).unwrap();
        assert_eq!(kept(), 2);

        // Nothing from before this daemon started, whether seen or not.
        let mut early = claims(PersonActionKind::Seen, "{}");
        early.iat = NOW - 1;
        let error = ids.spend(&early, at(NOW)).unwrap_err();
        assert!(error.contains("before tendd started"), "{error}");
    }

    #[test]
    fn a_logged_refusal_never_quotes_the_attestation() {
        let quoted = format!("{REFUSED}this host does not trust hub x\nit was already used");
        assert_eq!(logged(&quoted), "this host does not trust hub");
        assert_eq!(logged("it was already used here"), "it was already used");
        assert_eq!(logged("something else: x"), "another reason");
    }
}
