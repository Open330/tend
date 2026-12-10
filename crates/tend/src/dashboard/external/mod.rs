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

fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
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

/// What [`External::remember_mutation`] decided for a (engagement, op, key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) enum Mutation {
    /// First time for this key: go ahead, then record the result with
    /// [`External::record_mutation`].
    Fresh,
    /// The same key with the same payload: the earlier result to return,
    /// without doing the work again.
    Replay(String),
    /// The same key with a different payload: refuse.
    Conflict,
}

/// Minting a credential for a just-approved participant: the tokens and
/// their lifetime.
#[derive(Debug)]
pub(in crate::dashboard) struct IssuedCredential {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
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
    /// is live, and allows `op`. Every external action calls this; a revoked
    /// or expired engagement is [`EngagementError::Closed`] (the next call is
    /// refused), and an action the engagement does not allow is
    /// [`EngagementError::ActionNotAllowed`].
    pub(in crate::dashboard) fn engagement_for(
        &self,
        principal: &ExternalPrincipal,
        engagement_id: &str,
        op: Action,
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
        if !engagement.live(at) {
            return Err(EngagementError::Closed);
        }
        if !engagement.actions.contains(&op) {
            return Err(EngagementError::ActionNotAllowed);
        }
        Ok(engagement.clone())
    }

    /// Decide what to do with a mutation key before acting on it:
    /// [`Mutation::Fresh`] the first time, [`Mutation::Replay`] with the
    /// earlier result when the same key comes back with the same payload,
    /// and [`Mutation::Conflict`] when the payload differs. The engagement
    /// must be known; on a store error the op is refused as a conflict so
    /// nothing runs twice.
    pub(in crate::dashboard) fn remember_mutation(
        &self,
        engagement_id: &str,
        op: Action,
        key: &str,
        payload: &[u8],
    ) -> Mutation {
        let payload_sha256 = tokens::sha256_bytes(payload);
        let _transition = self.transition();
        let stored = match self.storage() {
            Ok(Some(storage)) => storage.mutation(engagement_id, op.as_str(), key),
            // In-memory (no store): only the durable path records keys, so a
            // memory registry treats every key as fresh.
            Ok(None) => Ok(None),
            Err(error) => {
                tracing::warn!(%error, "external mutation store failed");
                return Mutation::Conflict;
            }
        };
        match stored {
            Ok(None) => Mutation::Fresh,
            Ok(Some((seen, result))) => {
                if tokens::same(&seen, &payload_sha256) {
                    Mutation::Replay(result)
                } else {
                    Mutation::Conflict
                }
            }
            Err(error) => {
                tracing::warn!(%error, "external mutation read failed");
                Mutation::Conflict
            }
        }
    }

    /// Record a fresh mutation's result, so a later retry with the same key
    /// and payload replays it. Call only after [`Mutation::Fresh`].
    pub(in crate::dashboard) fn record_mutation(
        &self,
        engagement_id: &str,
        op: Action,
        key: &str,
        payload: &[u8],
        result: &str,
    ) -> std::io::Result<()> {
        let payload_sha256 = tokens::sha256_bytes(payload);
        let _transition = self.transition();
        if let Some(storage) = self.storage()? {
            storage.insert_mutation(
                engagement_id,
                op.as_str(),
                key,
                &payload_sha256,
                result,
                now_unix(),
            )?;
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
        let access_expires_at = at + tokens::ACCESS_TTL;
        let credential = Credential {
            token_hash,
            participant_id: participant.id.clone(),
            client: client.to_owned(),
            refresh,
            access_expires_at,
            created_at: at,
        };
        if let Some(storage) = self.storage()? {
            storage.insert_participant(&participant)?;
            storage.insert_credential(&credential)?;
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
        if generation < credential.refresh.generation {
            let retry = generation + 1 == credential.refresh.generation
                && at - credential.refresh.issued_at < tokens::REUSE_GRACE;
            if retry {
                return Refresh::Invalid;
            }
            // A replay: void the whole family.
            if let Ok(Some(storage)) = self.storage() {
                if let Err(error) = storage.delete_family(&family_hash) {
                    tracing::warn!(%error, "could not void a reused external family");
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
        let access_expires_at = at + tokens::ACCESS_TTL;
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

    /// The participant with this id or name (a live one preferred).
    pub(in crate::dashboard) fn find_participant(&self, id_or_name: &str) -> Option<Participant> {
        let registry = self.registry();
        registry
            .participants
            .iter()
            .find(|p| p.id == id_or_name && p.revoked_at.is_none())
            .or_else(|| {
                registry
                    .participants
                    .iter()
                    .find(|p| p.name == id_or_name && p.revoked_at.is_none())
            })
            .or_else(|| registry.participants.iter().find(|p| p.id == id_or_name))
            .cloned()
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
        if let Some(storage) = self.storage()? {
            storage.revoke_participant(id, at)?;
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
        }
        if let Some(e) = self.registry().engagements.iter_mut().find(|e| e.id == id) {
            e.revoked_at = Some(at);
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

    #[cfg(test)]
    pub(in crate::dashboard) fn expire_engagement(&self, id: &str, seconds: i64) {
        if let Some(e) = self.registry().engagements.iter_mut().find(|e| e.id == id) {
            e.expires_at -= seconds;
        }
    }
}
