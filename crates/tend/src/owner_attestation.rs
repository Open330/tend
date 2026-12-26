//! Owner attestations: a paired device's follow-up or approval, signed by the
//! dashboard (the Fleet **hub**) that authenticated the device, and verified
//! by the target host's daemon against a hub key the person enrolled there.
//!
//! See `docs/design/paired-device-provenance.md`. Only three in-process
//! dashboard paths sign: the device follow-up hand-off and the device decision
//! route ([`HubKey::sign`]), and a person's Seen or "waiting outside" on
//! another host's card ([`HubKey::sign_person`], [`person`]). No IPC request,
//! MCP tool, CLI command, relay request or Fleet operation signs or returns the
//! key; the Fleet manager and the relay only carry an already-signed
//! [`Attestation`]. A daemon verifies one only in its dedicated attested
//! requests, and records the result in daemon-set fields ([`VerifiedOwner`],
//! the audit's `attested`) that no request input can carry.
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::collaboration::{ApprovalDecision, NewRequest, RequestStatus};
use crate::fleet::NodeId;

pub mod person;

/// The daemon verifies attested follow-ups on its socket.
pub const DAEMON_FOLLOWUP_CAPABILITY: &str = "owner_followup_attested_v1";
/// The daemon verifies attested approvals on its socket.
pub const DAEMON_APPROVAL_CAPABILITY: &str = "owner_approval_attested_v1";
/// The daemon lists, adds and removes trusted hubs over its socket, without
/// a dashboard (`trust_enrolment`). Local only: never relayed.
pub const DAEMON_TRUST_LOCAL_CAPABILITY: &str = "trusted_hubs_local_v1";
/// The relay carries attested follow-ups to a daemon that verifies them.
pub const FLEET_FOLLOWUP_CAPABILITY: &str = "fleet_owner_followup_v1";
/// The relay carries attested approvals to a daemon that verifies them.
pub const FLEET_APPROVAL_CAPABILITY: &str = "fleet_owner_approval_v1";
/// Envelope and claims version.
pub const VERSION: u32 = 1;
/// Longest an attestation is valid for.
pub const MAX_LIFETIME_SECS: i64 = 300;
/// Clock difference tolerated between hub and target.
pub const CLOCK_SKEW_SECS: i64 = 60;
/// What a hub signs for: two minutes, inside [`MAX_LIFETIME_SECS`].
pub const LIFETIME_SECS: i64 = 120;
/// Every refusal starts with this, before anything is committed.
pub const REFUSED: &str = "owner attestation refused: ";
#[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
const MAX_PAYLOAD_BYTES: usize = 4096;
#[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
const MAX_LABEL_CHARS: usize = 80;

const HUB_KEY_FILENAME: &str = "fleet-hub-key.pem";
const HUB_PUBLIC_FILENAME: &str = "fleet-hub-key.pub";
const TRUSTED_HUBS_FILENAME: &str = "trusted-hubs.json";

/// A signed attestation as it travels: the claims' exact JSON bytes and an
/// ECDSA P-256 signature over them (`r || s`), both base64url.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    pub v: u32,
    pub payload: String,
    pub sig: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttestedOp {
    Followup,
    Approval,
}

/// What the hub asserts. Every field is bound by the signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claims {
    pub v: u32,
    pub op: AttestedOp,
    /// Single-use id: the follow-up id (its `dispatch_id`) or the decision's
    /// submission key.
    pub jti: String,
    pub issuer_node: NodeId,
    /// The hub's Fleet alias, for display only.
    pub issuer_label: String,
    pub audience_node: NodeId,
    pub device_id: String,
    pub device_label: String,
    /// Who paired the device (an operator's email or subject, or the
    /// dashboard token holder).
    pub owner: String,
    /// The device's scope when the hub signed.
    pub scope: String,
    pub iat: i64,
    pub exp: i64,
    /// Follow-up: its `dispatch_id`. Approval: the card's request id.
    pub request_id: String,
    /// Follow-up: the one agent session it may reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// SHA-256 (hex) of the person's text (follow-up) or note (approval).
    pub content_sha256: String,
    /// Approval: SHA-256 (hex) of the decision ([`approval_scope`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
}

