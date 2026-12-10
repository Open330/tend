//! External participants: agents and people from outside the Fleet that an
//! owner lets work on one unit, through one engagement at a time.
//!
//! An external participant is **not the owner and not an owner's device**.
//! Its credentials live in their own store (`external.sqlite3`), carry their
//! own prefixes (`tex_`/`ter_`, [`tokens`]) and pass their own validator
//! ([`External::authenticate`]); a device token (`tdv_`) is refused here and
//! an external token is refused on every device route (its prefix is not
//! `tdv_`). Authority is never ambient: every external action goes through
//! [`External::engagement_for`], which re-checks the engagement, its host,
//! its Work and the action each time, and refuses the moment the engagement
//! is revoked or expired.
//!
//! This is stream A of the external-operators P1 contract ("A. 신원과
//! 참여"). It owns identity, engagements, credentials and mutation keys, and
//! the owner CLI (`tend external …`). The mailbox endpoint (stream B) and
//! the `ext_*` MCP tools and outgoing approvals (stream C) build on the
//! three functions this module exposes: [`External::authenticate`],
//! [`External::engagement_for`] and [`External::remember_mutation`].
//!
//! The authentication and engagement surface ([`External::authenticate`],
//! [`External::engagement_for`], [`External::remember_mutation`],
//! [`External::record_mutation`], [`ExternalPrincipal`], [`EngagementError`],
//! [`Mutation`]) has its first non-test caller in stream C (the `ext_*` MCP
//! tools); until that lands only the tests exercise it, so the whole module
//! allows dead code rather than scatter the stream-C contract surface with
//! per-item annotations. The owner-admin and OAuth paths wired in this PR
//! (participants, engagements, credentials, revoke, refresh) are reached.
#![allow(dead_code)]

mod storage;
#[cfg(test)]
mod tests;
mod tokens;

pub(in crate::dashboard) use routes::admin_routes as external_admin_routes;
pub(in crate::dashboard) use tokens::RefreshKey;

mod routes;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokens::RefreshState;

/// Participant storage path under the data dir. Owner-only, beside the
/// device store but never mixed with it.
const DEFAULT_STORAGE_PATH: &str = "tend/dashboard-external/external.sqlite3";

/// Default engagement budgets and input level (owner decision, 2026-12-10).
pub(in crate::dashboard) const DEFAULT_MAX_CONCURRENT: i64 = 3;
pub(in crate::dashboard) const DEFAULT_STORAGE_BYTES: i64 = 50 * 1024 * 1024;

const MAX_NAME_CHARS: usize = 64;
const MAX_PARTICIPANTS: usize = 64;

/// A credential family stops working this long after it was first issued,
/// even if refreshed the whole time — the same cap devices use, so a leaked
/// `ter_` cannot outlive its participant forever. The owner revoking the
/// participant ends it sooner.
const MAX_LIFETIME: i64 = 90 * 24 * 3600;
/// A credential family stops working after this long without a refresh.
const IDLE_EXPIRY: i64 = 30 * 24 * 3600;
/// The longest an engagement may be opened for (its expiry is clamped to
/// now + this), and it must be in the future.
pub(in crate::dashboard) const MAX_ENGAGEMENT_SECONDS: i64 = 90 * 24 * 3600;
/// A mutation key's longest accepted length (bytes).
pub(in crate::dashboard) const MAX_MUTATION_KEY_LEN: usize = 256;
/// A mutation result's longest accepted length (bytes); a `/mcp` body is
/// capped at 64 KiB upstream, so a recorded inline result cannot exceed it.
pub(in crate::dashboard) const MAX_MUTATION_RESULT_BYTES: usize = 64 * 1024;
/// At most this many mutation keys per engagement, so a participant cannot
/// grow the table without bound; keys are purged when the engagement closes.
const MAX_MUTATIONS_PER_ENGAGEMENT: usize = 10_000;
/// How long a mutation reservation (a key reserved but whose result was never
/// recorded) blocks a retry before it is treated as abandoned. The op that
/// reserved it crashed between reserve and record; past this the next caller
/// re-reserves atomically (one fresh reservation replaces the stale one), so a
/// crash never wedges a key forever. Longer than any single op should run.
const RESERVATION_TTL: i64 = 10 * 60;

fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

