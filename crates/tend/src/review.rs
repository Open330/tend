//! Review items: explicit, durable requests that a specific result be looked
//! at. See `docs/proposals/REVIEW_DEBT.md`.
//!
//! An item is created only by a claim (someone asked for review), never by
//! an observation such as a turn stopping, a process exiting or a branch
//! being merged. It stays open until someone records a disposition. tend
//! records *declared* actors; local IPC does not authenticate a human, so a
//! disposition is never proof that a person understood the result.
//!
//! Items outlive their targets: a closed pane, a vanished session or a
//! deleted transcript does not retire an item.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;
use tokio::sync::watch;

mod live;

/// Advertised by daemons that serve the `review_*` requests.
pub const REVIEW_CAPABILITY: &str = "review_items_v1";
/// The daemon records a claim and its disposition together
/// ([`ReviewStore::record`]).
pub const REVIEW_RECORD_CAPABILITY: &str = "review_record_v1";

const SCHEMA_VERSION: i64 = 2;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS review_items (
    id TEXT PRIMARY KEY,
    target_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    idempotency_key TEXT UNIQUE,
    requested_at_ns INTEGER NOT NULL,
    disposed_at_ns INTEGER,
    body TEXT NOT NULL,
    UNIQUE (target_key, generation)
);
CREATE TABLE IF NOT EXISTS filed_patches (
    item_id TEXT PRIMARY KEY REFERENCES review_items(id),
    evidence TEXT NOT NULL,
    omissions TEXT NOT NULL,
    digest TEXT,
    checkout_digest TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS review_items_open
    ON review_items (disposed_at_ns, requested_at_ns);
CREATE TABLE IF NOT EXISTS review_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id TEXT NOT NULL,
    at_ns INTEGER NOT NULL,
    event TEXT NOT NULL,
    actor_kind TEXT NOT NULL
);
-- Accepting a Work's latest result closes the Work (`work_accept_done_v1`).
-- The acceptance and this row are written in one transaction. `phase` is
-- where tendd got to: 0 nothing written to the Work, 1 Done being written
-- there (`previous_stage` is what it was), 2 the fence failed after Done
-- was written and the Work is being put back. `applied_at_ns` is set once
-- the Work and the outcome agree, so a crash anywhere is finished at the
-- next start, never lost, applied twice, or left contradicting itself.
-- This install's own secrets, by name, made once and never sent anywhere:
-- `card_key` keys the queue's card digests (`decision_queue::CardKeys`).
CREATE TABLE IF NOT EXISTS install_keys (
    name TEXT PRIMARY KEY,
    value BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS work_closures (
    item_id TEXT PRIMARY KEY,
    at_ns INTEGER NOT NULL,
    applied_at_ns INTEGER,
    phase INTEGER NOT NULL DEFAULT 0,
    previous_stage TEXT
);
";

/// Why accepting a result left its Work open: another result was filed on
/// the Work after it.
pub const NEWER_RESULT: &str = "a newer result was filed for this task";

const MAX_SUMMARY_BYTES: usize = 1024;
const MAX_ANCHOR_BYTES: usize = 2048;
const MAX_ID_BYTES: usize = 256;
const MAX_KEY_BYTES: usize = 128;
const MAX_LABEL_BYTES: usize = 128;
const MAX_NOTE_BYTES: usize = 1024;
/// Upper bound on one `review_list` page.
pub const MAX_LIST_LIMIT: usize = 500;

/// What the review is about. A descriptor recorded at claim time, not a live
/// handle: tend never resolves or retires an item through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    /// An agent session, for adopted agents with no Work.
    Session {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        session_id: String,
    },
    /// A managed Work, optionally one pipeline alias and generation.
    Work {
        workspace: String,
        work: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pipeline_generation: Option<u64>,
    },
    /// A collaboration request's result.
    Request {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt_id: Option<String>,
    },
}

impl ReviewTarget {
    /// Items for the same key share one generation sequence. A JSON tuple,
    /// so no component value can make two targets collide.
    fn key(&self) -> String {
        let parts: (&str, Option<&str>, Option<&str>, Option<&str>) = match self {
            Self::Session {
                provider,
                session_id,
            } => ("session", provider.as_deref(), Some(session_id), None),
            Self::Work {
                workspace,
                work,
                alias,
                ..
            } => ("work", Some(workspace), Some(work), alias.as_deref()),
            Self::Request { request_id, .. } => ("request", Some(request_id), None, None),
        };
        serde_json::to_string(&parts).unwrap_or_default()
    }

    fn validate(&self) -> Result<(), ReviewError> {
        let required = |name: &str, value: &str| bounded(name, value, MAX_ID_BYTES, Text::Line);
        let optional = |name: &str, value: Option<&String>| {
            value.map_or(Ok(()), |v| bounded(name, v, MAX_ID_BYTES, Text::Line))
        };
        match self {
            Self::Session {
                provider,
                session_id,
            } => {
                optional("provider", provider.as_ref())?;
                required("session_id", session_id)
            }
            Self::Work {
                workspace,
                work,
                alias,
                ..
            } => {
                required("workspace", workspace)?;
                required("work", work)?;
                optional("alias", alias.as_ref())
            }
            Self::Request {
                request_id,
                attempt_id,
            } => {
                required("request_id", request_id)?;
                optional("attempt_id", attempt_id.as_ref())
            }
        }
    }
}

/// Who declared a claim or disposition. Declared, not authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    User,
    Agent,
    /// A configured policy acting on a claim. Not accepted from clients
    /// until a policy exists to apply it.
    Policy,
}

impl ActorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::Policy => "policy",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewActor {
    pub kind: ActorKind,
    /// Free-form display label (an agent name, a pane). Not an identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl ReviewActor {
    fn validate_client(&self) -> Result<(), ReviewError> {
        if self.kind == ActorKind::Policy {
            return Err(ReviewError::Invalid(
                "actor kind `policy` is reserved for configured policies".into(),
            ));
        }
        if let Some(label) = &self.label {
            bounded("actor label", label, MAX_LABEL_BYTES, Text::Line)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispositionKind {
    /// Looked at and accepted by the declared actor.
    Accepted,
    /// Sent back for more work. Not a successful review.
    Returned,
    /// No longer needs review (asked by mistake, replaced elsewhere).
    Withdrawn,
}

impl DispositionKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Returned => "returned",
            Self::Withdrawn => "withdrawn",
        }
    }
}

/// An operator's requested action. Older hosts reject the explicit exception
/// as an unknown action, and a saved disposition always has its ordinary kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Accepted,
    AcceptWithoutCompletePatch,
    Returned,
    Withdrawn,
}

impl ReviewAction {
    #[must_use]
    pub fn kind(self) -> DispositionKind {
        match self {
            Self::Accepted | Self::AcceptWithoutCompletePatch => DispositionKind::Accepted,
            Self::Returned => DispositionKind::Returned,
            Self::Withdrawn => DispositionKind::Withdrawn,
        }
    }
}

impl From<DispositionKind> for ReviewAction {
    fn from(kind: DispositionKind) -> Self {
        match kind {
            DispositionKind::Accepted => Self::Accepted,
            DispositionKind::Returned => Self::Returned,
            DispositionKind::Withdrawn => Self::Withdrawn,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDisposition {
    pub kind: DispositionKind,
    pub by: ReviewActor,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The person's client key and sender (`decision_submission_v1`), when
    /// decided through the operator routes with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<crate::decision::Submission>,
    /// The owning host binds these changes in the same transaction as Accept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_patch: Option<crate::review_evidence::filed::AcceptedPatch>,
}

/// How a stored summary relates to tend's external wake prompts
/// ([`ReviewStore::summary_external`]). Absent: stored by a build that did
/// not classify it, read generic on a device like `external` and
/// `unknown`; only `ordinary` reads as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryExternal {
    /// Classified when it was stored: no external wake prompt behind it.
    /// The only value a device reads the summary as stored under.
    Ordinary,
    /// Derived from an external wake prompt.
    External,
    /// A decided record's summary tendd could not trace to any agent text
    /// it sees: possibly from a wake it no longer sees.
    Unknown,
}

/// Whether `summary` was derived from the text `source`: a non-empty
/// piece of it (a first line, a sentence, a prefix cut with or without an
/// ellipsis), or a line that carries the first sentence of the source's
/// first line (the whole line when that sentence is short).
fn derived_from(summary: &str, source: &str) -> bool {
    let core = summary.trim().trim_end_matches(['…', '.']).trim_end();
    if core.is_empty() {
        return false;
    }
    if source.contains(core) {
        return true;
    }
    let Some(line) = source.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return false;
    };
    // The line's first sentence (which the line itself contains), or the
    // whole line when that sentence is too short to tell anything apart.
    let sentence = line.split('.').next().unwrap_or(line).trim();
    let piece = if sentence.chars().count() >= 8 {
        sentence
    } else {
        line
    };
    summary.contains(piece)
}

/// The summary a paired device reads in place of one stored from an
/// external wake prompt or naming an external row
/// ([`ReviewItem::hide_external_summary`]).
pub const GENERIC_HOME_SUMMARY: &str = "Reviewed in Home";
/// The prefixes of the idempotency keys Home's actions record (Looks Good,
/// Send back, Answer): a paired device or public reader gets the prefix
/// alone ([`ReviewItem::hide_external_summary`]).
pub const HOME_KEY_PREFIXES: &[&str] = &["home:", "home-sendback:", "home-answer:"];

/// [`GENERIC_HOME_SUMMARY`] for a review not filed from Home.
pub const GENERIC_SUMMARY: &str = "Result for review";

impl ReviewItem {
    /// For a paired device or a public reader: the summary as stored only
    /// when tendd classified it `ordinary` when it was stored
    /// ([`ReviewStore::summary_external`]) and it names no external row
    /// ([`crate::collaboration::stale_external_text`]); every other summary
    /// (external, unknown, or stored by a build that did not classify it,
    /// returned by an idempotent retry included) reads as a generic one.
    /// Over-redacting history stored before the upgrade is accepted.
    pub fn hide_external_summary(&mut self) {
        if self.summary_external != Some(SummaryExternal::Ordinary)
            || crate::collaboration::stale_external_text(&self.summary)
        {
            let home = self
                .idempotency_key
                .as_deref()
                .is_some_and(|key| key.starts_with("home:"));
            self.summary.clear();
            self.summary.push_str(if home {
                GENERIC_HOME_SUMMARY
            } else {
                GENERIC_SUMMARY
            });
        }
        // The flag itself is never shown: a device reads a generic summary
        // the same whatever made it generic.
        self.summary_external = None;
        // What Accept bound: its digest is of the raw tree delta (every
        // changed blob's id), which would confirm content a device's diff
        // hides. The generation and checkout binding stay.
        if let Some(patch) = self
            .disposition
            .as_mut()
            .and_then(|disposition| disposition.accepted_patch.as_mut())
        {
            patch.digest = None;
        }
        // A Home action's key is a digest of the unit as the operator's
        // board had it (moments a device never sees included): only which
        // action it was, its prefix, is read.
        if let Some(key) = &mut self.idempotency_key {
            if let Some(prefix) = HOME_KEY_PREFIXES
                .iter()
                .find(|prefix| key.starts_with(**prefix))
            {
                (*prefix).clone_into(key);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItem {
    pub id: String,
    pub target: ReviewTarget,
    /// 1-based, per target. A retry with the same idempotency key returns
    /// the existing item; every new claim takes the next generation.
    pub generation: u64,
    /// What tend checked itself before the item reached the person (the
    /// Work's declared checks), ahead of the claimer's own account below.
    /// Set only by tendd (`work_verify_v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<crate::work_verify::Verification>,
    /// Only the reason travels with the card. The evidence endpoint holds the patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_incomplete: Option<String>,
    /// What to inspect, in the claimer's words.
    pub summary: String,
    /// Set when the summary was derived (a first line, cut) from one of
    /// tend's external wake prompts, which the derived text alone no longer
    /// shows: a device reads such a summary generic. Set only by tendd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_external: Option<SummaryExternal>,
    /// Only on a queue card: its keyed digests
    /// ([`crate::decision_queue::CardKeys`]), from the item as stored. Never
    /// stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_keys: Option<crate::decision_queue::CardKeys>,
    /// Optional caller-supplied pointer to the evidence (a commit, a log
    /// path, a transcript locator). Recorded, never opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: OffsetDateTime,
    pub requested_by: ReviewActor,
    /// What the claimer wants decided, the options, their recommendation
    /// and the evidence (`review_decision_v1`). Declared, never verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<crate::decision::Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<ReviewDisposition>,
    /// What accepting this result did to its Work (`work_accept_done_v1`).
    /// Set by tendd, never by a client: `pending` in the transaction that
    /// records the acceptance, then `done` or `left_open` with the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_close: Option<WorkClose>,
    /// Filed on a session, recorded on the Work that session's own launch
    /// was started for (set by tendd, never by a client).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_by_launch: Option<Box<crate::launch_identity::LaunchBinding>>,
}

/// A closure not finished yet ([`ReviewStore::pending_work_closes`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClose {
    pub item: ReviewItem,
    pub phase: ClosePhase,
    /// The Work's stage before Done was written (from `WritingDone` on).
    pub previous: Option<crate::work::WorkStage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosePhase {
    /// Recorded with the acceptance; nothing written to the Work.
    Intent,
    /// Done may have been written to the Work.
    WritingDone,
    /// The outcome is `left_open`; the Work's stage is being put back.
    PuttingBack,
}

/// Whether accepting a Work-targeted result closed the Work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkClose {
    pub state: WorkCloseState,
    /// Why the Work stayed open (`left_open` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkCloseState {
    /// Recorded with the acceptance; tendd has not marked the Work yet.
    Pending,
    /// The Work is done.
    Done,
    /// The acceptance stands, the Work does not close: it is not the Work's
    /// current result or run any more.
    LeftOpen,
}

impl ReviewItem {
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.disposition.is_none()
    }

    /// Whether `option` is one of the options the claimer offered.
    #[must_use]
    pub fn offers(&self, option: &str) -> bool {
        self.decision
            .as_ref()
            .is_some_and(|decision| decision.options.iter().any(|offered| offered == option))
    }

    /// Whether this item is already decided exactly this way: the same
    /// disposition and note. Dispositions are final, so an item that
    /// matches stays matching.
    #[must_use]
    pub fn decided_as(&self, kind: DispositionKind, note: Option<&str>) -> bool {
        self.disposition
            .as_ref()
            .is_some_and(|existing| existing.kind == kind && existing.note.as_deref() == note)
    }
}

/// The note a person's decision records: the chosen option first
/// (`chose: X`), then their own words. Shared by the dashboard and the
/// Fleet relay, so a decision taken on either host is recorded the same way.
#[must_use]
pub fn decision_note(option: Option<&str>, note: Option<&str>) -> Option<String> {
    match (option, note.map(str::trim)) {
        (Some(option), Some(note)) if !note.is_empty() => Some(format!("chose: {option}\n{note}")),
        (Some(option), _) => Some(format!("chose: {option}")),
        (None, Some(note)) if !note.is_empty() => Some(note.to_owned()),
        (None, _) => None,
    }
}

/// A claim that a result needs review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewReview {
    pub target: ReviewTarget,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    pub requested_by: ReviewActor,
    /// Needs a daemon advertising
    /// [`crate::decision::REVIEW_DECISION_CAPABILITY`]; older ones refuse
    /// the unknown field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<crate::decision::Decision>,
}

impl NewReview {
    fn validate(&self) -> Result<(), ReviewError> {
        self.target.validate()?;
        bounded("summary", &self.summary, MAX_SUMMARY_BYTES, Text::Prose)?;
        if let Some(anchor) = &self.anchor {
            bounded("anchor", anchor, MAX_ANCHOR_BYTES, Text::Line)?;
        }
        if let Some(key) = &self.idempotency_key {
            bounded("idempotency_key", key, MAX_KEY_BYTES, Text::Line)?;
        }
        if let Some(decision) = &self.decision {
            decision.validate().map_err(ReviewError::Invalid)?;
        }
        self.requested_by.validate_client()
    }
}

/// Which page of items to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewQuery {
    pub open_only: bool,
    /// Oldest first instead of newest first.
    pub oldest_first: bool,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPage {
    pub items: Vec<ReviewItem>,
    pub has_more: bool,
}

/// Bounded aggregate for status surfaces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSummary {
    pub open: u64,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub oldest_requested_at: Option<OffsetDateTime>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error("invalid review request: {0}")]
    Invalid(String),
    #[error("no review item {0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    /// A decision sent for another generation of this item; nothing was
    /// recorded (`decision_submission_v1`).
    #[error("review {id} is generation {generation}")]
    Changed { id: String, generation: u64 },
    #[error("review store unavailable: {0}")]
    Unavailable(String),
    #[error("review store: {0}")]
    Storage(String),
}