/// A verified attestation as the target records it: on the request a
/// follow-up became (`owner_command`) or on an approval's reply. Set only by
/// the daemon after verification; never read from any request input.
///
/// Equality leaves out `verified_at`: a retry of the same decision under a
/// freshly signed envelope is the same decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedOwner {
    pub op: AttestedOp,
    /// The row this was verified for. A row derived from it by copying
    /// (another id) does not carry the stamp: see [`Self::stamps`].
    pub request_id: String,
    pub attestation_id: String,
    pub hub_node: NodeId,
    pub hub_label: String,
    pub device_id: String,
    pub device_label: String,
    pub owner: String,
    #[serde(with = "time::serde::rfc3339")]
    pub verified_at: OffsetDateTime,
}

impl PartialEq for VerifiedOwner {
    fn eq(&self, other: &Self) -> bool {
        self.op == other.op
            && self.request_id == other.request_id
            && self.attestation_id == other.attestation_id
            && self.hub_node == other.hub_node
            && self.device_id == other.device_id
    }
}

impl Eq for VerifiedOwner {}

impl VerifiedOwner {
    /// Whether this stamp belongs to the row `request_id`.
    #[must_use]
    pub fn stamps(&self, request_id: &str) -> bool {
        self.request_id == request_id
    }

    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    fn from_claims(claims: &Claims, request_id: String, now: OffsetDateTime) -> Self {
        Self {
            op: claims.op,
            request_id,
            attestation_id: claims.jti.clone(),
            hub_node: claims.issuer_node.clone(),
            hub_label: clean_label(&claims.issuer_label),
            device_id: clean_label(&claims.device_id),
            device_label: clean_label(&claims.device_label),
            owner: clean_label(&claims.owner),
            verified_at: now,
        }
    }

    /// What a client shows for this stamp ([`VerifiedSender`]).
    #[must_use]
    pub fn sender(&self) -> VerifiedSender {
        VerifiedSender {
            device: self.device_label.clone(),
            hub: self.hub_label.clone(),
            hub_node_id: self.hub_node.clone(),
        }
    }

    /// One line for a wake or a card: who, through which device and hub.
    #[must_use]
    pub fn sender_line(&self) -> String {
        format!(
            "the owner via paired device {} (paired by {}), authenticated by Fleet hub {} and verified on this host",
            self.device_label, self.owner, self.hub_label
        )
    }
}

/// A verified owner as the clients show it ("verified: owner via <device>
/// (hub <node>)"): on a request the owner's paired device sent
/// (`verified_owner`) and on a decision it recorded (`verified_by`). Only
/// ever derived from a [`VerifiedOwner`] the daemon recorded for that very
/// row; never read from a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedSender {
    /// The paired device's label (`app:Muse#1a2b3c4d`).
    pub device: String,
    /// The Fleet hub that authenticated the device, by its alias.
    pub hub: String,
    pub hub_node_id: NodeId,
}