/// When an access token minted at `at` for a family first issued at
/// `created_at` stops working: one [`tokens::ACCESS_TTL`], or less when the
/// family's [`MAX_LIFETIME`] ends sooner. The token never outlives the
/// family.
fn access_until(at: i64, created_at: i64) -> i64 {
    (at + tokens::ACCESS_TTL).min(created_at.saturating_add(MAX_LIFETIME))
}

/// A participant's kind: an agent in its own VM, or an invited person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum ParticipantKind {
    Agent,
    Human,
}

impl ParticipantKind {
    pub(in crate::dashboard) fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
        }
    }

    fn from_stored(value: &str) -> Self {
        match value {
            "human" => Self::Human,
            _ => Self::Agent,
        }
    }
}

/// What may go out to an external participant as a Work's input (owner
/// decision, 2026-12-10). The ladder is ordered: a wider level is a strict
/// superset. `private_repo` must be turned on deliberately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum InputLevel {
    /// Only the repository URL and the baseline commit.
    Repo,
    /// Also file excerpts the agent chose. The default.
    #[default]
    Excerpts,
    /// A private-repository access grant, given deliberately.
    PrivateRepo,
}

impl InputLevel {
    pub(in crate::dashboard) fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Excerpts => "excerpts",
            Self::PrivateRepo => "private_repo",
        }
    }

    /// Parse an owner-supplied or stored level; the default is `excerpts`.
    pub(in crate::dashboard) fn from_stored(value: &str) -> Self {
        match value {
            "repo" => Self::Repo,
            "private_repo" => Self::PrivateRepo,
            _ => Self::Excerpts,
        }
    }
}

/// An action an engagement may allow. The owner opens an engagement with a
/// set of these; every external op names the one it needs, and
/// [`External::engagement_for`] refuses if the engagement does not allow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum Action {
    /// A back-and-forth message or question thread.
    Converse,
    /// A text `TaskReport` result.
    TextResult,
    /// A patch result (P2; allowed in an engagement from P1 but no tool
    /// uploads a patch until stream C's `ext_patch`).
    Patch,
}

impl Action {
    pub(in crate::dashboard) fn as_str(self) -> &'static str {
        match self {
            Self::Converse => "converse",
            Self::TextResult => "text_result",
            Self::Patch => "patch",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "converse" => Some(Self::Converse),
            "text_result" => Some(Self::TextResult),
            "patch" => Some(Self::Patch),
            _ => None,
        }
    }

    /// Parse an owner-supplied action name (the admin route's body). Same
    /// spelling the stored form uses: `converse`, `text_result`, `patch`.
    pub(in crate::dashboard) fn parse_public(value: &str) -> Option<Self> {
        Self::parse(value)
    }

    /// A comma-separated stored set, in a stable order, deduplicated.
    fn to_stored(actions: &[Action]) -> String {
        let mut names: Vec<&str> = [Self::Converse, Self::TextResult, Self::Patch]
            .into_iter()
            .filter(|a| actions.contains(a))
            .map(Self::as_str)
            .collect();
        names.dedup();
        names.join(",")
    }

    fn from_stored(value: &str) -> Vec<Action> {
        value.split(',').filter_map(Self::parse).collect()
    }
}

/// A registered external participant, as the owner lists it. Revoked ones
/// are kept (the audit trail), with `revoked_at` set.
#[derive(Debug, Clone, Serialize)]
pub(in crate::dashboard) struct Participant {
    pub id: String,
    pub name: String,
    pub kind: ParticipantKind,
    /// The remote MCP client reference this participant was approved for (a
    /// short hash of its `client_id`); the owner sees which client it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
}

/// One engagement: a participant × one Work × one host × expiry × allowed
/// actions × input level × budgets.
#[derive(Debug, Clone, Serialize)]
pub(in crate::dashboard) struct Engagement {
    pub id: String,
    pub participant_id: String,
    pub host_node: String,
    pub workspace_id: String,
    pub work_id: String,
    pub expires_at: i64,
    pub actions: Vec<Action>,
    pub input_level: InputLevel,
    pub max_concurrent: i64,
    pub storage_bytes: i64,
    /// Who opened it (an owner credential label).
    pub created_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
}

impl Engagement {
    fn live(&self, at: i64) -> bool {
        self.revoked_at.is_none() && self.expires_at > at
    }
}