impl From<rusqlite::Error> for ReviewError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

impl From<serde_json::Error> for ReviewError {
    fn from(error: serde_json::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

impl From<std::io::Error> for ReviewError {
    fn from(error: std::io::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

use crate::decision::Text;

fn bounded(name: &str, value: &str, max: usize, text: Text) -> Result<(), ReviewError> {
    crate::decision::check(name, value, max, text).map_err(ReviewError::Invalid)
}

fn nanos(at: OffsetDateTime) -> i64 {
    i64::try_from(at.unix_timestamp_nanos()).unwrap_or(i64::MAX)
}

/// Durable review queue owned by tendd.
#[derive(Clone)]
pub struct ReviewStore {
    inner: Result<Arc<Mutex<live::Locked>>, String>,
    /// Counts committed writes, for [`Self::subscribe`].
    writes: Arc<watch::Sender<u64>>,
    works: Option<crate::dashboard::work_store::SharedWorkStore>,
    /// The daemon's agent rows, whose stored text a filed summary is
    /// classified against ([`Self::summary_external`]).
    agents: Option<crate::state::SharedStore>,
    /// Remote Fleet hosts' agent rows ([`Self::attach_fleet`]).
    fleet: Arc<std::sync::OnceLock<Arc<crate::fleet::FleetStore>>>,
    /// [`Self::card_key`], once read.
    card_key: Arc<std::sync::OnceLock<[u8; 32]>>,
}

impl std::fmt::Debug for ReviewStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewStore")
            .field("available", &self.inner.is_ok())
            .field("captures_patches", &self.works.is_some())
            .field("classifies_summaries", &self.agents.is_some())
            .field("reads_fleet", &self.fleet.get().is_some())
            .field("card_key_read", &self.card_key.get().is_some())
            .finish_non_exhaustive()
    }
}

impl ReviewStore {
    /// `<data dir>/tend/reviews.sqlite3`.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        crate::paths::data_dir().map(|dir| dir.join("tend").join("reviews.sqlite3"))
    }

    /// Open (creating if absent) the store at `path`.
    pub fn open(path: &Path) -> Result<Self, ReviewError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        prepare_file(path)?;
        let connection = Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        Self::initialize(connection, Some(path))
    }

    /// A store that keeps nothing on disk, for tests and embedders.
    #[must_use]
    pub fn in_memory() -> Self {
        let connection = Connection::open_in_memory()
            .map_err(ReviewError::from)
            .and_then(|c| Self::initialize(c, None));
        connection.unwrap_or_else(|error| Self::unavailable(error.to_string()))
    }