/// Printable, one line, bounded: labels end up in wake text.
#[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
fn clean_label(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_LABEL_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "unnamed".into()
    } else {
        cleaned.to_owned()
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().fold(String::with_capacity(64), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[must_use]
pub fn content_digest(body: &str) -> String {
    sha256_hex(body.as_bytes())
}

/// The decision an approval attestation stands for.
#[must_use]
pub fn approval_scope(
    status: RequestStatus,
    decision: ApprovalDecision,
    generation: Option<u64>,
) -> String {
    let shape = serde_json::json!({
        "status": status,
        "decision": decision,
        "generation": generation,
    });
    sha256_hex(shape.to_string().as_bytes())
}

/// The request a device follow-up becomes, built the same way by the hub
/// (for an unverified host) and by the target daemon (from a verified
/// attestation): the person's instruction to the session that already owns
/// its folder. An ordinary execute request that expects a reply, so it takes
/// the normal reservation path and never overrides another agent's hold.
#[must_use]
pub fn followup_request(dispatch_id: &str, body: String) -> NewRequest {
    NewRequest {
        dispatch_id: Some(dispatch_id.to_owned()),
        kind: crate::collaboration::RequestKind::Task,
        body,
        expects_reply: true,
        notify: Some(true),
        work_mode: crate::collaboration::WorkMode::Execute,
        allow_path_overlap: false,
        ..NewRequest::default()
    }
}

/// The body of a verified follow-up.
#[must_use]
pub fn verified_followup_body(owner: &VerifiedOwner, text: &str) -> String {
    format!(
        "Follow-up from the owner via paired device {} (verified):\n\n{text}",
        owner.device_label
    )
}

// ---------------------------------------------------------------------------
// Files.

/// Where a daemon finds its node id, its own hub key and the hubs it trusts.
#[derive(Debug, Clone)]
pub struct TrustPaths {
    pub node_id: PathBuf,
    pub hub_key: PathBuf,
    pub trusted_hubs: PathBuf,
}

impl TrustPaths {
    /// The user's data directory (`$XDG_DATA_HOME/tend`).
    #[must_use]
    pub fn default_paths() -> Option<Self> {
        let node_id = crate::paths::default_node_id_file()?;
        let dir = node_id.parent()?.to_path_buf();
        Some(Self::in_dir(&dir, node_id))
    }

    #[must_use]
    pub fn in_dir(dir: &Path, node_id: PathBuf) -> Self {
        Self {
            node_id,
            hub_key: dir.join(HUB_KEY_FILENAME),
            trusted_hubs: dir.join(TRUSTED_HUBS_FILENAME),
        }
    }

    #[must_use]
    pub fn hub_public_key(&self) -> PathBuf {
        self.hub_key.with_file_name(HUB_PUBLIC_FILENAME)
    }
}

/// A hub to trust, as `tend fleet trust-hub add` sends it.
#[derive(Debug, Clone)]
pub struct TrustedHubRequest {
    pub node_id: String,
    pub public_key: String,
    pub fingerprint: String,
    pub label: Option<String>,
    pub replace: bool,
}

/// One hub this host accepts attestations from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedHub {
    pub node_id: NodeId,
    /// Base64 SEC1 (uncompressed) P-256 public key.
    pub public_key: String,
    pub label: String,
    pub added_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedHubs {
    #[serde(default)]
    pub hubs: Vec<TrustedHub>,
}

impl TrustedHubs {
    /// The file, or none trusted when it does not exist.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(std::io::Error::other),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    /// Replace the file atomically, owner-only.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_private(path, text.as_bytes())
    }

    #[must_use]
    pub fn find(&self, node: &NodeId) -> Option<&TrustedHub> {
        self.hubs.iter().find(|hub| &hub.node_id == node)
    }
}

/// Write `bytes` to `path` through a private temporary file and a rename.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(".tend-trust-")
        .tempfile_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// A short, typeable fingerprint of a public key: 16 hex digits in four
/// groups.
#[must_use]
pub fn fingerprint(public_key: &str) -> String {
    let hex = sha256_hex(public_key.trim().as_bytes());
    hex.as_bytes()[..16]
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// Whether `value` is a base64 SEC1 uncompressed P-256 point: the shape a
/// hub prints. The daemon checks the point itself when it verifies.
#[must_use]
pub fn plausible_public_key(value: &str) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .is_ok_and(|bytes| bytes.len() == 65 && bytes[0] == 4)
}

// ---------------------------------------------------------------------------
// Signing and verification (the daemon and its dashboard only).

#[cfg(feature = "dashboard")]
pub use crypto::{valid_public_key, verify, verify_person, HubKey};

/// A follow-up as an attested operation carries it: only what the hub
/// signed. The target builds the request ([`followup_request`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowupInput {
    pub session: String,
    pub dispatch_id: String,
    pub text: String,
}

/// An approval as an attested operation carries it. The target builds the
/// operator approval and submission from the verified claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalInput {
    pub request_id: String,
    pub decision: ApprovalDecision,
    pub note: String,
    pub generation: u64,
    pub submission_key: String,
}

impl ApprovalInput {
    #[must_use]
    pub fn status(&self) -> RequestStatus {
        match self.decision {
            ApprovalDecision::Approved => RequestStatus::Completed,
            ApprovalDecision::Declined => RequestStatus::Declined,
        }
    }
}

/// What a verified approval is recorded as on the target: the operator
/// approval (the device's label, `paired_device`, the stamp) and the
/// device's own submission (`device:<id>`, the format the dashboard uses
/// for a device answering locally).
#[must_use]
pub fn approval_record(
    input: &ApprovalInput,
    owner: VerifiedOwner,
) -> (
    crate::collaboration::OperatorApproval,
    crate::decision::Submission,
) {
    let submission = crate::decision::Submission {
        key: input.submission_key.clone(),
        actor: format!("device:{}", owner.device_id),
        by: Some(owner.device_label.clone()),
    };
    let approval = crate::collaboration::OperatorApproval {
        decision: input.decision,
        recorded_by: owner.device_label.clone(),
        credential: crate::collaboration::ApprovalCredential::PairedDevice,
        attested: Some(Box::new(owner)),
        allow_text: None,
    };
    (approval, submission)
}