/// A credential (an issued token pair), kept by the SHA-256 of the current
/// access token. Never holds a token.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct Credential {
    pub token_hash: [u8; 32],
    pub participant_id: String,
    /// The remote MCP client reference the grant is bound to.
    pub client: String,
    pub refresh: RefreshState,
    /// When the access token stops working (unix seconds).
    pub access_expires_at: i64,
    pub created_at: i64,
}

/// What [`External::authenticate`] returns: the participant a live `tex_`
/// token names. Stream B keys its endpoint on this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) struct ExternalPrincipal {
    pub participant_id: String,
    pub name: String,
}

/// Why an engagement check refused. Every variant maps to a 401/403 the
/// external routes return; `engagement_for` is the single gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) enum EngagementError {
    /// No such engagement, or it belongs to another participant.
    Unknown,
    /// Revoked or expired: the next call is refused (401).
    Closed,
    /// Live, but does not allow the action asked for (403).
    ActionNotAllowed,
}

/// A recorded mutation key, mirrored in memory and persisted. `result` is
/// `None` while the op that reserved it is still running (a reservation), so
/// a concurrent retry sees it in flight instead of running a second time.
#[derive(Debug, Clone)]
struct MutationRow {
    engagement: String,
    op: String,
    key: String,
    payload_sha256: [u8; 32],
    result: Option<String>,
    created_at: i64,
}

/// What [`External::remember_mutation`] decided for a (engagement, op, key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) enum Mutation {
    /// First time for this key: it is reserved now; go ahead, then record
    /// the result with [`External::record_mutation`].
    Fresh,
    /// The same key and payload, but the earlier call is still running (its
    /// result is not recorded yet): the caller retries later rather than
    /// running the op a second time.
    InFlight,
    /// The same key with the same payload and a recorded result: return it,
    /// without doing the work again.
    Replay(String),
    /// The same key with a different payload: refuse.
    Conflict,
    /// The key is longer than [`MAX_MUTATION_KEY_LEN`], or the engagement
    /// already holds [`MAX_MUTATIONS_PER_ENGAGEMENT`] keys.
    Rejected,
}

/// Minting a credential for a just-approved participant: the tokens and
/// their lifetime.
#[derive(Debug)]
pub(in crate::dashboard) struct IssuedCredential {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

/// What [`External::resolve_participant`] found for an id or name.
#[derive(Debug, Clone)]
pub(in crate::dashboard) enum ParticipantResolve {
    One(Participant),
    /// A name that matches more than one live participant.
    Ambiguous,
    None,
}

/// What a refresh came to.
#[derive(Debug)]
pub(in crate::dashboard) enum Refresh {
    Issued {
        participant_id: String,
        access_token: String,
        refresh_token: String,
        expires_in: i64,
    },
    /// Unknown, malformed, expired, of a revoked participant, or of another
    /// client.
    Invalid,
    /// A replaced refresh token came back: a leak or a confused client. The
    /// family is voided.
    Reused,
    Storage(String),
}

#[derive(Default)]
struct Registry {
    participants: Vec<Participant>,
    engagements: Vec<Engagement>,
    credentials: Vec<Credential>,
    mutations: Vec<MutationRow>,
}

/// The external participant store and registry. One per dashboard.
pub(in crate::dashboard) struct External {
    /// Serializes the transitions that change which credentials exist
    /// (issuing, rotating, revoking) from check to durable write.
    transitions: Mutex<()>,
    registry: Mutex<Registry>,
    storage: Mutex<Option<Arc<storage::Storage>>>,
    path: Option<PathBuf>,
}

impl Default for External {
    fn default() -> Self {
        Self {
            transitions: Mutex::new(()),
            registry: Mutex::new(Registry::default()),
            storage: Mutex::new(None),
            path: None,
        }
    }
}

fn clean_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != '#')
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "participant".into()
    } else {
        cleaned.to_owned()
    }
}