    /// A store that refuses every request with `reason`. The daemon uses it
    /// when the file cannot be opened, so review failures never stop tendd.
    #[must_use]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            inner: Err(reason.into()),
            writes: Arc::new(watch::Sender::new(0)),
            works: None,
            agents: None,
            fleet: Arc::default(),
            card_key: Arc::default(),
        }
    }

    fn initialize(mut connection: Connection, path: Option<&Path>) -> Result<Self, ReviewError> {
        // Read the version inside the exclusive transaction: a newer tend
        // committing its schema while this opener waits must be seen, not
        // overwritten back to this version.
        let tx = connection.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(ReviewError::Storage(format!(
                "review store schema {version} is newer than this tend ({SCHEMA_VERSION})"
            )));
        }
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        if let Some(path) = path {
            secure_sidecars(path)?;
        }
        Ok(Self {
            inner: Ok(Arc::new(Mutex::new(live::Locked::new(connection)))),
            writes: Arc::new(watch::Sender::new(0)),
            works: None,
            agents: None,
            fleet: Arc::default(),
            card_key: Arc::default(),
        })
    }

    /// This install's key for the queue's card digests
    /// ([`crate::decision_queue::CardKeys`]): 32 random bytes made the first
    /// time it is asked for and kept in this store, so every reader of this
    /// host's queue (its dashboard, a Fleet controller, a restart) keys the
    /// same card alike. `None` while the store cannot be read: cards then
    /// carry no keys and Home compares them as an older host's.
    pub async fn card_key(&self) -> Option<[u8; 32]> {
        if let Some(key) = self.card_key.get() {
            return Some(*key);
        }
        let fresh: Vec<u8> = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()]
            .iter()
            .flat_map(|id| *id.as_bytes())
            .collect();
        // Made while reading the queue, and no review changes: no wake.
        let stored = self
            .locked(false, move |state| {
                let connection = &state.connection;
                connection.execute(
                    "INSERT OR IGNORE INTO install_keys (name, value) VALUES ('card_key', ?1)",
                    [&fresh],
                )?;
                Ok(connection.query_row(
                    "SELECT value FROM install_keys WHERE name = 'card_key'",
                    [],
                    |row| row.get::<_, Vec<u8>>(0),
                )?)
            })
            .await;
        let key: [u8; 32] = match stored {
            Ok(value) => value.try_into().ok()?,
            Err(error) => {
                tracing::warn!(%error, "could not read the card digest key");
                return None;
            }
        };
        Some(*self.card_key.get_or_init(|| key))
    }

    /// This install's key can no longer be read (its table is gone), as
    /// when the store fails under it ([`Self::card_key`] is `None`).
    #[cfg(all(test, feature = "dashboard"))]
    pub(crate) async fn break_card_key(&self) {
        self.with(|connection| {
            connection.execute_batch("DROP TABLE install_keys")?;
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A review as a build before summaries were classified stored it:
    /// without `summary_external`.
    #[cfg(all(test, feature = "dashboard"))]
    pub(crate) async fn forget_summary_class(&self, id: &str) {
        let id = id.to_owned();
        self.with(move |connection| {
            let body: String = connection.query_row(
                "SELECT body FROM review_items WHERE id = ?1",
                [&id],
                |row| row.get(0),
            )?;
            let mut item: ReviewItem = serde_json::from_str(&body)?;
            item.summary_external = None;
            connection.execute(
                "UPDATE review_items SET body = ?2 WHERE id = ?1",
                params![id, serde_json::to_string(&item)?],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    /// Wakes after every committed write made through this store or a clone
    /// of it, before the writer is answered and even if the writer stopped
    /// waiting. The value only counts wakes: read the store for what
    /// changed. Reads, replays and refused or rolled back writes never wake,
    /// nor does another process writing the same file.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.writes.subscribe()
    }

    /// Run `work` on the connection. A write it commits wakes
    /// [`Self::subscribe`]rs, so `work` must not commit and then fail.
    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, ReviewError> + Send + 'static,
    ) -> Result<T, ReviewError> {
        self.locked(true, move |state| work(&mut state.connection))
            .await
    }

    async fn locked<T: Send + 'static>(
        &self,
        wakes: bool,
        work: impl FnOnce(&mut live::Locked) -> Result<T, ReviewError> + Send + 'static,
    ) -> Result<T, ReviewError> {
        let state = self.inner.clone().map_err(ReviewError::Unavailable)?;
        let writes = Arc::clone(&self.writes);
        tokio::task::spawn_blocking(move || {
            let mut guard = state
                .lock()
                .map_err(|_| ReviewError::Storage("review store lock poisoned".into()))?;
            let before = guard.connection.total_changes();
            let result = work(&mut guard);
            // `total_changes` also counts rows a rollback took back; those
            // end in an error.
            let wrote = result.is_ok() && guard.connection.total_changes() != before;
            drop(guard);
            // Here, not after the await: a dropped caller does not stop this
            // closure, and its commit must still wake.
            if wakes && wrote {
                writes.send_modify(|count| *count = count.wrapping_add(1));
            }
            result
        })
        .await
        .map_err(|error| ReviewError::Storage(error.to_string()))?
    }

    #[must_use]
    pub fn with_work_store(mut self, works: crate::dashboard::work_store::SharedWorkStore) -> Self {
        self.works = Some(works);
        self
    }

    /// Classify every filed summary against the daemon's agent rows
    /// ([`Self::summary_external`]).
    #[must_use]
    pub fn with_agents(mut self, agents: crate::state::SharedStore) -> Self {
        self.agents = Some(agents);
        self
    }

    /// Remote Fleet hosts' agent rows, as this daemon's Fleet store last
    /// saw them: a summary Tend for Mac derived from a remote agent is
    /// classified against them too ([`Self::summary_external`]). Set once,
    /// after the Fleet manager starts; every clone of this store shares it.
    pub fn attach_fleet(&self, fleet: Arc<crate::fleet::FleetStore>) {
        let _ = self.fleet.set(fleet);
    }

    /// Every stored text of every agent row this daemon can see, local and
    /// remote ([`Self::attach_fleet`]).
    async fn agent_texts(&self) -> Vec<String> {
        let mut rows = match &self.agents {
            Some(agents) => agents.snapshot().await,
            None => Vec::new(),
        };
        if let Some(fleet) = self.fleet.get() {
            let snapshot = fleet.snapshot_selected(None).await;
            rows.extend(
                snapshot
                    .hosts
                    .into_iter()
                    .filter(|host| !host.local)
                    .filter_map(|host| host.remote)
                    .flat_map(|remote| remote.agents),
            );
        }
        rows.into_iter()
            .flat_map(|agent| {
                [
                    agent.last_prompt,
                    agent.last_response,
                    agent.recap,
                    agent.ai_title,
                    agent.last_notification,
                    agent.awaiting_reply.map(|reply| reply.question),
                ]
            })
            .flatten()
            .collect()
    }

    /// How a summary being filed reads to a device, decided here by tendd
    /// from the whole stored text, whatever the client said:
    /// [`SummaryExternal::External`] when the summary itself is one of
    /// tend's external wake prompts (or names an external row), or was
    /// derived from one an agent row holds, local or on a Fleet host (a
    /// first line, a sentence, a cut prefix of a wake prompt, response,
    /// recap, title or notice, or a line built around such a wake's first
    /// sentence). With `traced` (a decided record: Home's Looks Good and
    /// Send Back, from any client), a summary tendd cannot trace to any
    /// agent text it can see is [`SummaryExternal::Unknown`], which a device
    /// reads generic too: it may come from a wake tendd no longer sees.
    /// Tend for Mac and any other client send a summary they derived
    /// themselves without a flag; this is what keeps a device from reading
    /// it. Over-matching only makes a device read the summary generic.
    pub(crate) async fn summary_external(
        &self,
        new: &NewReview,
        traced: bool,
    ) -> Option<SummaryExternal> {
        if crate::collaboration::stale_external_text(&new.summary)
            || crate::collaboration::holds_external_wake(&new.summary)
        {
            return Some(SummaryExternal::External);
        }
        let texts = self.agent_texts().await;
        // Any trace of a wake, however loose, makes it external: that only
        // ever makes a device read it generic.
        if texts.iter().any(|text| {
            crate::collaboration::holds_external_wake(text) && derived_from(&new.summary, text)
        }) {
            return Some(SummaryExternal::External);
        }
        if !traced {
            // An agent's own words for its result, not derived from a wake.
            return Some(SummaryExternal::Ordinary);
        }
        // Ordinary only on strong evidence: the summary is exactly the line
        // Home derives from one agent text ([`crate::home_board::first_line`])
        // or that whole text. A piece of a text, or a text found inside the
        // summary, is no evidence: anything weaker is unknown.
        let summary = new.summary.trim();
        let traced_exactly = texts.iter().any(|text| {
            text.trim() == summary
                || crate::home_board::first_line(text).is_some_and(|line| line == summary)
        });
        Some(if traced_exactly {
            SummaryExternal::Ordinary
        } else {
            SummaryExternal::Unknown
        })
    }

    pub(crate) async fn capture_patch(
        &self,
        new: &NewReview,
    ) -> Option<crate::review_evidence::filed::FiledPatch> {
        let ReviewTarget::Work {
            workspace, work, ..
        } = &new.target
        else {
            return None;
        };
        // Review rows are immutable by key and never deleted. The write
        // transaction still checks for conflicting targets and concurrent filings.
        if let Some(key) = new.idempotency_key.clone() {
            let filed = self
                .with(move |db| {
                    Ok(db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM review_items WHERE idempotency_key = ?1)",
                        [key],
                        |row| row.get::<_, bool>(0),
                    )?)
                })
                .await;
            if matches!(filed, Ok(true)) {
                return None;
            }
        }
        let checkout = self
            .works
            .as_ref()?
            .lock()
            .await
            .get(&crate::work::WorkIdentity::new(workspace, work))?
            .plan?
            .checkout?;
        checkout.source.as_ref()?;
        Some(crate::review_evidence::filed::capture(&checkout).await)
    }

    pub(crate) async fn filed_patch(
        &self,
        id: String,
    ) -> Result<Option<crate::review_evidence::DiffStatus>, ReviewError> {
        self.with(move |db| {
            let evidence: Option<String> = db
                .query_row(
                    "SELECT evidence FROM filed_patches WHERE item_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?;
            evidence
                .map(|body| serde_json::from_str(&body).map_err(Into::into))
                .transpose()
        })
        .await
    }

    /// Record a claim. A retry with the same idempotency key and target
    /// returns the original item; the same key for another target conflicts.
    pub async fn create(&self, new: NewReview) -> Result<ReviewItem, ReviewError> {
        self.create_verified(new, None).await
    }

    /// [`Self::create`], recording what tendd verified itself.
    pub async fn create_verified(
        &self,
        new: NewReview,
        verification: Option<crate::work_verify::Verification>,
    ) -> Result<ReviewItem, ReviewError> {
        self.create_bound(new, verification, None).await
    }

    /// [`Self::create_verified`], recording that tendd moved the item from
    /// its session to the Work the session's launch was started for.
    pub async fn create_bound(
        &self,
        new: NewReview,
        verification: Option<crate::work_verify::Verification>,
        binding: Option<crate::launch_identity::LaunchBinding>,
    ) -> Result<ReviewItem, ReviewError> {
        new.validate()?;
        let filed = Filing {
            patch: self.capture_patch(&new).await,
            summary_external: self.summary_external(&new, false).await,
            new,
        };
        self.with(move |connection| {
            create(
                connection,
                filed,
                verification,
                binding,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }

    /// File a task agent's turn result, in one transaction with the checks
    /// that make it stale: nothing is filed when the Work already has this
    /// or a later turn's result, a result the agent filed itself since the
    /// turn began, or an acceptance since then. Older open turn results are
    /// withdrawn in the same transaction.
    pub async fn create_turn_result(
        &self,
        new: NewReview,
        verification: Option<crate::work_verify::Verification>,
        binding: Option<crate::launch_identity::LaunchBinding>,
        claim: TurnClaim,
    ) -> Result<Option<ReviewItem>, ReviewError> {
        let patch = self.capture_patch(&new).await;
        self.file_turn_result(new, verification, binding, claim, patch)
            .await
    }

    pub(crate) async fn file_turn_result(
        &self,
        new: NewReview,
        verification: Option<crate::work_verify::Verification>,
        binding: Option<crate::launch_identity::LaunchBinding>,
        claim: TurnClaim,
        patch: Option<crate::review_evidence::filed::FiledPatch>,
    ) -> Result<Option<ReviewItem>, ReviewError> {
        new.validate()?;
        let summary_external = self.summary_external(&new, false).await;
        self.with(move |connection| {
            create_turn_result(
                connection,
                Filing {
                    new,
                    patch,
                    summary_external,
                },
                verification,
                binding,
                &claim,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }

    /// Withdraw the open turn results (keys under `prefix`) on `work`, or
    /// only the one with id `only`, in one transaction.
    pub async fn withdraw_turn_results(
        &self,
        work: crate::work::WorkIdentity,
        prefix: &'static str,
        only: Option<String>,
        by: ReviewActor,
        note: String,
    ) -> Result<(), ReviewError> {
        self.with(move |connection| {
            withdraw_turn_results(
                connection,
                &work,
                prefix,
                only.as_deref(),
                &by,
                &note,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }

    /// [`Self::create_bound`], and in the same transaction an agent's own
    /// result on a Work withdraws the turn results (keys under `prefix`)
    /// filed before it. A replay of an existing key changes nothing.
    pub async fn create_superseding(
        &self,
        new: NewReview,
        verification: Option<crate::work_verify::Verification>,
        binding: Option<crate::launch_identity::LaunchBinding>,
        prefix: &'static str,
        note: String,
    ) -> Result<ReviewItem, ReviewError> {
        new.validate()?;
        let filed = Filing {
            patch: self.capture_patch(&new).await,
            summary_external: self.summary_external(&new, false).await,
            new,
        };
        self.with(move |connection| {
            create_superseding(
                connection,
                filed,
                verification,
                binding,
                prefix,
                &note,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }

    pub async fn get(&self, id: String) -> Result<ReviewItem, ReviewError> {
        self.with(move |connection| load(connection, &id)?.ok_or(ReviewError::NotFound(id)))
            .await
    }

    /// One bounded page. `open_only` hides disposed items; `has_more` says
    /// whether another page follows at `offset + items.len()`.
    pub async fn list(&self, mut query: ReviewQuery) -> Result<ReviewPage, ReviewError> {
        query.limit = query.limit.clamp(1, MAX_LIST_LIMIT);
        self.locked(false, move |state| {
            if live::QueuePages::covers(query) {
                state.queue.read(&state.connection, query)
            } else {
                live::read_page(&state.connection, query).map(|(page, _)| page)
            }
        })
        .await
    }

    /// Which of `keys` name an accepted review: Home's reviewed marks for
    /// the units on its board, looked up exactly by idempotency key (the
    /// column is unique), however many other records were filed since.
    pub async fn accepted_keys(
        &self,
        keys: Vec<String>,
    ) -> Result<std::collections::HashSet<String>, ReviewError> {
        self.with(move |connection| {
            let mut statement =
                connection.prepare("SELECT body FROM review_items WHERE idempotency_key = ?1")?;
            let mut accepted = std::collections::HashSet::new();
            for key in keys {
                let body: Option<String> = statement
                    .query_row(params![key], |row| row.get(0))
                    .optional()?;
                let Some(body) = body else { continue };
                let item: ReviewItem = serde_json::from_str(&body)?;
                if item
                    .disposition
                    .as_ref()
                    .is_some_and(|d| d.kind == DispositionKind::Accepted)
                {
                    accepted.insert(key);
                }
            }
            Ok(accepted)
        })
        .await
    }

    /// Every item filed on one Work, any alias, oldest first: the result
    /// records and their dispositions, for `tend work show`.
    /// With `newest`, the newest `limit` items instead (still returned
    /// oldest first), and `has_more` says older ones exist.
    pub async fn for_work(
        &self,
        workspace: String,
        work: String,
        limit: usize,
        newest: bool,
    ) -> Result<ReviewPage, ReviewError> {
        let limit = limit.clamp(1, MAX_LIST_LIMIT);
        self.with(move |connection| {
            let prefix = work_key_prefix(&workspace, &work)?;
            let order = if newest { "DESC" } else { "ASC" };
            let mut statement = connection.prepare(&format!(
                "SELECT body FROM review_items
                 WHERE substr(target_key, 1, length(?1)) = ?1
                 ORDER BY requested_at_ns {order}, rowid {order} LIMIT ?2"
            ))?;
            let fetch = i64::try_from(limit + 1).unwrap_or(i64::MAX);
            let rows =
                statement.query_map(params![prefix, fetch], |row| row.get::<_, String>(0))?;
            let mut items = rows
                .map(|body| Ok(serde_json::from_str(&body?)?))
                .collect::<Result<Vec<ReviewItem>, ReviewError>>()?;
            let has_more = items.len() > limit;
            items.truncate(limit);
            if newest {
                items.reverse();
            }
            Ok(ReviewPage { items, has_more })
        })
        .await
    }

    /// Decided items, most recently decided first: the review half of
    /// "what did I decide". `has_more` as in [`Self::list`].
    pub async fn decided(&self, limit: usize) -> Result<ReviewPage, ReviewError> {
        let limit = limit.clamp(1, MAX_LIST_LIMIT);
        self.with(move |connection| {
            let mut statement = connection.prepare(
                "SELECT body FROM review_items WHERE disposed_at_ns IS NOT NULL
                 ORDER BY disposed_at_ns DESC, rowid DESC LIMIT ?1",
            )?;
            let fetch = i64::try_from(limit + 1).unwrap_or(i64::MAX);
            let rows = statement.query_map(params![fetch], |row| row.get::<_, String>(0))?;
            let mut items = rows
                .map(|body| Ok(serde_json::from_str(&body?)?))
                .collect::<Result<Vec<ReviewItem>, ReviewError>>()?;
            let has_more = items.len() > limit;
            items.truncate(limit);
            Ok(ReviewPage { items, has_more })
        })
        .await
    }

    pub async fn summary(&self) -> Result<ReviewSummary, ReviewError> {
        self.with(|connection| {
            let (open, oldest): (i64, Option<i64>) = connection.query_row(
                "SELECT COUNT(*), MIN(requested_at_ns) FROM review_items
                 WHERE disposed_at_ns IS NULL",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok(ReviewSummary {
                open: u64::try_from(open).unwrap_or(0),
                oldest_requested_at: oldest
                    .and_then(|ns| OffsetDateTime::from_unix_timestamp_nanos(i128::from(ns)).ok()),
            })
        })
        .await
    }

    /// Record a claim already decided, in one transaction: a person who
    /// says "I reviewed this" both asks and answers. Needs an idempotency
    /// key: a retry returns the same item, an open item under that key is
    /// decided, and a different disposition on a decided one conflicts.
    /// Both events are logged.
    pub async fn record(
        &self,
        new: NewReview,
        kind: DispositionKind,
        note: Option<String>,
    ) -> Result<ReviewItem, ReviewError> {
        self.record_classified(new, kind, note, false).await
    }

    /// [`Self::record`] with the classification of the text its summary
    /// was derived from: `summary_external` when that whole text was one of
    /// tend's external wake prompts (Home's Looks Good on a unit whose line
    /// came from one). The flag is stored with the record, so a device's
    /// history and a replay read the summary generic
    /// ([`ReviewItem::hide_external_summary`]).
    pub async fn record_classified(
        &self,
        new: NewReview,
        kind: DispositionKind,
        note: Option<String>,
        summary_external: bool,
    ) -> Result<ReviewItem, ReviewError> {
        new.validate()?;
        if new.idempotency_key.is_none() {
            return Err(ReviewError::Invalid(
                "recording a decided review needs an idempotency key".into(),
            ));
        }
        if let Some(note) = &note {
            bounded("note", note, MAX_NOTE_BYTES, Text::Prose)?;
        }
        // The caller's classification only adds: tendd classifies every
        // summary itself.
        let summary_external = if summary_external {
            Some(SummaryExternal::External)
        } else {
            self.summary_external(&new, true).await
        };
        let filed = Filing {
            patch: self.capture_patch(&new).await,
            new,
            summary_external,
        };
        self.with(move |connection| {
            record(connection, filed, kind, note, OffsetDateTime::now_utc())
        })
        .await
    }

    /// Record a disposition. Repeating the same disposition is idempotent;
    /// a different one on a disposed item conflicts.
    pub async fn dispose(
        &self,
        id: String,
        kind: DispositionKind,
        by: ReviewActor,
        note: Option<String>,
    ) -> Result<ReviewItem, ReviewError> {
        by.validate_client()?;
        if let Some(note) = &note {
            bounded("note", note, MAX_NOTE_BYTES, Text::Prose)?;
        }
        self.with(move |connection| {
            dispose(
                connection,
                &id,
                kind.into(),
                by,
                note,
                Exact::Kind,
                true,
                OffsetDateTime::now_utc(),
            )
            .map(|(item, _)| item)
        })
        .await
    }

    /// Accepted Work results whose closure has not finished, oldest first
    /// (`work_closures` rows not applied), with where it got to.
    pub async fn pending_work_closes(&self) -> Result<Vec<PendingClose>, ReviewError> {
        self.with(|connection| {
            let mut statement = connection.prepare(
                "SELECT i.body, c.phase, c.previous_stage FROM work_closures c
                 JOIN review_items i ON i.id = c.item_id
                 WHERE c.applied_at_ns IS NULL ORDER BY c.at_ns, c.rowid",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            rows.map(|row| {
                let (body, phase, previous) = row?;
                Ok(PendingClose {
                    item: serde_json::from_str(&body)?,
                    phase: match phase {
                        1 => ClosePhase::WritingDone,
                        2 => ClosePhase::PuttingBack,
                        _ => ClosePhase::Intent,
                    },
                    previous: previous.and_then(|stage| serde_json::from_str(&stage).ok()),
                })
            })
            .collect::<Result<Vec<_>, ReviewError>>()
        })
        .await
    }

    /// Record, before Done is written to the Work, what its stage was: the
    /// next settle can then put it back whatever happened in between.
    pub async fn mark_writing_done(
        &self,
        id: String,
        previous: crate::work::WorkStage,
    ) -> Result<(), ReviewError> {
        let previous = serde_json::to_string(&previous)?;
        self.with(move |connection| {
            connection.execute(
                "UPDATE work_closures SET phase = 1, previous_stage = ?2
                 WHERE item_id = ?1 AND applied_at_ns IS NULL AND phase = 0",
                params![id, previous],
            )?;
            Ok(())
        })
        .await
    }

    /// The Work was put back after a failed fence: the closure is finished.
    pub async fn mark_put_back(&self, id: String) -> Result<(), ReviewError> {
        self.with(move |connection| {
            connection.execute(
                "UPDATE work_closures SET applied_at_ns = ?2
                 WHERE item_id = ?1 AND applied_at_ns IS NULL AND phase = 2",
                params![id, nanos(OffsetDateTime::now_utc())],
            )?;
            Ok(())
        })
        .await
    }

    /// Take Clean up's hold on a Work (`work_hold_v1`) only while `accepted`
    /// is its newest result, accepted and having closed it. Checked and taken
    /// under the store's connection lock, the one every insertion takes, and
    /// an insertion on a held Work is refused: no result can land between the
    /// check and the hold, or while it stands.
    pub async fn take_hold_if_newest(
        &self,
        identity: crate::work::WorkIdentity,
        accepted: String,
        ttl: std::time::Duration,
    ) -> Result<Result<String, String>, ReviewError> {
        self.with(move |connection| {
            if newest_on_work(connection, &identity.workspace_id, &identity.work_id)?.as_deref()
                != Some(accepted.as_str())
            {
                return Ok(Err(
                    "the accepted result is not the task's newest any more".into()
                ));
            }
            let item = load(connection, &accepted)?
                .ok_or_else(|| ReviewError::NotFound(accepted.clone()))?;
            let closed = item
                .disposition
                .as_ref()
                .is_some_and(|d| d.kind == DispositionKind::Accepted)
                && item
                    .work_close
                    .as_ref()
                    .is_some_and(|close| close.state == WorkCloseState::Done);
            if !closed {
                return Ok(Err("the result did not close the task".into()));
            }
            Ok(crate::work_hold::take(&identity, ttl))
        })
        .await
    }

    /// Whether `id` is still the newest item filed on its Work.
    pub async fn is_newest_on_work(
        &self,
        id: String,
        workspace: String,
        work: String,
    ) -> Result<bool, ReviewError> {
        self.with(move |connection| {
            Ok(newest_on_work(connection, &workspace, &work)?.as_deref() == Some(id.as_str()))
        })
        .await
    }

    /// Record what closing an accepted result's Work did. Only a pending
    /// closure changes; anything else returns the item as it is.
    pub async fn finish_work_close(
        &self,
        id: String,
        state: WorkCloseState,
        reason: Option<String>,
    ) -> Result<ReviewItem, ReviewError> {
        self.with(move |connection| {
            finish_work_close(
                connection,
                &id,
                state,
                reason,
                false,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }

    /// [`Self::finish_work_close`] recording `done` only while the item is
    /// still its Work's newest result, checked in the same transaction (the
    /// current-result fence). A result filed since records `left_open`
    /// instead. Returns the item and whether the fence held.
    pub async fn finish_work_done_fenced(
        &self,
        id: String,
    ) -> Result<(ReviewItem, bool), ReviewError> {
        self.with(move |connection| {
            let item = finish_work_close(
                connection,
                &id,
                WorkCloseState::Done,
                None,
                true,
                OffsetDateTime::now_utc(),
            )?;
            let held = item
                .work_close
                .as_ref()
                .is_some_and(|close| close.state == WorkCloseState::Done);
            Ok((item, held))
        })
        .await
    }

    /// [`Self::dispose`] for a caller that must not be told a different
    /// decision was recorded: an existing disposition matches only when its
    /// kind **and** note are the same, checked in the same transaction.
    /// Returns the item and whether it was already decided this way (a
    /// replay); anything else already recorded is a conflict.
    pub async fn dispose_exact(
        &self,
        id: String,
        kind: impl Into<ReviewAction>,
        by: ReviewActor,
        note: Option<String>,
    ) -> Result<(ReviewItem, bool), ReviewError> {
        self.dispose_content(id, kind.into(), by, note, None).await
    }

    pub(crate) async fn dispose_exact_at_generation(
        &self,
        id: String,
        kind: impl Into<ReviewAction>,
        by: ReviewActor,
        note: Option<String>,
        generation: u64,
    ) -> Result<(ReviewItem, bool), ReviewError> {
        self.dispose_content(id, kind.into(), by, note, Some(generation))
            .await
    }

    async fn dispose_content(
        &self,
        id: String,
        kind: ReviewAction,
        by: ReviewActor,
        note: Option<String>,
        generation: Option<u64>,
    ) -> Result<(ReviewItem, bool), ReviewError> {
        by.validate_client()?;
        if let Some(note) = &note {
            bounded("note", note, MAX_NOTE_BYTES, Text::Prose)?;
        }
        self.with(move |connection| {
            dispose(
                connection,
                &id,
                kind,
                by,
                note,
                Exact::Content { generation },
                true,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }

    /// [`Self::dispose`] (or, with `exact`, [`Self::dispose_exact`]) where
    /// the caller says whether a person's acceptance may close the Work:
    /// tendd passes false for a request from an agent's pane, whatever
    /// actor it declares.
    pub async fn dispose_closing(
        &self,
        id: String,
        kind: impl Into<ReviewAction>,
        by: ReviewActor,
        note: Option<String>,
        exact: bool,
        may_close: bool,
    ) -> Result<(ReviewItem, bool), ReviewError> {
        by.validate_client()?;
        if let Some(note) = &note {
            bounded("note", note, MAX_NOTE_BYTES, Text::Prose)?;
        }
        let kind = kind.into();
        self.with(move |connection| {
            dispose(
                connection,
                &id,
                kind,
                by,
                note,
                if exact {
                    Exact::Content { generation: None }
                } else {
                    Exact::Kind
                },
                may_close,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }

    /// [`Self::dispose_exact`] for a person's decision sent under a client
    /// key (`decision_submission_v1`), checked in the same transaction: a
    /// `generation` other than the item's is [`ReviewError::Changed`]; an
    /// existing disposition is a replay only when recorded under the same
    /// key and sender with the same kind and note, anything else a
    /// conflict. `may_close` as in [`Self::dispose_closing`].
    #[allow(clippy::too_many_arguments)] // the decision, its submission, and whether it may close
    pub async fn dispose_submitted(
        &self,
        id: String,
        kind: impl Into<ReviewAction>,
        by: ReviewActor,
        note: Option<String>,
        generation: Option<u64>,
        submission: crate::decision::Submission,
        may_close: bool,
    ) -> Result<(ReviewItem, bool), ReviewError> {
        by.validate_client()?;
        if let Some(note) = &note {
            bounded("note", note, MAX_NOTE_BYTES, Text::Prose)?;
        }
        if !submission.valid() {
            return Err(ReviewError::Invalid("invalid submission".into()));
        }
        let kind = kind.into();
        self.with(move |connection| {
            dispose(
                connection,
                &id,
                kind,
                by,
                note,
                Exact::Submitted {
                    generation,
                    submission,
                },
                may_close,
                OffsetDateTime::now_utc(),
            )
        })
        .await
    }
}

/// Clean up holds the Work (`work_hold_v1`): no new result on it until
/// the hold is released.
fn refuse_if_held(target: &ReviewTarget) -> Result<(), ReviewError> {
    if let ReviewTarget::Work {
        workspace, work, ..
    } = target
    {
        if crate::work_hold::is_held(&crate::work::WorkIdentity::new(
            workspace.clone(),
            work.clone(),
        )) {
            return Err(ReviewError::Conflict(crate::work_hold::HELD.into()));
        }
    }
    Ok(())
}

/// Target keys are JSON tuples ("work", workspace, work, alias); matching
/// this encoded prefix selects every alias of one Work and nothing else (a
/// quote inside a name stays escaped).
fn work_key_prefix(workspace: &str, work: &str) -> Result<String, ReviewError> {
    let mut prefix = serde_json::to_string(&("work", workspace, work))?;
    prefix.pop();
    prefix.push(',');
    Ok(prefix)
}

/// The id of the newest item filed on one Work, any alias.
fn newest_on_work(
    connection: &Connection,
    workspace: &str,
    work: &str,
) -> Result<Option<String>, ReviewError> {
    let prefix = work_key_prefix(workspace, work)?;
    Ok(connection
        .query_row(
            "SELECT id FROM review_items
             WHERE substr(target_key, 1, length(?1)) = ?1
             ORDER BY requested_at_ns DESC, rowid DESC LIMIT 1",
            params![prefix],
            |row| row.get::<_, String>(0),
        )
        .optional()?)
}

fn finish_work_close(
    connection: &mut Connection,
    id: &str,
    state: WorkCloseState,
    reason: Option<String>,
    fenced: bool,
    now: OffsetDateTime,
) -> Result<ReviewItem, ReviewError> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut item = load(&tx, id)?.ok_or_else(|| ReviewError::NotFound(id.to_owned()))?;
    let (state, reason) = match (&item.target, fenced) {
        (
            ReviewTarget::Work {
                workspace, work, ..
            },
            true,
        ) if newest_on_work(&tx, workspace, work)?.as_deref() != Some(id) => {
            (WorkCloseState::LeftOpen, Some(NEWER_RESULT.to_owned()))
        }
        _ => (state, reason),
    };
    let row: Option<(Option<i64>, i64)> = tx
        .query_row(
            "SELECT applied_at_ns, phase FROM work_closures WHERE item_id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    // Not pending (never was, or already finished), or already decided and
    // being put back: what is recorded stands.
    let Some((None, phase)) = row else {
        return Ok(item);
    };
    if phase == 2 {
        return Ok(item);
    }
    item.work_close = Some(WorkClose {
        state,
        reason,
        at: now,
    });
    tx.execute(
        "UPDATE review_items SET body = ?2 WHERE id = ?1",
        params![id, serde_json::to_string(&item)?],
    )?;
    // Left open after Done was written to the Work: finished only once the
    // Work is put back (`mark_put_back`).
    if state == WorkCloseState::LeftOpen && phase == 1 {
        tx.execute(
            "UPDATE work_closures SET phase = 2 WHERE item_id = ?1",
            params![id],
        )?;
    } else {
        tx.execute(
            "UPDATE work_closures SET applied_at_ns = ?2 WHERE item_id = ?1",
            params![id, nanos(now)],
        )?;
    }
    let event = match state {
        WorkCloseState::Done => "work_done",
        WorkCloseState::LeftOpen | WorkCloseState::Pending => "work_left_open",
    };
    tx.execute(
        "INSERT INTO review_events (item_id, at_ns, event, actor_kind) VALUES (?1, ?2, ?3, 'policy')",
        params![id, nanos(now), event],
    )?;
    tx.commit()?;
    Ok(item)
}

/// How an existing disposition must match for a new one to be a replay.
enum Exact {
    /// The same kind.
    Kind,
    /// The same kind and note.
    Content { generation: Option<u64> },
    /// The same kind, note and submission; and the item at `generation`.
    Submitted {
        generation: Option<u64>,
        submission: crate::decision::Submission,
    },
}

/// Create the database owner-only, or tighten an existing one, through the
/// opened handle before `SQLite` touches it. Refuses a symlink, and a path
/// that changed between the check and the open. Not an atomic no-follow open:
/// the 0700 parent directory is what keeps other users out.
fn prepare_file(path: &Path) -> Result<(), ReviewError> {
    let refuse =
        || ReviewError::Storage("review store must be a regular file, not a symlink".into());
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(refuse());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let opened = file.metadata()?;
        let named = std::fs::symlink_metadata(path)?;
        if !opened.is_file() || opened.ino() != named.ino() || opened.dev() != named.dev() {
            return Err(refuse());
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    drop(file);
    secure_sidecars(path)
}

/// Owner-only permissions on existing WAL and shared-memory files.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
fn secure_sidecars(path: &Path) -> Result<(), ReviewError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["-wal", "-shm"] {
            let mut candidate = path.as_os_str().to_os_string();
            candidate.push(suffix);
            let candidate = PathBuf::from(candidate);
            if candidate.exists() {
                std::fs::set_permissions(candidate, std::fs::Permissions::from_mode(0o600))?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn load(connection: &Connection, id: &str) -> Result<Option<ReviewItem>, ReviewError> {
    connection
        .query_row(
            "SELECT body FROM review_items WHERE id = ?1",
            params![id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|body| serde_json::from_str(&body).map_err(ReviewError::from))
        .transpose()
}

struct Filing {
    new: NewReview,
    patch: Option<crate::review_evidence::filed::FiledPatch>,
    /// The summary was derived from an external wake prompt
    /// ([`ReviewItem::summary_external`]).
    summary_external: Option<SummaryExternal>,
}

fn accepted_patch(
    tx: &rusqlite::Transaction<'_>,
    item: &ReviewItem,
    action: ReviewAction,
) -> Result<Option<crate::review_evidence::filed::AcceptedPatch>, ReviewError> {
    if action.kind() != DispositionKind::Accepted {
        return Ok(None);
    }
    let row: Option<(Option<String>, String, Option<String>)> = tx
        .query_row(
            "SELECT digest, checkout_digest, json_extract(evidence, '$.base_revision') FROM filed_patches WHERE item_id = ?1",
            [&item.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((digest, checkout_digest, base_revision)) = row else {
        return Ok(None);
    };
    let incomplete = item.patch_incomplete.clone();
    if digest.is_none()
        && (action != ReviewAction::AcceptWithoutCompletePatch || incomplete.is_none())
    {
        return Err(ReviewError::Invalid(
            "Patch incomplete. Review the omissions and confirm Accept without a complete patch."
                .into(),
        ));
    }
    Ok(Some(crate::review_evidence::filed::AcceptedPatch {
        digest,
        base_revision,
        incomplete,
        generation: item.generation,
        checkout_digest,
    }))
}

fn create(
    connection: &mut Connection,
    filing: Filing,
    verification: Option<crate::work_verify::Verification>,
    binding: Option<crate::launch_identity::LaunchBinding>,
    now: OffsetDateTime,
) -> Result<ReviewItem, ReviewError> {
    let new = &filing.new;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    refuse_if_held(&new.target)?;
    if let Some(key) = &new.idempotency_key {
        let existing: Option<String> = tx
            .query_row(
                "SELECT body FROM review_items WHERE idempotency_key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(body) = existing {
            let item: ReviewItem = serde_json::from_str(&body)?;
            if item.target != new.target {
                return Err(ReviewError::Conflict(format!(
                    "idempotency key {key:?} already names review {} for another target",
                    item.id
                )));
            }
            return Ok(item);
        }
    }
    let item = insert(&tx, filing, verification, binding, now)?;
    tx.commit()?;
    Ok(item)
}

fn insert(
    tx: &rusqlite::Transaction<'_>,
    filing: Filing,
    verification: Option<crate::work_verify::Verification>,
    binding: Option<crate::launch_identity::LaunchBinding>,
    now: OffsetDateTime,
) -> Result<ReviewItem, ReviewError> {
    let Filing {
        new,
        patch,
        summary_external,
    } = filing;
    let target_key = new.target.key();
    let previous: i64 = tx.query_row(
        "SELECT COALESCE(MAX(generation), 0) FROM review_items WHERE target_key = ?1",
        params![target_key],
        |row| row.get(0),
    )?;
    let item = ReviewItem {
        id: format!("rv_{}", uuid::Uuid::new_v4().simple()),
        target: new.target,
        generation: u64::try_from(previous).unwrap_or(0) + 1,
        verification,
        patch_incomplete: patch.as_ref().and_then(|p| match &p.evidence {
            crate::review_evidence::DiffStatus::Unavailable { message, .. } => {
                Some(message.clone())
            }
            crate::review_evidence::DiffStatus::Available { .. } => None,
        }),
        summary: new.summary,
        summary_external,
        card_keys: None,
        anchor: new.anchor,
        idempotency_key: new.idempotency_key,
        requested_at: now,
        requested_by: new.requested_by,
        decision: new
            .decision
            .and_then(crate::decision::Decision::into_option),
        disposition: None,
        work_close: None,
        bound_by_launch: binding.map(Box::new),
    };
    tx.execute(
        "INSERT INTO review_items
           (id, target_key, generation, idempotency_key, requested_at_ns, body)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            item.id,
            target_key,
            i64::try_from(item.generation).unwrap_or(i64::MAX),
            item.idempotency_key,
            nanos(now),
            serde_json::to_string(&item)?,
        ],
    )?;
    tx.execute(
        "INSERT INTO review_events (item_id, at_ns, event, actor_kind) VALUES (?1, ?2, 'requested', ?3)",
        params![item.id, nanos(now), item.requested_by.kind.as_str()],
    )?;
    if let Some(patch) = patch {
        let digest = match &patch.evidence {
            crate::review_evidence::DiffStatus::Available { patch_digest, .. } => {
                patch_digest.as_deref()
            }
            crate::review_evidence::DiffStatus::Unavailable { .. } => None,
        };
        tx.execute("INSERT INTO filed_patches (item_id, evidence, omissions, digest, checkout_digest) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![item.id, serde_json::to_string(&patch.evidence)?, serde_json::to_string(&patch.omissions)?, digest, patch.checkout_digest])?;
    }
    Ok(item)
}

/// What a turn result's transaction holds it to ([`crate::turn_result`]).
#[derive(Debug, Clone)]
pub struct TurnClaim {
    /// When the turn's prompt was submitted.
    pub began: OffsetDateTime,
    /// The idempotency-key prefix every turn result carries.
    pub prefix: &'static str,
    /// Orders turn results: a later turn's key sorts after.
    pub ended: i128,
}

fn turn_end(item: &ReviewItem, prefix: &str) -> Option<i128> {
    item.idempotency_key
        .as_deref()?
        .strip_prefix(prefix)?
        .rsplit(':')
        .next()?
        .parse()
        .ok()
}

fn work_items(
    tx: &rusqlite::Transaction<'_>,
    workspace: &str,
    work: &str,
) -> Result<Vec<ReviewItem>, ReviewError> {
    let prefix = work_key_prefix(workspace, work)?;
    let mut statement =
        tx.prepare("SELECT body FROM review_items WHERE substr(target_key, 1, length(?1)) = ?1")?;
    let rows = statement.query_map(params![prefix], |row| row.get::<_, String>(0))?;
    rows.map(|body| Ok(serde_json::from_str(&body?)?)).collect()
}

/// Withdraw `items` in `tx` (open ones only), as tend.
fn withdraw_in(
    tx: &rusqlite::Transaction<'_>,
    items: impl IntoIterator<Item = ReviewItem>,
    by: &ReviewActor,
    note: &str,
    now: OffsetDateTime,
) -> Result<(), ReviewError> {
    for mut item in items.into_iter().filter(ReviewItem::is_open) {
        item.disposition = Some(ReviewDisposition {
            kind: DispositionKind::Withdrawn,
            by: by.clone(),
            at: now,
            note: Some(note.to_owned()),
            submission: None,
            accepted_patch: None,
        });
        tx.execute(
            "UPDATE review_items SET disposed_at_ns = ?2, body = ?3 WHERE id = ?1",
            params![item.id, nanos(now), serde_json::to_string(&item)?],
        )?;
        tx.execute(
            "INSERT INTO review_events (item_id, at_ns, event, actor_kind) VALUES (?1, ?2, ?3, ?4)",
            params![
                item.id,
                nanos(now),
                DispositionKind::Withdrawn.as_str(),
                by.kind.as_str()
            ],
        )?;
    }
    Ok(())
}

/// [`ReviewStore::create_turn_result`] in one transaction.
fn create_turn_result(
    connection: &mut Connection,
    filing: Filing,
    verification: Option<crate::work_verify::Verification>,
    binding: Option<crate::launch_identity::LaunchBinding>,
    claim: &TurnClaim,
    now: OffsetDateTime,
) -> Result<Option<ReviewItem>, ReviewError> {
    let new = &filing.new;
    let ReviewTarget::Work {
        workspace, work, ..
    } = &new.target
    else {
        return Ok(None);
    };
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    refuse_if_held(&new.target)?;
    let items = work_items(&tx, workspace, work)?;
    let superseded = items.iter().any(|item| match turn_end(item, claim.prefix) {
        // A result of this turn or a later one is already there.
        Some(ended) => ended >= claim.ended,
        // The agent reported its own result since the turn began, or the
        // person accepted one (the Work closed or is closing).
        None => item.requested_at >= claim.began,
    }) || items.iter().any(|item| {
        item.disposition
            .as_ref()
            .is_some_and(|d| d.kind == DispositionKind::Accepted && d.at >= claim.began)
    });
    if superseded {
        return Ok(None);
    }
    let by = new.requested_by.clone();
    let item = insert(&tx, filing, verification, binding, now)?;
    let older = items
        .into_iter()
        .filter(|old| turn_end(old, claim.prefix).is_some());
    withdraw_in(&tx, older, &by, "replaced by the agent's next turn", now)?;
    tx.commit()?;
    Ok(Some(item))
}

/// [`ReviewStore::withdraw_turn_results`] in one transaction.
fn withdraw_turn_results(
    connection: &mut Connection,
    work: &crate::work::WorkIdentity,
    prefix: &str,
    only: Option<&str>,
    by: &ReviewActor,
    note: &str,
    now: OffsetDateTime,
) -> Result<(), ReviewError> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let open = work_items(&tx, &work.workspace_id, &work.work_id)?
        .into_iter()
        .filter(|item| turn_end(item, prefix).is_some())
        .filter(|item| only.is_none_or(|id| item.id == id));
    withdraw_in(&tx, open, by, note, now)?;
    tx.commit()?;
    Ok(())
}

/// [`ReviewStore::create_superseding`] in one transaction.
fn create_superseding(
    connection: &mut Connection,
    filing: Filing,
    verification: Option<crate::work_verify::Verification>,
    binding: Option<crate::launch_identity::LaunchBinding>,
    prefix: &str,
    note: &str,
    now: OffsetDateTime,
) -> Result<ReviewItem, ReviewError> {
    let new = &filing.new;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    refuse_if_held(&new.target)?;
    if let Some(key) = &new.idempotency_key {
        let existing: Option<String> = tx
            .query_row(
                "SELECT body FROM review_items WHERE idempotency_key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(body) = existing {
            // A replay: the original stands and nothing else changes.
            let item: ReviewItem = serde_json::from_str(&body)?;
            if item.target != new.target {
                return Err(ReviewError::Conflict(format!(
                    "idempotency key {key:?} already names review {} for another target",
                    item.id
                )));
            }
            return Ok(item);
        }
    }
    let item = insert(&tx, filing, verification, binding, now)?;
    let own_result =
        item.requested_by.kind == ActorKind::Agent && turn_end(&item, prefix).is_none();
    if let (
        true,
        ReviewTarget::Work {
            workspace, work, ..
        },
    ) = (own_result, &item.target)
    {
        // The agent's own result replaces the turn results filed before it,
        // never a later turn's.
        let older = work_items(&tx, workspace, work)?
            .into_iter()
            .filter(|old| old.id != item.id && old.requested_at < item.requested_at)
            .filter(|old| turn_end(old, prefix).is_some());
        withdraw_in(&tx, older, &item.requested_by, note, now)?;
    }
    tx.commit()?;
    Ok(item)
}

fn record(
    connection: &mut Connection,
    filing: Filing,
    kind: DispositionKind,
    note: Option<String>,
    now: OffsetDateTime,
) -> Result<ReviewItem, ReviewError> {
    let new = &filing.new;
    let by = new.requested_by.clone();
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    refuse_if_held(&new.target)?;
    let key = new.idempotency_key.clone().unwrap_or_default();
    let existing: Option<String> = tx
        .query_row(
            "SELECT body FROM review_items WHERE idempotency_key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?;
    let mut item = if let Some(body) = existing {
        let item: ReviewItem = serde_json::from_str(&body)?;
        if item.target != new.target {
            return Err(ReviewError::Conflict(format!(
                "idempotency key {key:?} already names review {} for another target",
                item.id
            )));
        }
        if let Some(existing) = &item.disposition {
            if existing.kind == kind {
                return Ok(item);
            }
            return Err(ReviewError::Conflict(format!(
                "review {} is already {}",
                item.id,
                existing.kind.as_str()
            )));
        }
        item
    } else {
        insert(&tx, filing, None, None, now)?
    };
    let actor_kind = by.kind;
    item.disposition = Some(ReviewDisposition {
        accepted_patch: accepted_patch(&tx, &item, kind.into())?,
        kind,
        by,
        at: now,
        note,
        submission: None,
    });
    tx.execute(
        "UPDATE review_items SET disposed_at_ns = ?2, body = ?3 WHERE id = ?1",
        params![item.id, nanos(now), serde_json::to_string(&item)?],
    )?;
    tx.execute(
        "INSERT INTO review_events (item_id, at_ns, event, actor_kind) VALUES (?1, ?2, ?3, ?4)",
        params![item.id, nanos(now), kind.as_str(), actor_kind.as_str()],
    )?;
    tx.commit()?;
    Ok(item)
}

#[allow(clippy::too_many_arguments)] // one transaction over the item and its event log
fn dispose(
    connection: &mut Connection,
    id: &str,
    action: ReviewAction,
    by: ReviewActor,
    note: Option<String>,
    exact: Exact,
    may_close: bool,
    now: OffsetDateTime,
) -> Result<(ReviewItem, bool), ReviewError> {
    let kind = action.kind();
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut item = load(&tx, id)?.ok_or_else(|| ReviewError::NotFound(id.to_owned()))?;
    if let Some(existing) = &item.disposition {
        let same = match &exact {
            Exact::Kind => existing.kind == kind,
            Exact::Content { .. } => existing.kind == kind && existing.note == note,
            Exact::Submitted { submission, .. } => {
                existing.kind == kind
                    && existing.note == note
                    && existing.submission.as_ref().is_some_and(|recorded| {
                        recorded.key == submission.key && recorded.actor == submission.actor
                    })
            }
        };
        if same {
            return Ok((item, true));
        }
        if matches!(exact, Exact::Submitted { .. }) {
            return Err(ReviewError::Conflict(format!(
                "review {id} is already {}",
                existing.kind.as_str()
            )));
        }
        if existing.kind == kind {
            return Err(ReviewError::Conflict(format!(
                "review {id} is already {} with a different note",
                existing.kind.as_str()
            )));
        }
        return Err(ReviewError::Conflict(format!(
            "review {id} is already {}",
            existing.kind.as_str()
        )));
    }
    let submission = match exact {
        Exact::Submitted {
            generation: Some(seen),
            ..
        }
        | Exact::Content {
            generation: Some(seen),
        } if seen != item.generation => {
            return Err(ReviewError::Changed {
                id: id.to_owned(),
                generation: item.generation,
            });
        }
        Exact::Submitted { submission, .. } => Some(submission),
        Exact::Kind | Exact::Content { .. } => None,
    };
    let actor_kind = by.kind;
    item.disposition = Some(ReviewDisposition {
        accepted_patch: accepted_patch(&tx, &item, action)?,
        kind,
        by,
        at: now,
        note,
        submission,
    });
    // A person accepting a Work's result closes the Work, in this same
    // transaction: only its newest result, so an older review never closes
    // newer work.
    if let (
        true,
        DispositionKind::Accepted,
        ActorKind::User,
        ReviewTarget::Work {
            workspace, work, ..
        },
    ) = (may_close, kind, actor_kind, &item.target)
    {
        let newest = newest_on_work(&tx, workspace, work)?;
        item.work_close = Some(if newest.as_deref() == Some(id) {
            tx.execute(
                "INSERT OR IGNORE INTO work_closures (item_id, at_ns) VALUES (?1, ?2)",
                params![id, nanos(now)],
            )?;
            WorkClose {
                state: WorkCloseState::Pending,
                reason: None,
                at: now,
            }
        } else {
            WorkClose {
                state: WorkCloseState::LeftOpen,
                reason: Some(NEWER_RESULT.into()),
                at: now,
            }
        });
    }
    tx.execute(
        "UPDATE review_items SET disposed_at_ns = ?2, body = ?3 WHERE id = ?1",
        params![id, nanos(now), serde_json::to_string(&item)?],
    )?;
    tx.execute(
        "INSERT INTO review_events (item_id, at_ns, event, actor_kind) VALUES (?1, ?2, ?3, ?4)",
        params![id, nanos(now), kind.as_str(), actor_kind.as_str()],
    )?;
    tx.commit()?;
    Ok((item, false))
}

#[cfg(test)]
mod tests {
    /// A device's copy of a decided review: what Accept bound keeps its
    /// generation and checkout binding, never the raw tree delta's digest.
    #[test]
    fn a_devices_review_never_carries_the_accepted_patch_digest() {
        use crate::review_evidence::filed::AcceptedPatch;
        let mut item = ReviewItem {
            id: "rv_1".into(),
            target: ReviewTarget::Session {
                provider: None,
                session_id: "s".into(),
            },
            generation: 2,
            verification: None,
            patch_incomplete: None,
            summary: "done".into(),
            summary_external: Some(SummaryExternal::Ordinary),
            card_keys: None,
            anchor: None,
            idempotency_key: None,
            requested_at: OffsetDateTime::UNIX_EPOCH,
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
            disposition: Some(ReviewDisposition {
                kind: DispositionKind::Accepted,
                by: ReviewActor {
                    kind: ActorKind::User,
                    label: None,
                },
                at: OffsetDateTime::UNIX_EPOCH,
                note: None,
                submission: None,
                accepted_patch: Some(AcceptedPatch {
                    digest: Some("d".repeat(64)),
                    base_revision: None,
                    incomplete: None,
                    generation: 2,
                    checkout_digest: "c".repeat(64),
                }),
            }),
            work_close: None,
            bound_by_launch: None,
        };
        let owner = serde_json::to_string(&item).unwrap();
        assert!(owner.contains(&"d".repeat(64)));
        item.hide_external_summary();
        let device = serde_json::to_value(&item).unwrap();
        let patch = &device["disposition"]["accepted_patch"];
        assert!(patch.get("digest").is_none(), "{device}");
        assert_eq!(patch["generation"], 2);
        assert!(!device.to_string().contains(&"d".repeat(64)), "{device}");
    }

    use super::*;

    fn session(id: &str) -> ReviewTarget {
        ReviewTarget::Session {
            provider: Some("claude".into()),
            session_id: id.into(),
        }
    }

    fn claim(target: ReviewTarget, key: Option<&str>) -> NewReview {
        NewReview {
            target,
            summary: "check the migration".into(),
            anchor: None,
            idempotency_key: key.map(Into::into),
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: Some("impl".into()),
            },
            decision: None,
        }
    }

    /// A summary stored by a build that did not classify it (no
    /// `summary_external`) reads generic for a device, also when an
    /// idempotent retry returns it; the owner reads it as stored. A summary
    /// classified ordinary reads as stored for both.
    #[tokio::test]
    async fn a_legacy_unclassified_summary_reads_generic_on_a_device() {
        let reviews = ReviewStore::in_memory();
        let legacy = reviews
            .with(|connection| {
                let mut new = claim(session("legacy"), Some("home:legacy"));
                new.summary = "Built the parser".into();
                create(
                    connection,
                    Filing {
                        new,
                        patch: None,
                        summary_external: None,
                    },
                    None,
                    None,
                    OffsetDateTime::now_utc(),
                )
            })
            .await
            .unwrap();
        assert_eq!(legacy.summary_external, None);
        // An idempotent retry of the same key returns the stored item.
        let mut retry = claim(session("legacy"), Some("home:legacy"));
        retry.summary = "Built the parser".into();
        let returned = reviews
            .record(retry, DispositionKind::Accepted, None)
            .await
            .unwrap();
        assert_eq!(returned.id, legacy.id);
        assert_eq!(returned.summary, "Built the parser");
        let mut device = returned.clone();
        device.hide_external_summary();
        assert_eq!(device.summary, GENERIC_HOME_SUMMARY);
        assert_eq!(device.summary_external, None);
        // A summary classified when it was stored reads as stored.
        let mut fresh = claim(session("fresh"), None);
        fresh.summary = "Built the lexer".into();
        let item = reviews.create(fresh).await.unwrap();
        assert_eq!(item.summary_external, Some(SummaryExternal::Ordinary));
        let mut device = item.clone();
        device.hide_external_summary();
        assert_eq!(device.summary, "Built the lexer");
        assert_eq!(device.summary_external, None);
    }

    /// Two Looks Good records of the same unit whose keys differ only in
    /// the digest (the operator's copy changed in a moment a device never
    /// sees), a Send back and an agent's own key: a device reads each Home
    /// key as its action's prefix alone, the same for both records, and an
    /// agent's key as it is.
    #[tokio::test]
    async fn a_device_reads_a_home_key_as_its_prefix() {
        let reviews = ReviewStore::in_memory();
        let mut keys = Vec::new();
        for key in [
            "home:aa11",
            "home:bb22",
            "home-sendback:cc33",
            "agent-key-1",
        ] {
            let item = reviews
                .create(claim(session(key), Some(key)))
                .await
                .unwrap();
            let mut device = item.clone();
            device.hide_external_summary();
            keys.push(device.idempotency_key);
        }
        assert_eq!(keys[0].as_deref(), Some("home:"));
        assert_eq!(keys[0], keys[1]);
        assert_eq!(keys[2].as_deref(), Some("home-sendback:"));
        assert_eq!(keys[3].as_deref(), Some("agent-key-1"));
    }

    /// A paired device's Older preview never shows a result summary stored
    /// from an external wake (before an upgrade): the host that holds it
    /// reads it as a generic one for the `ios` surface; anyone else reads it
    /// as stored.
    #[tokio::test]
    async fn a_device_older_preview_never_shows_a_stored_wake_summary() {
        use crate::collaboration::{
            older::{self, Fence, Kind, OnHost, Status},
            CollaborationOptions, CollaborationStore,
        };
        let wake = "[tend] reply from unknown@ about your external assignment";
        let reviews = ReviewStore::in_memory();
        let item = reviews
            .with(|connection| {
                let mut new = claim(session("standalone"), None);
                new.summary = wake.into();
                create(
                    connection,
                    Filing {
                        new,
                        patch: None,
                        summary_external: None,
                    },
                    None,
                    None,
                    OffsetDateTime::now_utc() - time::Duration::days(4),
                )
            })
            .await
            .unwrap();
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let registry = crate::state::Store::default();
        let preview = |surface: &str| OnHost {
            node_id: None,
            items: vec![Fence {
                id: item.id.clone(),
                kind: Kind::Result,
                generation: item.generation,
            }],
            confirm: false,
            actor: "operator".into(),
            surface: surface.into(),
        };
        let device = older::on_host(&collaboration, &registry, &reviews, preview("ios"))
            .await
            .unwrap();
        assert_eq!(device[0].status, Status::Eligible);
        assert_eq!(device[0].title.as_deref(), Some(GENERIC_SUMMARY));
        let web = older::on_host(&collaboration, &registry, &reviews, preview("web"))
            .await
            .unwrap();
        assert_eq!(web[0].title.as_deref(), Some(wake));
        // The stored item is unchanged.
        assert_eq!(reviews.get(item.id.clone()).await.unwrap().summary, wake);
    }

    #[tokio::test]
    async fn older_marks_only_standalone_non_blocking_results_reviewed() {
        use crate::collaboration::{
            older::{self, Fence, Kind, OnHost, Status},
            CollaborationOptions, CollaborationStore,
        };
        let reviews = ReviewStore::in_memory();
        let items = reviews
            .with(|connection| {
                let at = OffsetDateTime::now_utc() - time::Duration::days(4);
                let plain = create(
                    connection,
                    Filing {
                        new: claim(session("standalone"), None),
                        patch: None,
                        summary_external: None,
                    },
                    None,
                    None,
                    at,
                )?;
                let mut options = claim(session("decision"), None);
                options.decision = Some(crate::decision::Decision {
                    options: vec!["Deploy".into()],
                    ..crate::decision::Decision::default()
                });
                let blocking = create(
                    connection,
                    Filing {
                        new: options,
                        patch: None,
                        summary_external: None,
                    },
                    None,
                    None,
                    at,
                )?;
                Ok([plain, blocking])
            })
            .await
            .unwrap();
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let registry = crate::state::Store::default();
        let request = OnHost {
            node_id: None,
            items: items
                .iter()
                .map(|item| Fence {
                    id: item.id.clone(),
                    kind: Kind::Result,
                    generation: item.generation,
                })
                .collect(),
            confirm: false,
            actor: "operator".into(),
            surface: "web".into(),
        };
        let read = |confirm| {
            older::on_host(
                &collaboration,
                &registry,
                &reviews,
                OnHost {
                    confirm,
                    ..request.clone()
                },
            )
        };
        let preview = read(false).await.unwrap();
        assert_eq!(preview[0].status, Status::Eligible);
        assert_eq!(preview[1].status, Status::Kept);
        assert!(reviews.get(items[0].id.clone()).await.unwrap().is_open());
        let result = read(true).await.unwrap();
        assert_eq!(result[0].status, Status::Removed);
        assert_eq!(result[1].status, Status::Kept);
        // A retry can recover the owner's durable receipt after a lost reply.
        assert_eq!(read(true).await.unwrap(), result);
        let unreadable = ReviewStore::unavailable("fixture");
        let retry = older::on_host(
            &collaboration,
            &registry,
            &unreadable,
            OnHost {
                confirm: true,
                ..request
            },
        )
        .await
        .unwrap();
        assert!(retry
            .iter()
            .all(|receipt| receipt.status == Status::Unconfirmed));
        let recorded = reviews.get(items[0].id.clone()).await.unwrap();
        assert!(recorded.work_close.is_none());
        let disposition = recorded.disposition.unwrap();
        assert_eq!(disposition.kind, DispositionKind::Withdrawn);
        assert_eq!(
            disposition.note.as_deref(),
            Some("Marked reviewed in Older.")
        );
        assert!(reviews.get(items[1].id.clone()).await.unwrap().is_open());
    }

    fn page(open_only: bool, limit: usize, offset: usize) -> ReviewQuery {
        ReviewQuery {
            open_only,
            oldest_first: false,
            limit,
            offset,
        }
    }

    fn event_count(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM review_events", [], |r| r.get(0))
            .unwrap()
    }

    fn user() -> ReviewActor {
        ReviewActor {
            kind: ActorKind::User,
            label: None,
        }
    }

    #[tokio::test]
    async fn a_decided_review_is_recorded_once_with_both_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let store = ReviewStore::open(&path).unwrap();
        let mut mine = claim(session("s1"), Some("home:abc"));
        mine.requested_by = user();
        let item = store
            .record(mine.clone(), DispositionKind::Accepted, None)
            .await
            .unwrap();
        assert_eq!(
            item.disposition.as_ref().unwrap().kind,
            DispositionKind::Accepted
        );
        assert!(!item.is_open());
        assert_eq!(event_count(&path), 2, "requested and accepted");
        // A retry (the reply was lost) returns the same item, logs nothing.
        let again = store
            .record(mine.clone(), DispositionKind::Accepted, None)
            .await
            .unwrap();
        assert_eq!(again.id, item.id);
        assert_eq!(event_count(&path), 2);
        // A different decision conflicts; another target under the key
        // conflicts; no key is refused.
        assert!(matches!(
            store
                .record(mine.clone(), DispositionKind::Withdrawn, None)
                .await,
            Err(ReviewError::Conflict(_))
        ));
        let mut elsewhere = mine.clone();
        elsewhere.target = session("s2");
        assert!(matches!(
            store
                .record(elsewhere, DispositionKind::Accepted, None)
                .await,
            Err(ReviewError::Conflict(_))
        ));
        let mut keyless = mine.clone();
        keyless.idempotency_key = None;
        assert!(matches!(
            store.record(keyless, DispositionKind::Accepted, None).await,
            Err(ReviewError::Invalid(_))
        ));
        // An open claim under the key is decided, not duplicated.
        let open = store
            .create(claim(session("s3"), Some("k3")))
            .await
            .unwrap();
        let mut decide = claim(session("s3"), Some("k3"));
        decide.requested_by = user();
        let decided = store
            .record(
                decide,
                DispositionKind::Returned,
                Some("tests missing".into()),
            )
            .await
            .unwrap();
        assert_eq!(decided.id, open.id);
        assert_eq!(decided.disposition.unwrap().kind, DispositionKind::Returned);
        assert_eq!(store.summary().await.unwrap().open, 0);
    }

    #[tokio::test]
    async fn for_work_selects_every_alias_of_one_work_only() {
        let store = ReviewStore::in_memory();
        let work = |workspace: &str, name: &str, alias: Option<&str>| ReviewTarget::Work {
            workspace: workspace.into(),
            work: name.into(),
            alias: alias.map(Into::into),
            pipeline_generation: None,
        };
        for target in [
            work("web", "ENG-1", Some("impl")),
            work("web", "ENG-1", None),
            work("web", "ENG-10", Some("impl")),
            work("web", "ENG-1\",\"x", Some("impl")),
            work("api", "ENG-1", Some("impl")),
            session("s"),
        ] {
            store.create(claim(target, None)).await.unwrap();
        }
        let page = store
            .for_work("web".into(), "ENG-1".into(), 10, false)
            .await
            .unwrap();
        assert_eq!(page.items.len(), 2, "{:?}", page.items);
        assert!(!page.has_more);
        let all = page.items;
        let newest = store
            .for_work("web".into(), "ENG-1".into(), 1, true)
            .await
            .unwrap();
        assert!(newest.has_more);
        assert_eq!(newest.items, all[1..], "the newest one, not the oldest");
    }

    #[tokio::test]
    async fn retry_with_same_key_returns_the_original_item() {
        let store = ReviewStore::in_memory();
        let first = store.create(claim(session("s1"), Some("k"))).await.unwrap();
        let retry = store.create(claim(session("s1"), Some("k"))).await.unwrap();
        assert_eq!(first, retry);
        assert_eq!(store.summary().await.unwrap().open, 1);
    }

    #[tokio::test]
    async fn same_key_for_another_target_conflicts() {
        let store = ReviewStore::in_memory();
        store.create(claim(session("s1"), Some("k"))).await.unwrap();
        let err = store
            .create(claim(session("s2"), Some("k")))
            .await
            .unwrap_err();
        assert!(matches!(err, ReviewError::Conflict(_)), "{err}");
    }

    #[tokio::test]
    async fn new_claim_after_acceptance_opens_the_next_generation() {
        let store = ReviewStore::in_memory();
        let first = store.create(claim(session("s1"), None)).await.unwrap();
        assert_eq!(first.generation, 1);
        store
            .dispose(first.id.clone(), DispositionKind::Accepted, user(), None)
            .await
            .unwrap();
        // The accepted item stays accepted; a new claim is a new item.
        let second = store.create(claim(session("s1"), None)).await.unwrap();
        assert_eq!(second.generation, 2);
        assert_ne!(second.id, first.id);
        let first = store.get(first.id).await.unwrap();
        assert_eq!(
            first.disposition.map(|d| d.kind),
            Some(DispositionKind::Accepted)
        );
        let summary = store.summary().await.unwrap();
        assert_eq!(summary.open, 1);
        assert_eq!(summary.oldest_requested_at, Some(second.requested_at));
    }

    #[tokio::test]
    async fn generations_are_per_target() {
        let store = ReviewStore::in_memory();
        store.create(claim(session("s1"), None)).await.unwrap();
        let other = store.create(claim(session("s2"), None)).await.unwrap();
        assert_eq!(other.generation, 1);
    }

    #[tokio::test]
    async fn repeated_disposition_is_idempotent_and_a_different_one_conflicts() {
        let store = ReviewStore::in_memory();
        let item = store.create(claim(session("s1"), None)).await.unwrap();
        let returned = store
            .dispose(
                item.id.clone(),
                DispositionKind::Returned,
                user(),
                Some("tests missing".into()),
            )
            .await
            .unwrap();
        let again = store
            .dispose(item.id.clone(), DispositionKind::Returned, user(), None)
            .await
            .unwrap();
        assert_eq!(returned, again);
        let err = store
            .dispose(item.id, DispositionKind::Accepted, user(), None)
            .await
            .unwrap_err();
        assert!(matches!(err, ReviewError::Conflict(_)), "{err}");
    }

    #[tokio::test]
    async fn clients_cannot_declare_policy_actors() {
        let store = ReviewStore::in_memory();
        let mut new = claim(session("s1"), None);
        new.requested_by.kind = ActorKind::Policy;
        assert!(matches!(
            store.create(new).await.unwrap_err(),
            ReviewError::Invalid(_)
        ));
    }

    #[tokio::test]
    async fn blank_and_oversized_fields_are_rejected() {
        let store = ReviewStore::in_memory();
        let mut new = claim(session("s1"), None);
        new.summary = "  ".into();
        assert!(store.create(new).await.is_err());
        let mut new = claim(session("s1"), None);
        new.summary = "x".repeat(MAX_SUMMARY_BYTES + 1);
        assert!(store.create(new).await.is_err());
        assert!(store.create(claim(session(""), None)).await.is_err());
    }

    #[tokio::test]
    async fn items_survive_reopen_and_list_filters_disposed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tend").join("reviews.sqlite3");
        let (open_id, done_id) = {
            let store = ReviewStore::open(&path).unwrap();
            let open = store.create(claim(session("s1"), None)).await.unwrap();
            let done = store.create(claim(session("s2"), None)).await.unwrap();
            store
                .dispose(done.id.clone(), DispositionKind::Withdrawn, user(), None)
                .await
                .unwrap();
            (open.id, done.id)
        };
        let store = ReviewStore::open(&path).unwrap();
        let open: Vec<_> = store
            .list(page(true, 10, 0))
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(open, vec![open_id.clone()]);
        let all = store.list(page(false, 10, 0)).await.unwrap().items;
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|i| i.id == done_id && !i.is_open()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn unavailable_store_refuses_without_panicking() {
        let store = ReviewStore::unavailable("disk full");
        assert!(matches!(
            store.summary().await.unwrap_err(),
            ReviewError::Unavailable(_)
        ));
        assert!(store.create(claim(session("s1"), None)).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_failure_leaves_no_partial_item() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let store = ReviewStore::open(&path).unwrap();
        store.create(claim(session("s1"), None)).await.unwrap();
        // A trigger that aborts the event insert makes the second write fail
        // after the item row was written inside the same transaction.
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER fail_events BEFORE INSERT ON review_events
                     BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(store.create(claim(session("s2"), None)).await.is_err());
        assert_eq!(store.summary().await.unwrap().open, 1);
    }

    #[test]
    fn newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        {
            let c = Connection::open(&path).unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        assert!(ReviewStore::open(&path).is_err());
    }

    #[test]
    fn a_newer_schema_committed_while_opening_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        drop(ReviewStore::open(&path).unwrap());
        let newer = Connection::open(&path).unwrap();
        newer.execute_batch("BEGIN IMMEDIATE").unwrap();
        newer
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        let opener = {
            let path = path.clone();
            std::thread::spawn(move || ReviewStore::open(&path).map(|_| ()))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        newer.execute_batch("COMMIT").unwrap();
        assert!(opener.join().unwrap().is_err());
        let version: i64 = newer
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION + 1);
    }

    #[tokio::test]
    async fn control_characters_are_refused_and_prose_keeps_newlines() {
        let store = ReviewStore::in_memory();
        let nul = ReviewTarget::Work {
            workspace: "a\0b".into(),
            work: "c".into(),
            alias: None,
            pipeline_generation: None,
        };
        assert!(matches!(
            store.create(claim(nul, None)).await.unwrap_err(),
            ReviewError::Invalid(_)
        ));
        let mut escape = claim(session("s1"), None);
        escape.summary = "ok\u{1b}[2Jgone".into();
        assert!(store.create(escape).await.is_err());
        let mut label = claim(session("s1"), None);
        label.requested_by.label = Some("a\nb".into());
        assert!(store.create(label).await.is_err());
        let mut prose = claim(session("s1"), None);
        prose.summary = "line one\n\tline two".into();
        assert!(store.create(prose).await.is_ok());
        let item = store.create(claim(session("s2"), None)).await.unwrap();
        assert!(store
            .dispose(
                item.id,
                DispositionKind::Returned,
                user(),
                Some("\u{7}".into())
            )
            .await
            .is_err());
    }

    #[test]
    fn target_keys_cannot_collide_across_components() {
        let a = ReviewTarget::Work {
            workspace: "a".into(),
            work: "b/c".into(),
            alias: None,
            pipeline_generation: None,
        };
        let b = ReviewTarget::Work {
            workspace: "a/b".into(),
            work: "c".into(),
            alias: None,
            pipeline_generation: None,
        };
        assert_ne!(a.key(), b.key());
        let session = ReviewTarget::Session {
            provider: None,
            session_id: "x".into(),
        };
        let request = ReviewTarget::Request {
            request_id: "x".into(),
            attempt_id: None,
        };
        assert_ne!(session.key(), request.key());
    }

    #[tokio::test]
    async fn the_oldest_item_stays_reachable_past_one_page() {
        let store = ReviewStore::in_memory();
        let first = store.create(claim(session("s0"), None)).await.unwrap();
        for i in 1..=MAX_LIST_LIMIT {
            store
                .create(claim(session(&format!("s{i}")), None))
                .await
                .unwrap();
        }
        let newest = store.list(page(true, usize::MAX, 0)).await.unwrap();
        assert_eq!(newest.items.len(), MAX_LIST_LIMIT);
        assert!(newest.has_more);
        assert!(newest.items.iter().all(|i| i.id != first.id));
        let rest = store
            .list(page(true, MAX_LIST_LIMIT, MAX_LIST_LIMIT))
            .await
            .unwrap();
        assert_eq!(
            rest.items.iter().map(|i| &i.id).collect::<Vec<_>>(),
            [&first.id]
        );
        assert!(!rest.has_more);
        let mut oldest = page(true, 1, 0);
        oldest.oldest_first = true;
        let oldest = store.list(oldest).await.unwrap();
        assert_eq!(oldest.items[0].id, first.id);
        assert!(oldest.has_more);
    }

    #[tokio::test]
    async fn retries_write_no_extra_events_and_never_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let store = ReviewStore::open(&path).unwrap();
        let item = store.create(claim(session("s1"), Some("k"))).await.unwrap();
        store.create(claim(session("s1"), Some("k"))).await.unwrap();
        assert_eq!(event_count(&path), 1);
        store
            .dispose(item.id.clone(), DispositionKind::Accepted, user(), None)
            .await
            .unwrap();
        store
            .dispose(item.id.clone(), DispositionKind::Accepted, user(), None)
            .await
            .unwrap();
        assert_eq!(event_count(&path), 2);
        // A keyed retry after disposal returns the disposed item; it does
        // not reopen it or open another generation.
        let retry = store.create(claim(session("s1"), Some("k"))).await.unwrap();
        assert_eq!(retry.id, item.id);
        assert!(!retry.is_open());
        assert_eq!(store.summary().await.unwrap().open, 0);
        assert_eq!(event_count(&path), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn disposition_write_failure_leaves_the_item_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let store = ReviewStore::open(&path).unwrap();
        let item = store.create(claim(session("s1"), None)).await.unwrap();
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER fail_dispositions BEFORE INSERT ON review_events
                     WHEN NEW.event <> 'requested'
                     BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(store
            .dispose(item.id.clone(), DispositionKind::Accepted, user(), None)
            .await
            .is_err());
        assert!(store.get(item.id).await.unwrap().is_open());
        assert_eq!(store.summary().await.unwrap().open, 1);
        assert_eq!(event_count(&path), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_creates_from_separate_connections_stay_consistent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let stores: Vec<_> = (0..4).map(|_| ReviewStore::open(&path).unwrap()).collect();
        let keyed = futures_join(stores.iter().map(|store| {
            let store = store.clone();
            async move { store.create(claim(session("s1"), Some("k"))).await }
        }))
        .await;
        let ids: std::collections::HashSet<_> = keyed.into_iter().map(|r| r.unwrap().id).collect();
        assert_eq!(ids.len(), 1);
        let unkeyed = futures_join(stores.iter().map(|store| {
            let store = store.clone();
            async move { store.create(claim(session("s2"), None)).await }
        }))
        .await;
        let mut generations: Vec<_> = unkeyed.into_iter().map(|r| r.unwrap().generation).collect();
        generations.sort_unstable();
        assert_eq!(generations, [1, 2, 3, 4]);
        assert_eq!(event_count(&path), 5);
    }

    async fn futures_join<F: std::future::Future + Send + 'static>(
        futures: impl Iterator<Item = F>,
    ) -> Vec<F::Output>
    where
        F::Output: Send + 'static,
    {
        let handles: Vec<_> = futures.map(tokio::spawn).collect();
        let mut out = Vec::new();
        for handle in handles {
            out.push(handle.await.unwrap());
        }
        out
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn existing_permissive_files_are_tightened_and_symlinks_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        drop(ReviewStore::open(&path).unwrap());
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            if file.exists() {
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        let store = ReviewStore::open(&path).unwrap();
        store.create(claim(session("s1"), None)).await.unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            if file.exists() {
                let mode = std::fs::metadata(&file).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{}", file.display());
            }
        }
        let link = dir.path().join("link.sqlite3");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(ReviewStore::open(&link).is_err());
    }

    #[tokio::test]
    async fn unavailable_store_refuses_every_operation() {
        let store = ReviewStore::unavailable("disk full");
        let unavailable = |e: ReviewError| matches!(e, ReviewError::Unavailable(_));
        assert!(unavailable(
            store.create(claim(session("s1"), None)).await.unwrap_err()
        ));
        assert!(unavailable(store.get("rv_x".into()).await.unwrap_err()));
        assert!(unavailable(
            store.list(page(true, 10, 0)).await.unwrap_err()
        ));
        assert!(unavailable(store.summary().await.unwrap_err()));
        assert!(unavailable(
            store
                .dispose("rv_x".into(), DispositionKind::Accepted, user(), None)
                .await
                .unwrap_err()
        ));
    }
}