/// Bindings beyond the signature, for a follow-up.
pub fn check_followup(claims: &Claims, input: &FollowupInput) -> Result<(), String> {
    if claims.op != AttestedOp::Followup {
        return Err(format!("{REFUSED}it is not for a follow-up"));
    }
    if claims.session.as_deref() != Some(input.session.as_str()) {
        return Err(format!("{REFUSED}it is for another session"));
    }
    if input.dispatch_id != claims.request_id || claims.jti != claims.request_id {
        return Err(format!("{REFUSED}it is for another dispatch"));
    }
    if content_digest(&input.text) != claims.content_sha256 {
        return Err(format!("{REFUSED}the text differs from what was signed"));
    }
    Ok(())
}

/// Bindings beyond the signature, for an approval.
pub fn check_approval(claims: &Claims, input: &ApprovalInput) -> Result<(), String> {
    if claims.op != AttestedOp::Approval {
        return Err(format!("{REFUSED}it is not for an approval"));
    }
    if claims.request_id != input.request_id || claims.jti != input.submission_key {
        return Err(format!("{REFUSED}it is for another decision"));
    }
    if claims.decision != Some(input.decision)
        || claims.generation != Some(input.generation)
        || claims.scope_sha256.as_deref()
            != Some(approval_scope(input.status(), input.decision, Some(input.generation)).as_str())
    {
        return Err(format!(
            "{REFUSED}the decision differs from what was signed"
        ));
    }
    if content_digest(&input.note) != claims.content_sha256 {
        return Err(format!("{REFUSED}the note differs from what was signed"));
    }
    Ok(())
}

#[cfg(feature = "dashboard")]
mod crypto {
    use super::person::PersonClaims;
    use super::{
        Attestation, Claims, TrustPaths, TrustedHubs, VerifiedOwner, CLOCK_SKEW_SECS,
        MAX_LIFETIME_SECS, MAX_PAYLOAD_BYTES, REFUSED, VERSION,
    };
    use crate::fleet::NodeId;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use base64::Engine as _;
    use p256::ecdsa::signature::{Signer as _, Verifier as _};
    use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
    use std::path::Path;
    use time::OffsetDateTime;

    /// This dashboard's signing key. Never serialized, never sent.
    pub struct HubKey {
        key: SigningKey,
    }