impl External {
    /// An in-memory store (embedding callers and tests).
    #[must_use]
    pub(in crate::dashboard) fn memory() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// A store persisted at `path` (default: the XDG data directory). An
    /// existing store is opened now; a missing one is created at the first
    /// write, so a daemon that registers nothing writes nothing.
    pub(in crate::dashboard) async fn open(path: Option<PathBuf>) -> std::io::Result<Arc<Self>> {
        let path = path.or_else(|| crate::paths::data_dir().map(|d| d.join(DEFAULT_STORAGE_PATH)));
        let external = Arc::new(Self {
            transitions: Mutex::new(()),
            registry: Mutex::new(Registry::default()),
            storage: Mutex::new(None),
            path: path.clone(),
        });
        if let Some(path) = path.filter(|path| path.exists()) {
            let (storage, loaded) =
                tokio::task::spawn_blocking(move || storage::Storage::open(&path))
                    .await
                    .map_err(std::io::Error::other)??;
            *external.storage_slot() = Some(Arc::new(storage));
            let mut registry = external.registry();
            registry.participants = loaded.participants;
            registry.engagements = loaded.engagements;
            registry.credentials = loaded.credentials;
            registry.mutations = loaded.mutations;
        }
        Ok(external)
    }

    fn transition(&self) -> std::sync::MutexGuard<'_, ()> {
        self.transitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn storage_slot(&self) -> std::sync::MutexGuard<'_, Option<Arc<storage::Storage>>> {
        self.storage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The store, created on first use. `None` for an in-memory registry.
    fn storage(&self) -> std::io::Result<Option<Arc<storage::Storage>>> {
        let mut slot = self.storage_slot();
        if slot.is_none() {
            if let Some(path) = &self.path {
                let (storage, _) = storage::Storage::open(path)?;
                *slot = Some(Arc::new(storage));
            }
        }
        Ok(slot.clone())
    }

    // ---- The three contract functions (streams B and C build on these) ----

    /// The participant a `Bearer tex_…` header names, if its token is live
    /// (not expired, its participant not revoked). A device token (`tdv_`)
    /// or anything without the `tex_` prefix is refused before any lookup,
    /// so a device token can never authenticate as an external participant.
    pub(in crate::dashboard) fn authenticate(
        &self,
        bearer: Option<&str>,
    ) -> Option<ExternalPrincipal> {
        let token = bearer?.strip_prefix("Bearer ")?;
        if !token.starts_with(tokens::ACCESS_PREFIX) {
            return None;
        }
        let hash = tokens::sha256(token);
        let at = now_unix();
        let registry = self.registry();
        let credential = registry
            .credentials
            .iter()
            .find(|credential| tokens::same(&credential.token_hash, &hash))?;
        if at >= credential.access_expires_at {
            return None;
        }
        // A family past its lifetime no longer authenticates, even mid-token.
        if at >= credential.created_at.saturating_add(MAX_LIFETIME) {
            return None;
        }
        let participant = registry
            .participants
            .iter()
            .find(|p| p.id == credential.participant_id)?;
        if participant.revoked_at.is_some() {
            return None;
        }
        Some(ExternalPrincipal {
            participant_id: participant.id.clone(),
            name: participant.name.clone(),
        })
    }

    /// The engagement `engagement_id` names, if it belongs to `principal`,
    /// is bound to the host and Work the action targets, is live, and allows
    /// `op`. Every external action calls this single gate; a revoked or
    /// expired engagement is [`EngagementError::Closed`] (the next call is
    /// refused), and an action the engagement does not allow is
    /// [`EngagementError::ActionNotAllowed`]. The host/Work binding stops a
    /// participant from using an engagement opened for Work A to act on
    /// Work B: a mismatch is [`EngagementError::Unknown`] (indistinguishable
    /// from a missing engagement), so it leaks nothing.
    pub(in crate::dashboard) fn engagement_for(
        &self,
        principal: &ExternalPrincipal,
        engagement_id: &str,
        op: Action,
        expected_host: &str,
        expected_workspace: &str,
        expected_work: &str,
    ) -> Result<Engagement, EngagementError> {
        let at = now_unix();
        let registry = self.registry();
        let engagement = registry
            .engagements
            .iter()
            .find(|e| e.id == engagement_id)
            .ok_or(EngagementError::Unknown)?;
        if engagement.participant_id != principal.participant_id {
            // Not this participant's engagement: indistinguishable from one
            // that does not exist, so it leaks nothing.
            return Err(EngagementError::Unknown);
        }
        // The engagement is pinned to one host and one Work; an action for
        // any other target does not belong to it.
        if engagement.host_node != expected_host
            || engagement.workspace_id != expected_workspace
            || engagement.work_id != expected_work
        {
            return Err(EngagementError::Unknown);
        }
        if !engagement.live(at) {
            return Err(EngagementError::Closed);
        }
        if !engagement.actions.contains(&op) {
            return Err(EngagementError::ActionNotAllowed);
        }
        Ok(engagement.clone())
    }

