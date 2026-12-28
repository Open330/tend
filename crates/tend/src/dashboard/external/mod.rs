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

pub(in crate::dashboard) mod routes;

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

/// How often the production expiry sweep runs. An engagement that expires
/// while the daemon is up has its mutation keys and results purged within one
/// of these, not held until the next restart.
const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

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
    /// Lenient on purpose: it reads values this daemon wrote, so an unknown
    /// one (a newer level written by a future version) folds to the safe
    /// default rather than failing a reload. Owner input goes through
    /// [`Self::parse_public`], which rejects an unknown value instead.
    pub(in crate::dashboard) fn from_stored(value: &str) -> Self {
        match value {
            "repo" => Self::Repo,
            "private_repo" => Self::PrivateRepo,
            _ => Self::Excerpts,
        }
    }

    /// Parse an owner-supplied level strictly: an unknown spelling is `None`
    /// (the route answers 400), never silently the default — asking for
    /// `Repo` must not quietly grant `excerpts` (which shares more).
    pub(in crate::dashboard) fn parse_public(value: &str) -> Option<Self> {
        match value {
            "repo" => Some(Self::Repo),
            "excerpts" => Some(Self::Excerpts),
            "private_repo" => Some(Self::PrivateRepo),
            _ => None,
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

    /// The stored set, strictly: any name this build cannot read is
    /// reported (`true`) rather than dropped, so an unreadable permission is
    /// never taken for a denial. An empty value is the empty set.
    fn from_stored(value: &str) -> (Vec<Action>, bool) {
        let mut unreadable = false;
        let actions = value
            .split(',')
            .filter(|name| !name.is_empty())
            .filter_map(|name| {
                let action = Self::parse(name);
                unreadable |= action.is_none();
                action
            })
            .collect();
        (actions, unreadable)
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
    /// The paired device this participant is linked to, when the owner gave
    /// an existing device the external role (`tend external link`). Such a
    /// participant has no `tex_` credential of its own: it acts only through
    /// that device's token, and only while the device stays paired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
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
    /// The stored action set held a name this build cannot read: an action
    /// missing from `actions` may then be one it allows, so its absence is
    /// no denial ([`EngagementError::Unreadable`]).
    #[serde(skip)]
    pub actions_unreadable: bool,
    /// The stored input level is one this build cannot read (`input_level`
    /// holds the display default): nothing is sent or refused on it.
    #[serde(skip)]
    pub input_level_unreadable: bool,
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
    /// The paired device whose token made this call, when the participant is
    /// linked to a device (`tend external link`); `None` for a `tex_` token.
    pub via_device: Option<String>,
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
    /// The action is not among the ones read, but the stored set held one
    /// this build cannot read: not a denial, so nothing is refused for it.
    Unreadable,
}

/// A recorded mutation key, mirrored in memory and persisted. `result` is
/// `None` while the op that reserved it is still running (a reservation), so
/// a concurrent retry sees it in flight instead of running a second time.
/// `reservation` is a per-key generation bumped on every (re-)reserve: the
/// caller that reserved holds that number and [`External::record_mutation`]
/// writes a result only if it still matches, so a slow call that finished
/// after its reservation expired and was taken over cannot write its result
/// into the newer reservation.
#[derive(Debug, Clone)]
struct MutationRow {
    engagement: String,
    op: String,
    key: String,
    payload_sha256: [u8; 32],
    result: Option<String>,
    reservation: u64,
    created_at: i64,
}

/// What [`External::remember_mutation`] decided for a (engagement, op, key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) enum Mutation {
    /// First time for this key (or a re-reserve of an abandoned one): it is
    /// reserved now; go ahead, then record the result with
    /// [`External::record_mutation`], passing back this reservation token so
    /// a result from a superseded call is not written.
    Fresh(u64),
    /// The same key and payload, but the earlier call is still running (its
    /// result is not recorded yet): the caller retries later rather than
    /// running the op a second time.
    InFlight,
    /// The same key with the same payload and a recorded result: return it,
    /// without doing the work again.
    Replay(String),
    /// The same key with a different payload: refuse.
    Conflict,
    /// The engagement is no longer live (revoked or expired). A mutation key
    /// is never reserved or recreated for a dead engagement, so a slow call
    /// that passed authorization before a revoke cannot resurrect a purged
    /// key. The caller answers as it would any closed engagement (401).
    Closed,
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

/// Why [`External::link_device`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::dashboard) enum LinkRefusal {
    /// The device already has a live linked participant.
    AlreadyLinked,
    /// The live participant cap is reached.
    Full,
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
    /// A globally monotonic reservation generation. Every reservation draws
    /// `seq + 1` and advances this; it is **never** restarted per key, so a
    /// completion holding an older generation can never match a newer
    /// reservation — not even one on a key that was purged and recreated. Its
    /// high-water mark is persisted (see [`storage::Storage::reserve_mutation`])
    /// and reloaded at open, so a restart keeps drawing larger numbers.
    reservation_seq: u64,
    /// Refresh families a replay condemned but whose durable tombstone did not
    /// land yet. Keyed by the family's SHA-256. The credential rows stay in
    /// memory (so the family is still *found*) but every refresh for a denied
    /// family is refused **and** re-attempts the durable tombstone write, so a
    /// transient store failure becomes recoverable without a restart: the void
    /// is retried on the next refresh until it is durable. A token in a denied
    /// family also stops authenticating at once (fail closed). Entries are
    /// dropped once the tombstone commits.
    denied_families: std::collections::HashSet<[u8; 32]>,
    /// Engagement ids whose revoke marker is **durably committed** (loaded with
    /// `revoked_at` from disk, or marked here after a successful marker write).
    /// Only these — plus engagements expired by time (`expires_at`, itself
    /// durable) — may have their mutation records deleted by the sweep or
    /// cleanup. An engagement revoked only *in memory* (its marker write
    /// failed) is denied in memory but is **not** here, so its durable replay
    /// protection is never erased while the grant is still active on disk: a
    /// restart before a successful retry reloads the grant *and* its idempotency
    /// records, so a retried mutation still replays instead of running again.
    durable_revoked_engagements: std::collections::HashSet<String>,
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
            let seq = storage.load_reservation_seq()?;
            *external.storage_slot() = Some(Arc::new(storage));
            let mut registry = external.registry();
            registry.participants = loaded.participants;
            registry.engagements = loaded.engagements;
            registry.credentials = loaded.credentials;
            registry.mutations = loaded.mutations;
            // The reservation sequence is at least the largest generation any
            // loaded row carries, and at least the persisted high-water mark,
            // so the next generation drawn is strictly larger than any already
            // used (even if the persisted sequence somehow lagged).
            let loaded_max = registry
                .mutations
                .iter()
                .map(|m| m.reservation)
                .max()
                .unwrap_or(0);
            registry.reservation_seq = seq.max(loaded_max);
            // Any engagement loaded with `revoked_at` set was marked revoked on
            // disk, so its revoke is durably committed: it is eligible for
            // mutation-record cleanup.
            registry.durable_revoked_engagements = registry
                .engagements
                .iter()
                .filter(|e| e.revoked_at.is_some())
                .map(|e| e.id.clone())
                .collect();
        }
        // A startup sweep: an engagement that expired while the daemon was
        // down leaves its mutation keys and results behind, which this drops
        // (both in memory and durably) so expired result data does not pile
        // up across restarts.
        external.sweep_expired_mutations();
        Ok(external)
    }

    /// Run the expiry sweep on a timer for the life of the dashboard. Startup
    /// alone is not enough: an engagement that expires *while the daemon runs*
    /// would keep its result rows (counting against the budget) until the next
    /// restart. This drops them within one [`SWEEP_INTERVAL`] of expiry and, in
    /// the same tick, terminally closes the open mailbox requests of every
    /// time-expired engagement through `collaboration`, so an expired engagement
    /// can no longer receive an already-approved owner answer. The returned
    /// worker stops the task when it is dropped (on every exit).
    #[must_use]
    pub(in crate::dashboard) fn spawn_sweep(
        self: &Arc<Self>,
        collaboration: Arc<crate::collaboration::CollaborationStore>,
    ) -> crate::dashboard::push::Worker {
        let external = Arc::clone(self);
        crate::dashboard::push::Worker::new(tokio::spawn(async move {
            let mut interval = tokio::time::interval(SWEEP_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The first tick fires immediately; the startup sweep already ran,
            // so skip it and wait a full interval before the first periodic one.
            interval.tick().await;
            loop {
                interval.tick().await;
                let external = Arc::clone(&external);
                // The sweep takes the transition lock and may touch SQLite;
                // keep it off the async runtime's worker thread.
                let endpoints = tokio::task::spawn_blocking(move || {
                    external.sweep_expired_mutations();
                    external.expired_endpoints()
                })
                .await
                .unwrap_or_default();
                // Close the open mailbox requests of time-expired engagements.
                // Best-effort: a close failure is logged and retried next tick
                // (the engagement stays expired, so it reappears in the list).
                for endpoint in endpoints {
                    if let Err(error) = collaboration
                        .close_external_endpoint(&endpoint, "engagement expired")
                        .await
                    {
                        tracing::warn!(%error, "closing an expired external endpoint failed");
                    }
                }
            }
        }))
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
        // A family a replay condemned (its durable void is pending) stops
        // authenticating at once, even though its credential row is kept in
        // memory for the pending-void retry. Fail closed.
        if registry
            .denied_families
            .contains(&credential.refresh.family)
        {
            return None;
        }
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
            via_device: None,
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
            return Err(if engagement.actions_unreadable {
                EngagementError::Unreadable
            } else {
                EngagementError::ActionNotAllowed
            });
        }
        Ok(engagement.clone())
    }

    /// Drop the mutation keys and results of every engagement that is no
    /// longer live (revoked or expired), in memory and durably. Expiry alone
    /// does not trigger a revoke, so without this an expired engagement's
    /// result rows would linger (up to the full storage budget) forever;
    /// called at startup, by the periodic production sweep, and whenever an
    /// expired engagement is next touched. Returns the number of engagements
    /// whose keys it purged (durably, where a store is attached).
    ///
    /// Durable-first: a stale engagement's in-memory rows are dropped **only
    /// after** their durable deletion succeeds. If the delete fails the rows
    /// stay in memory (still counting against the budget) so a later sweep
    /// retries them — the previous version dropped them regardless, which let
    /// result data linger on disk with nothing left in memory to find it.
    pub(in crate::dashboard) fn sweep_expired_mutations(&self) -> usize {
        let _transition = self.transition();
        let at = now_unix();
        // Engagements eligible for mutation-record cleanup: those expired by
        // time (`expires_at`, durable) OR durably revoked. An engagement
        // revoked only in memory (its marker write failed) is deliberately
        // EXCLUDED — deleting its durable replay records while the grant is
        // still active on disk would let a restart reload the grant without its
        // idempotency protection, so a retried completed mutation would run
        // again. Such an engagement's records wait until the revoke retry
        // commits the marker (which adds it to `durable_revoked_engagements`).
        let stale: Vec<String> = {
            let registry = self.registry();
            let cleanable = |id: &str, expires_at: i64| {
                expires_at <= at || registry.durable_revoked_engagements.contains(id)
            };
            let cleanable_ids: std::collections::HashSet<&str> = registry
                .engagements
                .iter()
                .filter(|e| cleanable(&e.id, e.expires_at))
                .map(|e| e.id.as_str())
                .collect();
            let mut ids: Vec<String> = registry
                .mutations
                .iter()
                .filter(|m| cleanable_ids.contains(m.engagement.as_str()))
                .map(|m| m.engagement.clone())
                .collect();
            ids.sort();
            ids.dedup();
            ids
        };
        if stale.is_empty() {
            return 0;
        }
        // Delete durably first; keep the in-memory rows for any engagement whose
        // durable delete failed, so the next sweep retries it and the budget
        // keeps counting its results until they are truly gone.
        let purged: Vec<String> = match self.storage() {
            Ok(Some(storage)) => stale
                .into_iter()
                .filter(|id| {
                    let ok = storage
                        .delete_engagement_mutations(std::slice::from_ref(id))
                        .is_ok();
                    if !ok {
                        tracing::warn!(
                            engagement = %id,
                            "could not purge expired external mutation keys; will retry"
                        );
                    }
                    ok
                })
                .collect(),
            // No store (in-memory registry) or the store is unavailable: there
            // is nothing durable to fail, so drop the in-memory rows directly.
            Ok(None) => stale,
            Err(error) => {
                tracing::warn!(%error, "external store unavailable during expiry sweep");
                return 0;
            }
        };
        if purged.is_empty() {
            return 0;
        }
        self.registry()
            .mutations
            .retain(|m| !purged.contains(&m.engagement));
        purged.len()
    }

    /// The mailbox endpoints of engagements that are no longer live — **expired
    /// by time OR durably revoked**. The periodic sweep closes their open
    /// mailbox requests through the collaboration store, so a dead engagement
    /// can no longer receive an already-approved owner answer (the owner-answer
    /// path refuses a non-open request). Revocation normally fences the endpoint
    /// at the revoke site, but a revoke committed while collaboration was
    /// disabled could not — this sweep closes those requests once the mailbox is
    /// back, idempotently (a close is a no-op once the requests are terminal).
    ///
    /// A revoke counts ONLY once it is durably committed (its marker is on disk,
    /// tracked in `durable_revoked_engagements`), never from the in-memory
    /// phase-one `revoked_at`: otherwise a revoke whose mailbox close failed and
    /// whose durable commit the route then refused (503) could still have its
    /// endpoint fenced here, leaving an active on-disk grant with a closed
    /// endpoint after a restart.
    pub(in crate::dashboard) fn expired_endpoints(&self) -> Vec<crate::collaboration::Participant> {
        let at = now_unix();
        let registry = self.registry();
        registry
            .engagements
            .iter()
            .filter(|e| e.expires_at <= at || registry.durable_revoked_engagements.contains(&e.id))
            .map(|e| crate::collaboration::Participant::external(&e.participant_id, &e.id))
            .collect()
    }

    /// Whether an engagement is over for good: expired, or durably revoked.
    /// Never for one that is unknown or only marked revoked in memory
    /// ([`Self::expired_endpoints`] says why).
    pub(in crate::dashboard) fn engagement_ended(&self, id: &str) -> bool {
        let at = now_unix();
        let registry = self.registry();
        registry.durable_revoked_engagements.contains(id)
            || registry
                .engagements
                .iter()
                .any(|e| e.id == id && e.expires_at <= at)
    }

    /// Bytes of recorded mutation results held for one engagement — what
    /// counts against its storage budget. A reservation (no result yet) is
    /// zero. Stream C checks this against the engagement's `storage_bytes`
    /// before recording a new result.
    pub(in crate::dashboard) fn engagement_result_bytes(&self, engagement_id: &str) -> i64 {
        self.registry()
            .mutations
            .iter()
            .filter(|m| m.engagement == engagement_id)
            .filter_map(|m| m.result.as_ref())
            .map(|r| i64::try_from(r.len()).unwrap_or(i64::MAX))
            .sum()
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
        // The generation to take for this reservation: the next value of the
        // global monotonic sequence. Never per-key, so a purged-and-recreated
        // key never reuses a generation an older completion still holds.
        let next_reservation;
        // Classify against the authoritative in-memory mirror.
        {
            let registry = self.registry();
            // A mutation key is only ever reserved for a live engagement. A
            // slow call that passed authorization before a revoke must not be
            // able to recreate a purged key: refuse the moment the engagement
            // is not live (revoked or expired), under this same lock.
            let live = registry
                .engagements
                .iter()
                .find(|e| e.id == engagement_id)
                .is_some_and(|e| e.live(at));
            if !live {
                return Mutation::Closed;
            }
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
            next_reservation = registry.reservation_seq.saturating_add(1);
        }
        // Reserve durably, then mirror: the reservation exists before Fresh
        // is returned, so the next caller sees InFlight or the result. A
        // re-reserve of an abandoned key overwrites it (same primary key) and
        // takes the next global reservation generation. The store advances the
        // persisted sequence in the same transaction, so a restart never
        // re-hands a generation already used.
        let storage = match self.storage() {
            Ok(storage) => storage,
            Err(error) => {
                tracing::warn!(%error, "external mutation store failed");
                return Mutation::Conflict;
            }
        };
        if let Some(storage) = &storage {
            if let Err(error) = storage.reserve_mutation(
                engagement_id,
                op.as_str(),
                key,
                &payload_sha256,
                next_reservation,
                at,
            ) {
                tracing::warn!(%error, "external mutation reserve failed");
                return Mutation::Conflict;
            }
        }
        {
            let mut registry = self.registry();
            // Advance the global sequence now the generation is committed, so
            // no later reservation reuses it.
            registry.reservation_seq = registry.reservation_seq.max(next_reservation);
            if let Some(row) = registry
                .mutations
                .iter_mut()
                .find(|m| m.engagement == engagement_id && m.op == op.as_str() && m.key == key)
            {
                // Take over the abandoned reservation in place.
                row.payload_sha256 = payload_sha256;
                row.result = None;
                row.reservation = next_reservation;
                row.created_at = at;
            } else {
                registry.mutations.push(MutationRow {
                    engagement: engagement_id.to_owned(),
                    op: op.as_str().to_owned(),
                    key: key.to_owned(),
                    payload_sha256,
                    result: None,
                    reservation: next_reservation,
                    created_at: at,
                });
            }
        }
        Mutation::Fresh(next_reservation)
    }

    /// Record a reserved mutation's result, so a later retry with the same
    /// key replays it. Call only after [`Mutation::Fresh`], passing the
    /// reservation token it returned. A result over
    /// [`MAX_MUTATION_RESULT_BYTES`] is refused; a token that no longer owns
    /// the key (the reservation expired and a retry took it over) is a no-op,
    /// so a superseded slow call never writes its result into the newer
    /// reservation. `true` when the result was recorded.
    pub(in crate::dashboard) fn record_mutation(
        &self,
        engagement_id: &str,
        op: Action,
        key: &str,
        reservation: u64,
        result: &str,
    ) -> std::io::Result<bool> {
        if result.len() > MAX_MUTATION_RESULT_BYTES {
            return Err(std::io::Error::other("external mutation result too large"));
        }
        let _transition = self.transition();
        let at = now_unix();
        // Refuse a dead engagement under the same lock as the ownership check:
        // a revoke retains the reservation when its durable cleanup fails, and
        // expiry does not revoke at all, so without this a slow in-flight call
        // could still commit a result into a closed or expired engagement. The
        // completion path checks liveness itself, not only the sweep.
        let live = self
            .registry()
            .engagements
            .iter()
            .find(|e| e.id == engagement_id)
            .is_some_and(|e| e.live(at));
        if !live {
            return Ok(false);
        }
        // Only the current owner of the reservation may record. A superseded
        // call (its reservation was taken over) is refused before any write.
        let owns = self.registry().mutations.iter().any(|m| {
            m.engagement == engagement_id
                && m.op == op.as_str()
                && m.key == key
                && m.reservation == reservation
                && m.result.is_none()
        });
        if !owns {
            return Ok(false);
        }
        // Count the new result against the engagement's storage budget (its
        // own result bytes, this one included). Past the budget the result is
        // refused — a full engagement cannot pile result data up without
        // bound. The reservation stays (a retry can record a smaller result).
        // One registry borrow (the Mutex is not reentrant): read the budget
        // and the already-stored bytes together.
        {
            let registry = self.registry();
            let budget = registry
                .engagements
                .iter()
                .find(|e| e.id == engagement_id)
                .map(|e| e.storage_bytes);
            if let Some(budget) = budget {
                let already: i64 = registry
                    .mutations
                    .iter()
                    .filter(|m| m.engagement == engagement_id)
                    .filter_map(|m| m.result.as_ref())
                    .map(|r| i64::try_from(r.len()).unwrap_or(i64::MAX))
                    .sum();
                if already.saturating_add(i64::try_from(result.len()).unwrap_or(i64::MAX)) > budget
                {
                    return Err(std::io::Error::other(
                        "external engagement storage budget exceeded",
                    ));
                }
            }
        }
        if let Some(storage) = self.storage()? {
            // The durable write is guarded by the reservation too, so a lost
            // in-memory mirror (a restart mid-op) cannot let a stale call win.
            if !storage.record_mutation(engagement_id, op.as_str(), key, reservation, result)? {
                return Ok(false);
            }
        }
        if let Some(row) = self
            .registry()
            .mutations
            .iter_mut()
            .find(|m| m.engagement == engagement_id && m.op == op.as_str() && m.key == key)
        {
            row.result = Some(result.to_owned());
        }
        Ok(true)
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
            device: None,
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

    /// Give a paired device the external-participant role: register a
    /// participant linked to `device` (no `tex_` credential is minted; the
    /// participant acts only through that device's token). Refused with
    /// [`LinkRefusal::AlreadyLinked`] when the device already has a live
    /// linked participant, and [`LinkRefusal::Full`] at the participant cap.
    pub(in crate::dashboard) fn link_device(
        &self,
        name: &str,
        kind: ParticipantKind,
        device: &str,
    ) -> std::io::Result<Result<Participant, LinkRefusal>> {
        let _transition = self.transition();
        {
            let registry = self.registry();
            let live = registry
                .participants
                .iter()
                .filter(|p| p.revoked_at.is_none());
            if live.clone().any(|p| p.device.as_deref() == Some(device)) {
                return Ok(Err(LinkRefusal::AlreadyLinked));
            }
            if live.count() >= MAX_PARTICIPANTS {
                return Ok(Err(LinkRefusal::Full));
            }
        }
        let participant = Participant {
            id: new_id("external_"),
            name: clean_name(name),
            kind,
            client: None,
            device: Some(device.to_owned()),
            created_at: now_unix(),
            revoked_at: None,
        };
        if let Some(storage) = self.storage()? {
            storage.insert_linked_participant(&participant)?;
        }
        self.registry().participants.push(participant.clone());
        Ok(Ok(participant))
    }

    /// The live participant linked to `device`, as the principal its
    /// `ext_*` calls act as. Only reachable after the device's own token
    /// authenticated, so a removed or expired device never gets here.
    pub(in crate::dashboard) fn principal_for_device(
        &self,
        device: &str,
    ) -> Option<ExternalPrincipal> {
        self.registry()
            .participants
            .iter()
            .find(|p| p.revoked_at.is_none() && p.device.as_deref() == Some(device))
            .map(|p| ExternalPrincipal {
                participant_id: p.id.clone(),
                name: p.name.clone(),
                via_device: Some(device.to_owned()),
            })
    }

    /// Void a refresh family durably on a detected replay, and refuse the
    /// refresh (`Reused`). Called under the transition lock.
    ///
    /// The tombstone is the durable authority; it is committed in its own
    /// transaction (before the credential delete, so a failed delete cannot
    /// roll it back). On success the family's credentials are dropped from
    /// memory and any `denied_families` mark is cleared. **If the tombstone
    /// write fails**, the credentials are *kept* in memory and the family is
    /// marked [`Registry::denied_families`] — its tokens stop working at once
    /// (fail closed, consulted by [`Self::authenticate`] and the top of
    /// [`Self::refresh`]) and the next refresh retries the tombstone, so a
    /// transient store failure is recovered without a restart and the current
    /// token pair can never rotate again. The refresh reports the store error
    /// while the void is pending.
    fn void_family_durably(&self, family_hash: &[u8; 32], at: i64) -> Refresh {
        let durable = match self.storage() {
            Ok(Some(storage)) => storage.delete_family(family_hash, at),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        match durable {
            Ok(()) => {
                let mut registry = self.registry();
                registry
                    .credentials
                    .retain(|c| !tokens::same(&c.refresh.family, family_hash));
                registry.denied_families.remove(family_hash);
                Refresh::Reused
            }
            Err(error) => {
                tracing::warn!(%error, "could not durably void a reused external family; denied in memory, will retry");
                // Keep the credentials in memory so the family is still found
                // on the next refresh (which retries the tombstone); mark it
                // denied so it is refused at once meanwhile.
                self.registry().denied_families.insert(*family_hash);
                Refresh::Storage(error.to_string())
            }
        }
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
        // A family a replay already condemned, whose durable void has not
        // landed yet: every refresh for it is refused *and* re-attempts the
        // tombstone, so a transient store failure is recovered without a
        // restart. Only when the tombstone commits is the family dropped.
        if self.registry().denied_families.contains(&family_hash) {
            return self.void_family_durably(&family_hash, at);
        }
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
            // A replay: void the whole family durably. [`Self::void_family_durably`]
            // writes the tombstone and, only on success, drops the family's
            // credentials from memory. If the tombstone write fails the family
            // is held as denied (its tokens stop working at once, fail closed)
            // and the next refresh retries the tombstone — so a transient store
            // failure never leaves a leaked family able to rotate again, in
            // this process or across a restart.
            return self.void_family_durably(&family_hash, at);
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

    /// Phase 1 of a participant revoke that honors B's close-before-commit
    /// ordering. Under the transition lock, drop the participant's authority in
    /// memory (so [`Self::open_engagement`] refuses it at once — no new
    /// engagement can appear after this) and mark every live engagement revoked
    /// in memory, returning them so the caller can close their mailbox
    /// endpoints BEFORE the durable revoke is committed. Nothing durable is
    /// written here: the caller commits with [`Self::revoke_participant`] only
    /// once every endpoint is closed. If a close fails the caller refuses (503)
    /// and never writes the durable marker; the in-memory denial stays, matching
    /// the fail-closed contract. `None` when the participant is unknown.
    pub(in crate::dashboard) fn begin_revoke_participant(
        &self,
        id: &str,
    ) -> Option<Vec<Engagement>> {
        let _transition = self.transition();
        let at = now_unix();
        let mut registry = self.registry();
        if !registry.participants.iter().any(|p| p.id == id) {
            return None;
        }
        if let Some(p) = registry
            .participants
            .iter_mut()
            .find(|p| p.id == id && p.revoked_at.is_none())
        {
            p.revoked_at = Some(at);
        }
        let mut live = Vec::new();
        for e in registry
            .engagements
            .iter_mut()
            .filter(|e| e.participant_id == id && e.revoked_at.is_none())
        {
            e.revoked_at = Some(at);
            live.push(e.clone());
        }
        Some(live)
    }

    /// Phase 1 of an engagement revoke (see [`Self::begin_revoke_participant`]):
    /// mark the one engagement revoked in memory and return it to close, or
    /// `None` if it is unknown. The durable commit is [`Self::revoke_engagement`].
    pub(in crate::dashboard) fn begin_revoke_engagement(&self, id: &str) -> Option<Engagement> {
        let _transition = self.transition();
        let at = now_unix();
        let mut registry = self.registry();
        if !registry.engagements.iter().any(|e| e.id == id) {
            return None;
        }
        let closed = registry
            .engagements
            .iter_mut()
            .find(|e| e.id == id && e.revoked_at.is_none())
            .map(|e| {
                e.revoked_at = Some(at);
                e.clone()
            });
        // Already revoked in memory: return it anyway so the caller still closes
        // the endpoint before committing (the commit is idempotent).
        closed.or_else(|| registry.engagements.iter().find(|e| e.id == id).cloned())
    }

    /// Revoke a participant: its credentials stop working (the next call is
    /// 401) and its engagements are closed. `false` when there is no such
    /// participant at all, or it is already durably revoked with no cleanup
    /// still pending (a no-op).
    ///
    /// **Durable-first, fail hard.** The one durable write a revoke rests on is
    /// the revoked marker (`UPDATE … revoked_at`), committed in its own
    /// transaction. It is attempted first:
    /// - On success the authority is dropped in memory. The now-dead
    ///   credentials and mutation keys are deleted as cleanup; the in-memory
    ///   mutation rows are kept **until that durable delete succeeds**, so if
    ///   it fails the periodic sweep (which finds the revoked, no-longer-live
    ///   engagement) retries them and a repeat revoke re-runs the cleanup — the
    ///   stored results never outlive the revoke for the daemon's uptime.
    /// - On a marker failure the authority is still dropped in memory (the
    ///   credential is refused at once) and the call returns the store error
    ///   (503 to the owner). The store cannot persist anything, so nothing is
    ///   made durable; the owner retries. A restart before a successful retry
    ///   reloads the unrevoked row — the accepted contract (see
    ///   `docs/EXTERNAL.md`): in-memory denial holds, the owner was told to
    ///   retry, and the retry re-attempts the marker (the in-memory revoke does
    ///   not short-circuit it).
    pub(in crate::dashboard) fn revoke_participant(&self, id: &str) -> std::io::Result<bool> {
        let _transition = self.transition();
        let at = now_unix();
        // The engagements this revoke closes; their mutation keys are purged.
        let closed: Vec<String> = self
            .registry()
            .engagements
            .iter()
            .filter(|e| e.participant_id == id)
            .map(|e| e.id.clone())
            .collect();
        let (known, was_live) = {
            let registry = self.registry();
            let known = registry.participants.iter().any(|p| p.id == id);
            let was_live = registry
                .participants
                .iter()
                .any(|p| p.id == id && p.revoked_at.is_none());
            (known, was_live)
        };
        if !known {
            return Ok(false);
        }
        // Always attempt the durable marker when the participant is known — the
        // in-memory revoke must never short-circuit a retry whose earlier
        // durable write failed. The marker's rows-changed (via `marked`) tells
        // a genuine no-op (already durably revoked) from a transition.
        let marked = match self.storage() {
            Ok(Some(storage)) => storage.revoke_participant_mark(id, at),
            Ok(None) => Ok(was_live),
            Err(error) => Err(error),
        };
        // Drop authority in memory regardless of the durable outcome (fail
        // closed): the credential is refused at once. The mutation rows are
        // kept for now — they are dropped only once their durable delete lands.
        {
            let mut registry = self.registry();
            if let Some(p) = registry
                .participants
                .iter_mut()
                .find(|p| p.id == id && p.revoked_at.is_none())
            {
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
        }
        let marked = marked?;
        // The marker is durable now (either it committed this call, or this is
        // a repeat revoke on a grant already revoked on disk). Record every one
        // of this participant's engagements as durably revoked, so a later
        // sweep may clean their mutation records if the in-process delete below
        // fails. (If the marker write had failed, `marked?` returned above and
        // we never get here — the engagement stays deny-in-memory only, with no
        // cleanup eligibility.)
        {
            let mut registry = self.registry();
            for id in &closed {
                registry.durable_revoked_engagements.insert(id.clone());
            }
        }
        // Delete the dead credentials and mutation keys; keep the in-memory
        // mutation rows if the durable delete fails, so the sweep retries.
        if let Ok(Some(storage)) = self.storage() {
            if let Err(error) = storage.revoke_participant_cleanup(id) {
                tracing::warn!(%error, participant = %id, "external revoke cleanup (credentials) failed; harmless, marker stands");
            }
            match storage.delete_engagement_mutations(&closed) {
                Ok(()) => {
                    self.registry()
                        .mutations
                        .retain(|m| !closed.contains(&m.engagement));
                }
                Err(error) => {
                    tracing::warn!(%error, participant = %id, "external revoke cleanup (mutations) failed; kept in memory for the sweep to retry");
                }
            }
        } else {
            // No store: nothing durable to fail, drop the rows directly.
            self.registry()
                .mutations
                .retain(|m| !closed.contains(&m.engagement));
        }
        Ok(marked)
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
        self.open_engagement_as(
            new_id("engagement_"),
            participant_id,
            host_node,
            workspace_id,
            work_id,
            expires_at,
            actions,
            input_level,
            created_by,
        )
    }

    /// [`Self::open_engagement`] once per `key` (an approved proposal's own
    /// id): the engagement's id is derived from it, and one already opened
    /// for it (by a pass a stop interrupted before it bound the proposal) is
    /// returned as it is rather than a second one opened.
    #[allow(clippy::too_many_arguments)] // the engagement's own terms, as above
    pub(in crate::dashboard) fn open_engagement_once(
        &self,
        key: &uuid::Uuid,
        participant_id: &str,
        host_node: &str,
        workspace_id: &str,
        work_id: &str,
        expires_at: i64,
        actions: Vec<Action>,
        input_level: InputLevel,
        created_by: &str,
    ) -> std::io::Result<Option<Engagement>> {
        let id = format!("engagement_{}", key.simple());
        if let Some(existing) = self
            .registry()
            .engagements
            .iter()
            .find(|e| e.id == id && e.participant_id == participant_id)
        {
            return Ok(Some(existing.clone()));
        }
        self.open_engagement_as(
            id,
            participant_id,
            host_node,
            workspace_id,
            work_id,
            expires_at,
            actions,
            input_level,
            created_by,
        )
    }

    #[allow(clippy::too_many_arguments)] // the engagement's own terms
    fn open_engagement_as(
        &self,
        id: String,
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
        if let Some(existing) = self.registry().engagements.iter().find(|e| e.id == id) {
            return Ok(Some(existing.clone()));
        }
        let live = self
            .registry()
            .participants
            .iter()
            .any(|p| p.id == participant_id && p.revoked_at.is_none());
        if !live {
            return Ok(None);
        }
        let engagement = Engagement {
            id,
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
            actions_unreadable: false,
            input_level_unreadable: false,
        };
        if let Some(storage) = self.storage()? {
            storage.insert_engagement(&engagement)?;
        }
        self.registry().engagements.push(engagement.clone());
        Ok(Some(engagement))
    }

    /// All proposals from one expired engagement share one successor. Keep its
    /// id outside the namespace used by `open_engagement_once`, including after
    /// a restart between the registry write and the outbound write.
    pub(in crate::dashboard) fn renewal_terms(&self, id: &str) -> Option<(Engagement, bool)> {
        let registry = self.registry();
        let now = now_unix();
        let old = registry.engagements.iter().find(|e| e.id == id)?;
        if old.revoked_at.is_some()
            || old.expires_at > now
            || old.actions_unreadable
            || old.input_level_unreadable
            || !old
                .actions
                .iter()
                .any(|a| matches!(a, Action::TextResult | Action::Patch))
            || !registry
                .participants
                .iter()
                .any(|p| p.id == old.participant_id && p.revoked_at.is_none())
        {
            return None;
        }
        let digest = tokens::sha256(id);
        let next_id = format!(
            "engagement_r{}",
            uuid::Uuid::from_slice(&digest[..16]).ok()?.simple()
        );
        if let Some(next) = registry.engagements.iter().find(|e| e.id == next_id) {
            return (next.live(now)
                && next.participant_id == old.participant_id
                && next.host_node == old.host_node
                && next.workspace_id == old.workspace_id
                && next.work_id == old.work_id
                && !next.actions_unreadable
                && !next.input_level_unreadable
                && next.actions == old.actions
                && next.input_level == old.input_level
                && next.max_concurrent == old.max_concurrent
                && next.storage_bytes == old.storage_bytes)
                .then(|| (next.clone(), false));
        }
        if registry.engagements.iter().any(|e| {
            e.live(now)
                && e.participant_id == old.participant_id
                && e.host_node == old.host_node
                && e.workspace_id == old.workspace_id
                && e.work_id == old.work_id
        }) {
            return None;
        }
        let mut next = old.clone();
        next.id = next_id;
        next.expires_at = now + 48 * 3600;
        Some((next, true))
    }

    /// Recheck expiry, participant and both revocations under the same lock
    /// used to revoke. Never extend or reopen an existing grant.
    pub(in crate::dashboard) fn renew_engagement(
        &self,
        id: &str,
        by: &str,
    ) -> std::io::Result<Option<(Engagement, bool)>> {
        let _transition = self.transition();
        let Some((mut next, fresh)) = self.renewal_terms(id) else {
            return Ok(None);
        };
        if fresh {
            by.clone_into(&mut next.created_by);
            if let Some(storage) = self.storage()? {
                storage.insert_engagement(&next)?;
            }
            self.registry().engagements.push(next.clone());
        }
        Ok(Some((next, fresh)))
    }

    /// Every engagement (revoked and expired ones included; the owner reads
    /// the whole trail).
    pub(in crate::dashboard) fn engagements(&self) -> Vec<Engagement> {
        self.registry().engagements.clone()
    }

    /// Revoke an engagement: its next call is 401. `false` when there is no
    /// such engagement, or it is already durably revoked with no cleanup still
    /// pending (a no-op).
    ///
    /// Durable-first and fail hard, exactly like [`Self::revoke_participant`]:
    /// the revoked marker is committed first; on success the engagement is
    /// revoked in memory and its mutation keys are deleted as cleanup — the
    /// in-memory rows are kept until that durable delete lands, so the sweep
    /// retries a failed delete and a repeat revoke re-runs the cleanup. On a
    /// marker failure the engagement is revoked in memory anyway (fail closed)
    /// and the store error is returned (503; the owner retries).
    pub(in crate::dashboard) fn revoke_engagement(&self, id: &str) -> std::io::Result<bool> {
        let _transition = self.transition();
        let at = now_unix();
        let (known, was_live) = {
            let registry = self.registry();
            let known = registry.engagements.iter().any(|e| e.id == id);
            let was_live = registry
                .engagements
                .iter()
                .any(|e| e.id == id && e.revoked_at.is_none());
            (known, was_live)
        };
        if !known {
            return Ok(false);
        }
        // Always attempt the durable marker when known: a retry after a failed
        // write must not be short-circuited by the in-memory revoke.
        let closed = [id.to_owned()];
        let marked = match self.storage() {
            Ok(Some(storage)) => storage.revoke_engagement(id, at),
            Ok(None) => Ok(was_live),
            Err(error) => Err(error),
        };
        {
            let mut registry = self.registry();
            if let Some(e) = registry
                .engagements
                .iter_mut()
                .find(|e| e.id == id && e.revoked_at.is_none())
            {
                e.revoked_at = Some(at);
            }
        }
        let marked = marked?;
        // The marker is durable now (committed this call or already on disk):
        // the engagement is cleanup-eligible. If the marker write had failed,
        // `marked?` returned above and it stays deny-in-memory only.
        self.registry()
            .durable_revoked_engagements
            .insert(id.to_owned());
        if let Ok(Some(storage)) = self.storage() {
            match storage.delete_engagement_mutations(&closed) {
                Ok(()) => {
                    self.registry().mutations.retain(|m| m.engagement != id);
                }
                Err(error) => {
                    tracing::warn!(%error, engagement = %id, "external engagement revoke cleanup failed; kept in memory for the sweep to retry");
                }
            }
        } else {
            self.registry().mutations.retain(|m| m.engagement != id);
        }
        Ok(marked)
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

    /// Make an engagement's stored authority read as a newer build's:
    /// `actions` the readable set, plus one this build cannot read, and an
    /// unreadable input level when `level_unreadable`.
    #[cfg(test)]
    pub(in crate::dashboard) fn set_unreadable_authority_for_test(
        &self,
        id: &str,
        actions: Vec<Action>,
        level_unreadable: bool,
    ) {
        if let Some(e) = self.registry().engagements.iter_mut().find(|e| e.id == id) {
            e.actions = actions;
            e.actions_unreadable = true;
            e.input_level_unreadable = level_unreadable;
        }
    }

    /// Set an engagement's storage budget, for a budget-boundary test.
    #[cfg(test)]
    pub(in crate::dashboard) fn set_storage_bytes_for_test(&self, id: &str, bytes: i64) {
        if let Some(e) = self.registry().engagements.iter_mut().find(|e| e.id == id) {
            e.storage_bytes = bytes;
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

    /// Make the next `count` durable writes fail, for the durability tests
    /// (durable-first, fail closed, retry re-attempts the durable write).
    #[cfg(test)]
    pub(in crate::dashboard) fn fail_next_writes_for_test(&self, count: u64) {
        if let Ok(Some(storage)) = self.storage() {
            storage.fail_next_writes(count);
        }
    }

    /// Make the next family void's credential-delete step fail *after* its
    /// tombstone commits, for finding 2's test (the tombstone must survive a
    /// failed cleanup).
    #[cfg(test)]
    pub(in crate::dashboard) fn fail_next_family_cleanup_for_test(&self) {
        if let Ok(Some(storage)) = self.storage() {
            storage.fail_next_family_cleanup();
        }
    }

    /// Make the next revoke cleanup (mutation delete) fail without failing the
    /// marker, for finding 3's test (rows kept for the sweep / a repeat revoke).
    #[cfg(test)]
    pub(in crate::dashboard) fn fail_next_mutation_delete_for_test(&self) {
        if let Ok(Some(storage)) = self.storage() {
            storage.fail_next_mutation_delete();
        }
    }
}