    impl std::fmt::Debug for HubKey {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("HubKey(..)")
        }
    }

    impl HubKey {
        /// Read the key, or create it (owner-only, never replacing one that
        /// exists) with its public half beside it.
        pub fn load_or_create(paths: &TrustPaths) -> std::io::Result<Self> {
            use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _, LineEnding};
            let path = &paths.hub_key;
            let key = match std::fs::read_to_string(path) {
                Ok(pem) => SigningKey::from_pkcs8_pem(pem.trim())
                    .map_err(|_| std::io::Error::other("the hub key file is not a P-256 key"))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let key = random_key();
                    let pem = key
                        .to_pkcs8_pem(LineEnding::LF)
                        .map_err(|_| std::io::Error::other("could not encode the hub key"))?;
                    match create_new_private(path, pem.as_bytes()) {
                        Ok(()) => key,
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            let pem = std::fs::read_to_string(path)?;
                            SigningKey::from_pkcs8_pem(pem.trim()).map_err(|_| {
                                std::io::Error::other("the hub key file is not a P-256 key")
                            })?
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            };
            let hub = Self { key };
            let public = paths.hub_public_key();
            if std::fs::read_to_string(&public)
                .ok()
                .as_deref()
                .map(str::trim)
                != Some(hub.public_key().as_str())
            {
                super::write_private(&public, format!("{}\n", hub.public_key()).as_bytes())?;
            }
            Ok(hub)
        }

        #[cfg(test)]
        pub(crate) fn from_seed(seed: u8) -> Self {
            Self {
                key: SigningKey::from_slice(&[seed; 32]).expect("valid scalar"),
            }
        }

        /// Base64 SEC1 uncompressed public key.
        #[must_use]
        pub fn public_key(&self) -> String {
            STANDARD.encode(
                VerifyingKey::from(&self.key)
                    .to_sec1_point(false)
                    .as_bytes(),
            )
        }

        #[must_use]
        pub fn sign(&self, claims: &Claims) -> Attestation {
            self.seal(claims)
        }

        #[must_use]
        pub fn sign_person(&self, claims: &PersonClaims) -> Attestation {
            self.seal(claims)
        }

        fn seal(&self, claims: &impl serde::Serialize) -> Attestation {
            let payload = serde_json::to_vec(claims).expect("claims serialize");
            let signature: Signature = self.key.sign(&payload);
            Attestation {
                v: VERSION,
                payload: URL_SAFE_NO_PAD.encode(&payload),
                sig: URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            }
        }
    }

    /// 256 random bits from the OS (two v4 UUIDs, as the device store mints
    /// its secrets), retried in the negligible case it is not a scalar.
    fn random_key() -> SigningKey {
        loop {
            let mut bytes = [0u8; 32];
            bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
            bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
            if let Ok(key) = SigningKey::from_slice(&bytes) {
                return key;
            }
        }
    }

    fn create_new_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write as _;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    /// Whether `public_key` is a base64 SEC1 P-256 point.
    #[must_use]
    pub fn valid_public_key(public_key: &str) -> bool {
        key_of(public_key).is_some()
    }

    fn key_of(public_key: &str) -> Option<VerifyingKey> {
        let bytes = STANDARD.decode(public_key.trim()).ok()?;
        VerifyingKey::from_sec1_bytes(&bytes).ok()
    }

    /// What every kind of claims says about its issuer, audience and window.
    struct Bounds<'a> {
        v: u32,
        issuer: &'a NodeId,
        audience: &'a NodeId,
        iat: i64,
        exp: i64,
    }

    /// [`open`] a follow-up or approval. The caller then checks the
    /// operation's bindings ([`super::check_followup`],
    /// [`super::check_approval`]) before it commits anything.
    pub fn verify(
        attestation: &Attestation,
        paths: &TrustPaths,
        now: OffsetDateTime,
    ) -> Result<(Claims, VerifiedOwner), String> {
        let claims: Claims = open(attestation, paths, now, |claims: &Claims| Bounds {
            v: claims.v,
            issuer: &claims.issuer_node,
            audience: &claims.audience_node,
            iat: claims.iat,
            exp: claims.exp,
        })?;
        if claims.scope != "operate" {
            return Err(format!("{REFUSED}the device does not hold operate"));
        }
        let verified = VerifiedOwner::from_claims(&claims, claims.request_id.clone(), now);
        Ok((claims, verified))
    }

    /// [`open`] a person's Seen or "waiting outside". The caller then checks
    /// the action ([`super::person::check`]) and spends the id
    /// ([`super::person::SpentIds::spend`]) before it commits anything.
    ///
    /// This host's own dashboard changes its own cards directly and never
    /// signs for them, so its own key is refused here: only an enrolled hub
    /// speaks for a person.
    pub fn verify_person(
        attestation: &Attestation,
        paths: &TrustPaths,
        now: OffsetDateTime,
    ) -> Result<PersonClaims, String> {
        let claims = open(attestation, paths, now, |claims: &PersonClaims| Bounds {
            v: claims.v,
            issuer: &claims.issuer_node,
            audience: &claims.audience_node,
            iat: claims.iat,
            exp: claims.exp,
        })?;
        // `open` checked that the audience is this host.
        if claims.issuer_node == claims.audience_node {
            return Err(format!("{REFUSED}a host does not sign for its own cards"));
        }
        Ok(claims)
    }

    /// Check the envelope, the signature under a trusted hub's key (or this
    /// host's own), the audience and the validity window.
    fn open<T: serde::de::DeserializeOwned>(
        attestation: &Attestation,
        paths: &TrustPaths,
        now: OffsetDateTime,
        bounds: impl Fn(&T) -> Bounds<'_>,
    ) -> Result<T, String> {
        if attestation.v != VERSION {
            return Err(format!("{REFUSED}unsupported version {}", attestation.v));
        }
        if attestation.payload.len() > MAX_PAYLOAD_BYTES * 2 || attestation.sig.len() > 256 {
            return Err(format!("{REFUSED}it is too large"));
        }
        let payload = URL_SAFE_NO_PAD
            .decode(&attestation.payload)
            .map_err(|_| format!("{REFUSED}its payload is not base64url"))?;
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(format!("{REFUSED}it is too large"));
        }
        let parsed: T = serde_json::from_slice(&payload)
            .map_err(|_| format!("{REFUSED}its claims do not parse"))?;
        let claims = bounds(&parsed);
        if claims.v != VERSION {
            return Err(format!("{REFUSED}unsupported claims version {}", claims.v));
        }
        let own = crate::fleet::load_or_create_node_id(&paths.node_id)
            .map_err(|error| format!("{REFUSED}this host has no node id ({error})"))?;
        if *claims.audience != own {
            return Err(format!("{REFUSED}it is for another host"));
        }
        let public_key = trusted_key(claims.issuer, &own, paths)?;
        let key = key_of(&public_key)
            .ok_or_else(|| format!("{REFUSED}the trusted key for that hub is not valid"))?;
        let signature = URL_SAFE_NO_PAD
            .decode(&attestation.sig)
            .ok()
            .and_then(|bytes| Signature::from_slice(&bytes).ok())
            .ok_or_else(|| format!("{REFUSED}its signature does not parse"))?;
        key.verify(&payload, &signature)
            .map_err(|_| format!("{REFUSED}the signature does not match the hub's key"))?;
        let at = now.unix_timestamp();
        // Checked arithmetic: a signed but absurd `iat`/`exp` never wraps.
        let lifetime = claims.exp.checked_sub(claims.iat);
        if !lifetime.is_some_and(|span| span > 0 && span <= MAX_LIFETIME_SECS) {
            return Err(format!("{REFUSED}its validity window is not allowed"));
        }
        if claims.iat > at.saturating_add(CLOCK_SKEW_SECS) {
            return Err(format!(
                "{REFUSED}it was issued in the future (check the clocks)"
            ));
        }
        if at > claims.exp.saturating_add(CLOCK_SKEW_SECS) {
            return Err(format!("{REFUSED}it expired"));
        }
        Ok(parsed)
    }

    /// The issuer's key: an enrolled hub, or this host's own dashboard key
    /// for its own node. Read afresh each time, so removing a hub takes
    /// effect at once.
    fn trusted_key(issuer: &NodeId, own: &NodeId, paths: &TrustPaths) -> Result<String, String> {
        if issuer == own {
            return std::fs::read_to_string(paths.hub_public_key())
                .map(|key| key.trim().to_owned())
                .map_err(|_| format!("{REFUSED}this host has no hub key of its own"));
        }
        let trusted = TrustedHubs::load(&paths.trusted_hubs)
            .map_err(|error| format!("{REFUSED}the trusted hubs file is unreadable ({error})"))?;
        trusted
            .find(issuer)
            .map(|hub| hub.public_key.clone())
            .ok_or_else(|| {
                format!(
                    "{REFUSED}this host does not trust hub {issuer}; run `tend fleet trust-hub add` here"
                )
            })
    }
}