    /// Decide what to do with a mutation key before acting on it, and
    /// **reserve it atomically** so a concurrent same-key call cannot also
    /// run: [`Mutation::Fresh`] to the first caller only (a reservation is
    /// written before this returns), [`Mutation::InFlight`] while that first
    /// call is still running, [`Mutation::Replay`] with the earlier result
    /// once it has recorded one, and [`Mutation::Conflict`] when the same key
    /// comes back with a different payload. The whole check-then-reserve runs
    /// under the transition lock, so two callers in this one daemon can never
    /// both get `Fresh` for one key. On a store error the op is refused
    /// (`Conflict`) so nothing runs without a durable reservation. A pending
    /// reservation whose result is never recorded (the op crashed between
    /// reserve and record) blocks retries only until [`RESERVATION_TTL`];
    /// after that the next caller re-reserves it (`Fresh`), so a crash never
    /// wedges a key forever. Works the same in memory (the mirror dedupes) and
    /// on disk (the mirror is persisted).
    pub(in crate::dashboard) fn remember_mutation(
        &self,
        engagement_id: &str,
        op: Action,
        key: &str,
        payload: &[u8],
    ) -> Mutation {
        self.remember_mutation_at(engagement_id, op, key, payload, now_unix())
    }

    /// [`Self::remember_mutation`] with the clock passed in, so a test can
    /// place a reservation in the past and prove the TTL re-reserve without
    /// sleeping. A pending reservation (`result` still `None`) older than
    /// [`RESERVATION_TTL`] is abandoned: the op that reserved it crashed
    /// between reserve and record, so the next caller re-reserves it
    /// atomically and gets `Fresh` — still exactly one `Fresh` per *live*
    /// reservation, since the whole check-then-reserve holds the transition
    /// lock.
    fn remember_mutation_at(
        &self,
        engagement_id: &str,
        op: Action,
        key: &str,
        payload: &[u8],
        at: i64,
    ) -> Mutation {
        if key.len() > MAX_MUTATION_KEY_LEN {
            return Mutation::Rejected;
        }
        let payload_sha256 = tokens::sha256_bytes(payload);
        let _transition = self.transition();
        // Classify against the authoritative in-memory mirror.
        {
            let registry = self.registry();
            if let Some(row) = registry
                .mutations
                .iter()
                .find(|m| m.engagement == engagement_id && m.op == op.as_str() && m.key == key)
            {
                match &row.result {
                    // A recorded result replays (same payload) or conflicts.
                    Some(result) => {
                        if tokens::same(&row.payload_sha256, &payload_sha256) {
                            return Mutation::Replay(result.clone());
                        }
                        return Mutation::Conflict;
                    }
                    // A pending reservation. While it is live (within the
                    // TTL) a different payload is a real conflict — two
                    // operations are claiming one idempotency key at once —
                    // and the same payload is in flight. Past the TTL it is
                    // abandoned (the op that reserved it crashed before
                    // recording), and this caller re-reserves it below,
                    // whatever the payload.
                    None => {
                        if at - row.created_at < RESERVATION_TTL {
                            if tokens::same(&row.payload_sha256, &payload_sha256) {
                                return Mutation::InFlight;
                            }
                            return Mutation::Conflict;
                        }
                    }
                }
            } else if registry
                .mutations
                .iter()
                .filter(|m| m.engagement == engagement_id)
                .count()
                >= MAX_MUTATIONS_PER_ENGAGEMENT
            {
                return Mutation::Rejected;
            }
        }
        // Reserve durably, then mirror: the reservation exists before Fresh
        // is returned, so the next caller sees InFlight or the result. A
        // re-reserve of an abandoned key overwrites it (same primary key).
        let storage = match self.storage() {
            Ok(storage) => storage,
            Err(error) => {
                tracing::warn!(%error, "external mutation store failed");
                return Mutation::Conflict;
            }
        };
        if let Some(storage) = &storage {
            if let Err(error) =
                storage.reserve_mutation(engagement_id, op.as_str(), key, &payload_sha256, at)
            {
                tracing::warn!(%error, "external mutation reserve failed");
                return Mutation::Conflict;
            }
        }
        {
            let mut registry = self.registry();
            if let Some(row) = registry
                .mutations
                .iter_mut()
                .find(|m| m.engagement == engagement_id && m.op == op.as_str() && m.key == key)
            {
                // Take over the abandoned reservation in place.
                row.payload_sha256 = payload_sha256;
                row.result = None;
                row.created_at = at;
            } else {
                registry.mutations.push(MutationRow {
                    engagement: engagement_id.to_owned(),
                    op: op.as_str().to_owned(),
                    key: key.to_owned(),
                    payload_sha256,
                    result: None,
                    created_at: at,
                });
            }
        }
        Mutation::Fresh
    }

    /// Record a reserved mutation's result, so a later retry with the same
    /// key replays it. Call only after [`Mutation::Fresh`]. A result over
    /// [`MAX_MUTATION_RESULT_BYTES`] is refused.
    pub(in crate::dashboard) fn record_mutation(
        &self,
        engagement_id: &str,
        op: Action,
        key: &str,
        result: &str,
    ) -> std::io::Result<()> {
        if result.len() > MAX_MUTATION_RESULT_BYTES {
            return Err(std::io::Error::other("external mutation result too large"));
        }
        let _transition = self.transition();
        if let Some(storage) = self.storage()? {
            storage.record_mutation(engagement_id, op.as_str(), key, result)?;
        }
        if let Some(row) = self
            .registry()
            .mutations
            .iter_mut()
            .find(|m| m.engagement == engagement_id && m.op == op.as_str() && m.key == key)
        {
            row.result = Some(result.to_owned());
        }
        Ok(())
    }

    // ---- Approval (the OAuth path mints credentials through these) ----

    /// Register a participant from an approved external authorization, and
    /// mint its first credential. `client` is the remote MCP client
    /// reference the grant is bound to. One call at the end of the approval;
    /// returns the participant and its token pair.
    pub(in crate::dashboard) fn approve_participant(
        &self,
        name: &str,
        kind: ParticipantKind,
        client: &str,
        refresh_key: &RefreshKey,
    ) -> std::io::Result<Option<(Participant, IssuedCredential)>> {
        let _transition = self.transition();
        if self
            .registry()
            .participants
            .iter()
            .filter(|p| p.revoked_at.is_none())
            .count()
            >= MAX_PARTICIPANTS
        {
            return Ok(None);
        }
        let at = now_unix();
        let participant = Participant {
            id: new_id("external_"),
            name: clean_name(name),
            kind,
            client: Some(client.to_owned()),
            created_at: at,
            revoked_at: None,
        };
        let (access_token, token_hash) = tokens::mint_access();
        let (refresh_token, refresh) = tokens::start_family(refresh_key, at);
        let credential = Credential {
            token_hash,
            participant_id: participant.id.clone(),
            client: client.to_owned(),
            refresh,
            access_expires_at: access_until(at, at),
            created_at: at,
        };
        // One transaction: a participant row never outlives a failed
        // credential write, and vice versa.
        if let Some(storage) = self.storage()? {
            storage.insert_participant_and_credential(&participant, &credential)?;
        }
        self.registry().participants.push(participant.clone());
        self.registry().credentials.push(credential);
        Ok(Some((
            participant,
            IssuedCredential {
                access_token,
                refresh_token,
                expires_in: tokens::ACCESS_TTL,
            },
        )))
    }