#[cfg(all(test, feature = "dashboard"))]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: TrustPaths,
        own: NodeId,
        hub: HubKey,
        hub_node: NodeId,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let paths = TrustPaths::in_dir(dir.path(), dir.path().join("host-id"));
        let own = crate::fleet::load_or_create_node_id(&paths.node_id).unwrap();
        let hub = HubKey::from_seed(7);
        let hub_node = NodeId::generate();
        TrustedHubs {
            hubs: vec![TrustedHub {
                node_id: hub_node.clone(),
                public_key: hub.public_key(),
                label: "hub".into(),
                added_at: 0,
            }],
        }
        .save(&paths.trusted_hubs)
        .unwrap();
        Fixture {
            _dir: dir,
            paths,
            own,
            hub,
            hub_node,
        }
    }

    fn input() -> FollowupInput {
        FollowupInput {
            session: "s-1".into(),
            dispatch_id: uuid::Uuid::new_v4().to_string(),
            text: "ship it".into(),
        }
    }

    fn claims(f: &Fixture, input: &FollowupInput, now: i64) -> Claims {
        Claims {
            v: VERSION,
            op: AttestedOp::Followup,
            jti: input.dispatch_id.clone(),
            issuer_node: f.hub_node.clone(),
            issuer_label: "jiun-mini".into(),
            audience_node: f.own.clone(),
            device_id: "dev_1".into(),
            device_label: "app:Muse#1".into(),
            owner: "owner@example.com".into(),
            scope: "operate".into(),
            iat: now,
            exp: now + LIFETIME_SECS,
            request_id: input.dispatch_id.clone(),
            session: Some(input.session.clone()),
            content_sha256: content_digest(&input.text),
            scope_sha256: None,
            decision: None,
            generation: None,
        }
    }

    fn now() -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }

    #[test]
    fn a_signed_followup_verifies_with_every_binding() {
        let f = fixture();
        let input = input();
        let att = f.hub.sign(&claims(&f, &input, now().unix_timestamp()));
        let (claims, verified) = verify(&att, &f.paths, now()).unwrap();
        check_followup(&claims, &input).unwrap();
        assert_eq!(verified.device_label, "app:Muse#1");
        assert!(verified.sender_line().contains("Fleet hub jiun-mini"));
        let request = followup_request(
            &input.dispatch_id,
            verified_followup_body(&verified, &input.text),
        );
        assert!(request.body.ends_with("ship it"));
        assert!(request.parent_request_id.is_none() && !request.allow_path_overlap);
    }

    #[test]
    fn tampering_or_misdirection_is_refused() {
        let f = fixture();
        let input = input();
        let at = now().unix_timestamp();
        let good = claims(&f, &input, at);
        let att = f.hub.sign(&good);
        let (claims, _) = verify(&att, &f.paths, now()).unwrap();
        let mut other_session = input.clone();
        other_session.session = "s-2".into();
        assert!(check_followup(&claims, &other_session).is_err());
        let mut text = input.clone();
        text.text.push('!');
        assert!(check_followup(&claims, &text).is_err());
        let mut dispatch = input.clone();
        dispatch.dispatch_id = uuid::Uuid::new_v4().to_string();
        assert!(check_followup(&claims, &dispatch).is_err());
        // Extra fields on the wire are refused outright.
        let extra = serde_json::json!({"session":"s-1","dispatch_id":input.dispatch_id,"text":"x","parent_request_id":"req_1"});
        assert!(serde_json::from_value::<FollowupInput>(extra).is_err());

        // A payload edited after signing.
        let mut forged = att.clone();
        let mut edited = good.clone();
        edited.session = Some("s-2".into());
        forged.payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&edited).unwrap());
        assert!(verify(&forged, &f.paths, now())
            .unwrap_err()
            .contains("signature"));

        // Another host's audience.
        let mut wrong = good.clone();
        wrong.audience_node = NodeId::generate();
        assert!(verify(&f.hub.sign(&wrong), &f.paths, now())
            .unwrap_err()
            .contains("another host"));

        // An untrusted key claiming the trusted hub's node.
        let stranger = HubKey::from_seed(9);
        assert!(verify(&stranger.sign(&good), &f.paths, now())
            .unwrap_err()
            .contains("signature"));

        // Expired, or a window longer than allowed.
        let mut old = good.clone();
        old.iat = at - 1000;
        old.exp = at - 900;
        assert!(verify(&f.hub.sign(&old), &f.paths, now())
            .unwrap_err()
            .contains("expired"));
        let mut long = good.clone();
        long.exp = at + MAX_LIFETIME_SECS + 10;
        assert!(verify(&f.hub.sign(&long), &f.paths, now()).is_err());

        // A device that does not hold operate.
        let mut decide = good;
        decide.scope = "decide".into();
        assert!(verify(&f.hub.sign(&decide), &f.paths, now()).is_err());
    }

    #[test]
    fn removing_a_hub_stops_it_at_once() {
        let f = fixture();
        let input = input();
        let att = f.hub.sign(&claims(&f, &input, now().unix_timestamp()));
        assert!(verify(&att, &f.paths, now()).is_ok());
        TrustedHubs::default().save(&f.paths.trusted_hubs).unwrap();
        assert!(verify(&att, &f.paths, now())
            .unwrap_err()
            .contains("does not trust hub"));
    }

    #[test]
    fn a_host_trusts_its_own_dashboard_key_for_its_own_node() {
        let f = fixture();
        let own_key = HubKey::load_or_create(&f.paths).unwrap();
        assert_eq!(
            HubKey::load_or_create(&f.paths).unwrap().public_key(),
            own_key.public_key(),
            "the key is created once"
        );
        let input = input();
        let mut local = claims(&f, &input, now().unix_timestamp());
        local.issuer_node = f.own.clone();
        assert!(verify(&own_key.sign(&local), &f.paths, now()).is_ok());
        // The enrolled hub's key does not speak for this node.
        assert!(verify(&f.hub.sign(&local), &f.paths, now()).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&f.paths.hub_key)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "the key is owner-only");
        }
    }

    #[test]
    fn an_approval_binds_request_decision_generation_note_and_key() {
        let f = fixture();
        let at = now().unix_timestamp();
        let ok = ApprovalInput {
            request_id: "req_1".into(),
            decision: ApprovalDecision::Approved,
            note: "Approved.".into(),
            generation: 3,
            submission_key: "key-1".into(),
        };
        let claims = Claims {
            op: AttestedOp::Approval,
            jti: ok.submission_key.clone(),
            request_id: ok.request_id.clone(),
            session: None,
            content_sha256: content_digest(&ok.note),
            scope_sha256: Some(approval_scope(
                ok.status(),
                ok.decision,
                Some(ok.generation),
            )),
            decision: Some(ok.decision),
            generation: Some(ok.generation),
            ..claims(&f, &input(), at)
        };
        let (claims, verified) = verify(&f.hub.sign(&claims), &f.paths, now()).unwrap();
        check_approval(&claims, &ok).unwrap();
        let bad = vec![
            ApprovalInput {
                request_id: "req_2".into(),
                ..ok.clone()
            },
            ApprovalInput {
                decision: ApprovalDecision::Declined,
                ..ok.clone()
            },
            ApprovalInput {
                generation: 4,
                ..ok.clone()
            },
            ApprovalInput {
                note: "Approved!".into(),
                ..ok.clone()
            },
            ApprovalInput {
                submission_key: "key-2".into(),
                ..ok.clone()
            },
        ];
        for input in bad {
            assert!(check_approval(&claims, &input).is_err());
        }
        assert!(check_followup(&claims, &input()).is_err());
        // A retry under a fresh envelope is the same decision.
        let mut later = verified.clone();
        later.verified_at += time::Duration::seconds(30);
        assert_eq!(later, verified);
    }

    fn seen() -> person::PersonAction {
        person::PersonAction::Seen {
            request_id: "req_1".into(),
            surface: "web".into(),
        }
    }

    fn person_claims(f: &Fixture, at: i64) -> person::PersonClaims {
        person::PersonClaims {
            v: VERSION,
            op: person::PersonOp::Cleanup,
            jti: uuid::Uuid::new_v4().to_string(),
            issuer_node: f.hub_node.clone(),
            issuer_label: "hub".into(),
            audience_node: f.own.clone(),
            iat: at,
            exp: at + LIFETIME_SECS,
            kind: person::PersonActionKind::Seen,
            credential: crate::collaboration::ApprovalCredential::OperatorSession,
            actor: "web:operator".into(),
            device_id: None,
            scope: None,
            action_sha256: content_digest(&seen().encode()),
        }
    }

    /// Follow-ups take this host's own key; a person's action needs a hub
    /// enrolled here.
    #[test]
    fn a_persons_action_needs_an_enrolled_hub_not_this_hosts_own_key() {
        let f = fixture();
        let at = now().unix_timestamp();
        let good = person_claims(&f, at);
        assert!(verify_person(&f.hub.sign_person(&good), &f.paths, now()).is_ok());

        let own_key = HubKey::load_or_create(&f.paths).unwrap();
        let mut own = good;
        own.issuer_node = f.own.clone();
        let error = verify_person(&own_key.sign_person(&own), &f.paths, now()).unwrap_err();
        assert!(error.contains("does not sign for its own cards"), "{error}");
        // The existing operations are unchanged.
        let mut followup = claims(&f, &input(), at);
        followup.issuer_node = f.own.clone();
        assert!(verify(&own_key.sign(&followup), &f.paths, now()).is_ok());
    }

    #[test]
    fn a_followup_and_a_persons_action_never_read_as_each_other() {
        let f = fixture();
        let at = now().unix_timestamp();
        let followup = f.hub.sign(&claims(&f, &input(), at));
        let error = verify_person(&followup, &f.paths, now()).unwrap_err();
        assert!(error.contains("claims do not parse"), "{error}");
        let cleanup = f.hub.sign_person(&person_claims(&f, at));
        let error = verify(&cleanup, &f.paths, now()).unwrap_err();
        assert!(error.contains("claims do not parse"), "{error}");
    }

    #[test]
    fn an_attestation_from_the_future_is_refused_beyond_the_clock_skew() {
        let f = fixture();
        let now = now();
        let at = now.unix_timestamp();
        let within = person_claims(&f, at + CLOCK_SKEW_SECS);
        assert!(verify_person(&f.hub.sign_person(&within), &f.paths, now).is_ok());
        let beyond = person_claims(&f, at + CLOCK_SKEW_SECS + 1);
        let error = verify_person(&f.hub.sign_person(&beyond), &f.paths, now).unwrap_err();
        assert!(error.contains("issued in the future"), "{error}");
        let beyond = claims(&f, &input(), at + CLOCK_SKEW_SECS + 1);
        let error = verify(&f.hub.sign(&beyond), &f.paths, now).unwrap_err();
        assert!(error.contains("issued in the future"), "{error}");
    }

    #[test]
    fn labels_are_one_bounded_line() {
        assert_eq!(clean_label("a\nb\u{7}"), "a b");
        assert_eq!(clean_label(&"x".repeat(500)).len(), MAX_LABEL_CHARS);
        assert_eq!(clean_label("  "), "unnamed");
    }
}