    /// Trade an external refresh token for a new pair. `client` is the
    /// client reference the token's grant is bound to (so one client's token
    /// is never redeemed by another). Mirrors the device refresh family.
    pub(in crate::dashboard) fn refresh(
        &self,
        refresh_token: &str,
        client: &str,
        key: &RefreshKey,
    ) -> Refresh {
        let Some((family, generation)) = tokens::parse_refresh(key, refresh_token) else {
            return Refresh::Invalid;
        };
        let (family_hash, hash) = (tokens::sha256(family), tokens::sha256(refresh_token));
        let _transition = self.transition();
        let at = now_unix();
        let (mut credential, revoked) = {
            let registry = self.registry();
            let Some(credential) = registry
                .credentials
                .iter()
                .find(|c| tokens::same(&c.refresh.family, &family_hash))
                .cloned()
            else {
                return Refresh::Invalid;
            };
            if credential.client != client {
                return Refresh::Invalid;
            }
            let revoked = registry
                .participants
                .iter()
                .find(|p| p.id == credential.participant_id)
                .is_none_or(|p| p.revoked_at.is_some());
            (credential, revoked)
        };
        if revoked {
            return Refresh::Invalid;
        }
        // A family past its lifetime, or idle too long, no longer refreshes.
        if at >= credential.created_at.saturating_add(MAX_LIFETIME)
            || at - credential.refresh.issued_at >= IDLE_EXPIRY
        {
            return Refresh::Invalid;
        }
        if generation < credential.refresh.generation {
            let retry = generation + 1 == credential.refresh.generation
                && at - credential.refresh.issued_at < tokens::REUSE_GRACE;
            if retry {
                return Refresh::Invalid;
            }
            // A replay: void the whole family. The deletion must be durable
            // before we treat the family as gone — if the store write fails
            // we fail closed (deny this call, keep the row), so a restart
            // never resurrects a family we only dropped in memory.
            match self.storage() {
                Ok(Some(storage)) => {
                    if let Err(error) = storage.delete_family(&family_hash) {
                        tracing::warn!(%error, "could not void a reused external family");
                        return Refresh::Storage(error.to_string());
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "external participant store failed");
                    return Refresh::Storage(error.to_string());
                }
            }
            self.registry()
                .credentials
                .retain(|c| !tokens::same(&c.refresh.family, &family_hash));
            return Refresh::Reused;
        }
        if generation != credential.refresh.generation
            || !tokens::same(&credential.refresh.hash, &hash)
        {
            return Refresh::Invalid;
        }
        let old_hash = credential.token_hash;
        let (access_token, token_hash) = tokens::mint_access();
        let (refresh_token_new, next) =
            tokens::mint_refresh(key, family, credential.refresh.generation + 1, at);
        let access_expires_at = access_until(at, credential.created_at);
        let participant_id = credential.participant_id.clone();
        credential.token_hash = token_hash;
        credential.refresh = next;
        credential.access_expires_at = access_expires_at;
        let stored = match self.storage() {
            Ok(Some(storage)) => storage.rotate_credential(&old_hash, &credential),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = stored {
            return Refresh::Storage(error.to_string());
        }
        if let Some(entry) = self
            .registry()
            .credentials
            .iter_mut()
            .find(|c| tokens::same(&c.token_hash, &old_hash))
        {
            *entry = credential;
        }
        Refresh::Issued {
            participant_id,
            access_token,
            refresh_token: refresh_token_new,
            expires_in: tokens::ACCESS_TTL,
        }
    }

    // ---- Owner admin (the CLI calls these through tendd IPC) ----

    /// Every participant, revoked ones included (the audit trail).
    pub(in crate::dashboard) fn participants(&self) -> Vec<Participant> {
        self.registry().participants.clone()
    }

    /// Resolve an id or name to one live participant. An exact id match wins
    /// (ids are unique). A name that matches more than one live participant
    /// is [`ParticipantResolve::Ambiguous`] — never silently the oldest, so a
    /// stale or orphaned duplicate can't be engaged or revoked by mistake.
    pub(in crate::dashboard) fn resolve_participant(&self, id_or_name: &str) -> ParticipantResolve {
        let registry = self.registry();
        if let Some(p) = registry
            .participants
            .iter()
            .find(|p| p.id == id_or_name && p.revoked_at.is_none())
        {
            return ParticipantResolve::One(p.clone());
        }
        let mut named = registry
            .participants
            .iter()
            .filter(|p| p.name == id_or_name && p.revoked_at.is_none());
        match (named.next(), named.next()) {
            (Some(p), None) => ParticipantResolve::One(p.clone()),
            (Some(_), Some(_)) => ParticipantResolve::Ambiguous,
            _ => ParticipantResolve::None,
        }
    }

    /// Revoke a participant: its credentials are deleted (the next call is
    /// 401) and its engagements are closed. `false` when no such live
    /// participant.
    pub(in crate::dashboard) fn revoke_participant(&self, id: &str) -> std::io::Result<bool> {
        let _transition = self.transition();
        let at = now_unix();
        let known = self
            .registry()
            .participants
            .iter()
            .any(|p| p.id == id && p.revoked_at.is_none());
        if !known {
            return Ok(false);
        }
        // The engagements this revoke closes; their mutation keys are purged.
        let closed: Vec<String> = self
            .registry()
            .engagements
            .iter()
            .filter(|e| e.participant_id == id)
            .map(|e| e.id.clone())
            .collect();
        if let Some(storage) = self.storage()? {
            storage.revoke_participant(id, at)?;
            storage.delete_engagement_mutations(&closed)?;
        }
        {
            let mut registry = self.registry();
            if let Some(p) = registry.participants.iter_mut().find(|p| p.id == id) {
                p.revoked_at = Some(at);
            }
            for e in registry
                .engagements
                .iter_mut()
                .filter(|e| e.participant_id == id && e.revoked_at.is_none())
            {
                e.revoked_at = Some(at);
            }
            registry.credentials.retain(|c| c.participant_id != id);
            registry
                .mutations
                .retain(|m| !closed.contains(&m.engagement));
        }
        Ok(true)
    }

    /// Open an engagement. `actions` is deduplicated and ordered on store.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::dashboard) fn open_engagement(
        &self,
        participant_id: &str,
        host_node: &str,
        workspace_id: &str,
        work_id: &str,
        expires_at: i64,
        actions: Vec<Action>,
        input_level: InputLevel,
        created_by: &str,
    ) -> std::io::Result<Option<Engagement>> {
        let _transition = self.transition();
        let live = self
            .registry()
            .participants
            .iter()
            .any(|p| p.id == participant_id && p.revoked_at.is_none());
        if !live {
            return Ok(None);
        }
        let engagement = Engagement {
            id: new_id("engagement_"),
            participant_id: participant_id.to_owned(),
            host_node: host_node.to_owned(),
            workspace_id: workspace_id.to_owned(),
            work_id: work_id.to_owned(),
            expires_at,
            actions,
            input_level,
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            storage_bytes: DEFAULT_STORAGE_BYTES,
            created_by: created_by.to_owned(),
            revoked_at: None,
        };
        if let Some(storage) = self.storage()? {
            storage.insert_engagement(&engagement)?;
        }
        self.registry().engagements.push(engagement.clone());
        Ok(Some(engagement))
    }

    /// Every engagement (revoked and expired ones included; the owner reads
    /// the whole trail).
    pub(in crate::dashboard) fn engagements(&self) -> Vec<Engagement> {
        self.registry().engagements.clone()
    }

    /// Revoke an engagement: its next call is 401. `false` when unknown or
    /// already closed.
    pub(in crate::dashboard) fn revoke_engagement(&self, id: &str) -> std::io::Result<bool> {
        let _transition = self.transition();
        let at = now_unix();
        let known = self
            .registry()
            .engagements
            .iter()
            .any(|e| e.id == id && e.revoked_at.is_none());
        if !known {
            return Ok(false);
        }
        if let Some(storage) = self.storage()? {
            storage.revoke_engagement(id, at)?;
            storage.delete_engagement_mutations(&[id.to_owned()])?;
        }
        {
            let mut registry = self.registry();
            if let Some(e) = registry.engagements.iter_mut().find(|e| e.id == id) {
                e.revoked_at = Some(at);
            }
            registry.mutations.retain(|m| m.engagement != id);
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn age_tokens(&self, participant_id: &str, seconds: i64) {
        for c in self
            .registry()
            .credentials
            .iter_mut()
            .filter(|c| c.participant_id == participant_id)
        {
            c.access_expires_at -= seconds;
            c.refresh.issued_at -= seconds;
        }
    }

    /// Pretend the family was first issued `seconds` ago (ages `created_at`
    /// only), to reach the max-lifetime cap without touching the idle clock.
    #[cfg(test)]
    pub(in crate::dashboard) fn age_created(&self, participant_id: &str, seconds: i64) {
        for c in self
            .registry()
            .credentials
            .iter_mut()
            .filter(|c| c.participant_id == participant_id)
        {
            c.created_at -= seconds;
        }
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn expire_engagement(&self, id: &str, seconds: i64) {
        if let Some(e) = self.registry().engagements.iter_mut().find(|e| e.id == id) {
            e.expires_at -= seconds;
        }
    }

    /// [`Self::remember_mutation`] at an explicit clock, for a deterministic
    /// TTL test (reserve in the past, prove the re-reserve) without sleeping.
    #[cfg(test)]
    pub(in crate::dashboard) fn remember_mutation_at_test(
        &self,
        engagement_id: &str,
        op: Action,
        key: &str,
        payload: &[u8],
        at: i64,
    ) -> Mutation {
        self.remember_mutation_at(engagement_id, op, key, payload, at)
    }
}
