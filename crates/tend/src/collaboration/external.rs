//! The external participant's event feed.
//!
//! An external endpoint is not a pane, so it is never woken. Everything it
//! needs to learn — a subtask it was dispatched, an update or answer on an
//! open request, a cancellation, a terminal reply — is written to a
//! per-endpoint, monotonically sequenced feed instead, which the endpoint
//! polls through `external_events`.
//!
//! Each event is written in the *same database transaction* as the mailbox
//! mutation that produced it: [`super::CollaborationStore::commit_request_rows`]
//! diffs every changed row against its prior in-memory state (held under the
//! write lock) and, for an external request that actually changed, appends the
//! derived event inside the one transaction that writes the row. The feed and
//! the request rows therefore never disagree — a reader that sees event seq N
//! can read every request mutation up to N, and a crash between the row write
//! and the event write is impossible because there is a single commit. A row
//! that did not change (an idempotent re-create or re-reply returning the
//! stored row unchanged) produces no event.
//!
//! ## Cursor retention
//!
//! The feed is a **bounded per-endpoint ring**, trimmed independently of
//! request history. Each endpoint keeps at most `cap` events; once it has more,
//! the oldest are deleted from the front (a contiguous prefix) and a durable
//! per-endpoint **floor** (`floor_seq`, the highest sequence that has been
//! trimmed) advances past them. Because only a prefix is ever removed — never an
//! interior request's events — the retained range `(floor_seq, high_water)` has
//! no gaps: a reader whose cursor is at or below `floor_seq` is reliably told to
//! re-snapshot (`snapshot_needed`), and a reader above it has seen every
//! intervening event. This bound is independent of `retention_days`, so an open
//! assignment, or one carrying a `dispatch_id` (whose request row is never
//! pruned), still cannot retain its feed without limit.
//!
//! Pruning a request's history does *not* delete that request's feed events:
//! doing so would punch an interior hole the floor could not describe. The feed
//! ages out on its own ring bound instead. A reader whose cursor predates the
//! floor re-reads from `after = 0` and reconciles against the surviving
//! assignment rows.
//!
//! ## Trust model
//!
//! Every external op is an operator-console-level IPC call. `origin.console` is
//! a value the local client declares; the owner-only unix socket is
//! shell-equivalent, so a process already inside the owner's session can assert
//! it. This matches operator retirement and is deliberate for P1; stream C must
//! decide whether to strengthen this boundary before exposing `/mcp`.
use super::{CollaborationRequest, ExternalEndpoint, RequestStatus};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Longest accepted participant/engagement id. Bounds the feed key.
pub const MAX_ID_LEN: usize = 128;

/// What happened to an external endpoint's request. The body itself is read
/// with the mailbox projection; the event carries only metadata so the feed
/// stays a cursor, never a second copy of content.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalEventKind {
    /// A new subtask was dispatched to this endpoint.
    Dispatched,
    /// The endpoint's claim of the dispatched attempt was accepted.
    Claimed,
    /// A progress update or question was appended (either direction).
    Updated,
    /// The endpoint submitted a report recorded as history (after cancel).
    Submitted,
    /// The request was cancelled by its local sender.
    Cancelled,
    /// A terminal reply reached the request (a promoted submission, or a
    /// local answer that closed it).
    Replied,
}

impl ExternalEventKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dispatched => "dispatched",
            Self::Claimed => "claimed",
            Self::Updated => "updated",
            Self::Submitted => "submitted",
            Self::Cancelled => "cancelled",
            Self::Replied => "replied",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "dispatched" => Self::Dispatched,
            "claimed" => Self::Claimed,
            "updated" => Self::Updated,
            "submitted" => Self::Submitted,
            "cancelled" => Self::Cancelled,
            "replied" => Self::Replied,
            _ => return None,
        })
    }
}

/// One entry in an endpoint's feed. `seq` is dense and strictly increasing per
/// endpoint; a reader passes the highest `seq` it has seen as the `after`
/// cursor and receives everything newer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalEvent {
    pub seq: u64,
    pub kind: ExternalEventKind,
    pub request_id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// Validate an external participant/engagement id: non-empty, bounded, and
/// free of the `:` and whitespace that would make a composite key ambiguous.
pub fn validate_id(value: &str, name: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{name} must not be empty"));
    }
    if value.len() > MAX_ID_LEN {
        return Err(format!("{name} must be at most {MAX_ID_LEN} bytes"));
    }
    if value.contains(':') || value.chars().any(char::is_whitespace) {
        return Err(format!("{name} must not contain ':' or whitespace"));
    }
    Ok(())
}

impl ExternalEndpoint {
    /// Validate both ids so the composite feed key is unambiguous.
    pub fn validate(&self) -> Result<(), String> {
        validate_id(&self.participant_id, "participant_id")?;
        validate_id(&self.engagement_id, "engagement_id")?;
        Ok(())
    }
}

/// The stable key of an endpoint's feed. Both ids are validated to contain no
/// `:` (see [`validate_id`]), so `participant:engagement` is unambiguous: no
/// two distinct endpoints can produce the same key.
pub(super) fn endpoint_key(endpoint: &ExternalEndpoint) -> String {
    format!("{}:{}", endpoint.participant_id, endpoint.engagement_id)
}

/// The event an external request's change implies, by diffing the row being
/// written (`next`) against its prior persisted state (`prev`). `None` means
/// nothing feed-worthy changed (e.g. an idempotent re-write, or a field the
/// feed does not track). The first write of a request (`prev` is `None`) is a
/// dispatch.
pub(super) fn event_for_change(
    prev: Option<&CollaborationRequest>,
    next: &CollaborationRequest,
) -> Option<ExternalEventKind> {
    let Some(prev) = prev else {
        // The request did not exist before this transaction: it was dispatched.
        return Some(ExternalEventKind::Dispatched);
    };
    // A terminal reply that was just promoted.
    if next.reply.is_some() && prev.reply.is_none() {
        return Some(ExternalEventKind::Replied);
    }
    // A late submission recorded as history (after cancel/supersede/retire).
    if next.late_replies.len() > prev.late_replies.len() {
        return Some(ExternalEventKind::Submitted);
    }
    // A status transition the feed names.
    if next.status != prev.status {
        return match next.status {
            RequestStatus::Claimed => Some(ExternalEventKind::Claimed),
            RequestStatus::Cancelled => Some(ExternalEventKind::Cancelled),
            // Any other terminal status reached with a reply is a Replied
            // (handled above); without one it is still a close the endpoint
            // must learn, reported as Cancelled-equivalent closure.
            s if s.is_terminal() => Some(if next.reply.is_some() {
                ExternalEventKind::Replied
            } else {
                ExternalEventKind::Cancelled
            }),
            _ => None,
        };
    }
    // A new conversation update (either direction). `generation()` is the last
    // update's monotonic sequence, which keeps climbing as `append_update`
    // trims the bounded history — so this fires on the 33rd update too, where a
    // length comparison would miss it (the vec is capped at 32).
    if next.generation() > prev.generation() {
        return Some(ExternalEventKind::Updated);
    }
    None
}

/// The table backing every endpoint feed. The composite primary key makes
/// `(endpoint, seq)` unique, so two events can never share a sequence number.
///
/// The `_cursors` table holds a per-endpoint **high-water mark** (`next_seq`,
/// the next sequence to hand out) that survives trimming, so a sequence number
/// is never reused even after an endpoint's whole feed is trimmed — a reader
/// holding cursor `N` can never be shown a *different* event re-numbered `N`.
/// It also records `floor_seq`, the highest sequence that has been trimmed away
/// (0 when nothing has). The retained range is exactly `(floor_seq, next_seq)`,
/// contiguous because trimming only ever removes a prefix; a reader whose cursor
/// is at or below `floor_seq` is told to re-snapshot instead of silently missing
/// the gap.
pub(super) const CREATE_TABLE_SQL: &str =
    "CREATE TABLE IF NOT EXISTS collaboration_external_events (
    endpoint_key TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    request_id TEXT NOT NULL,
    at_ns INTEGER NOT NULL,
    PRIMARY KEY (endpoint_key, seq)
);
CREATE INDEX IF NOT EXISTS collab_external_events_request_idx
    ON collaboration_external_events(request_id);
CREATE TABLE IF NOT EXISTS collaboration_external_cursors (
    endpoint_key TEXT PRIMARY KEY,
    next_seq INTEGER NOT NULL,
    floor_seq INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS collaboration_external_update_keys (
    endpoint_key TEXT NOT NULL,
    request_id TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'update',
    update_key TEXT NOT NULL,
    body_hash TEXT NOT NULL,
    at_ns INTEGER NOT NULL,
    PRIMARY KEY (endpoint_key, request_id, kind, update_key)
);
CREATE TABLE IF NOT EXISTS collaboration_external_closed_endpoints (
    endpoint_key TEXT PRIMARY KEY,
    reason TEXT NOT NULL,
    at_ns INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS collaboration_external_tombstones (
    id TEXT PRIMARY KEY
);";

/// What a feed read returns: the events after the cursor, plus whether the
/// cursor fell behind retention so the reader must re-snapshot.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalFeed {
    pub events: Vec<ExternalEvent>,
    /// The reader's cursor is at or below the feed floor: events between the
    /// cursor and `floor_seq` were trimmed. The reader should reconcile against
    /// the surviving assignment rows (a snapshot) rather than assume it saw
    /// everything.
    pub snapshot_needed: bool,
    /// The lowest sequence still retained for this endpoint (`floor_seq + 1`
    /// when anything was ever trimmed; the lowest live seq otherwise; 0 when
    /// empty). The retained range is contiguous up from here.
    pub oldest_retained: u64,
    /// The highest sequence ever assigned to this endpoint (its high-water
    /// mark minus one; 0 when none assigned). A reader can poll from here.
    pub latest_seq: u64,
}

/// A no-database endpoint feed held in memory (tests). Tracks its own
/// high-water mark so a sequence is never reused across trimming, and a
/// contiguous `floor_seq` low-water mark so a stale cursor is detected,
/// mirroring the durable `_cursors` row.
#[derive(Debug, Clone, Default)]
pub(super) struct MirrorFeed {
    /// Next sequence to hand out (monotonic; survives trimming).
    pub(super) high_water: u64,
    /// Highest sequence trimmed away (0 when nothing has). Everything retained
    /// has `seq > floor_seq`, contiguously.
    pub(super) floor_seq: u64,
    pub(super) events: Vec<ExternalEvent>,
}

impl MirrorFeed {
    /// Append an event with the next monotonic sequence, trimming the retained
    /// window to `cap` from the front and advancing `floor_seq` past anything
    /// dropped. Returns the event written.
    pub(super) fn push(
        &mut self,
        kind: ExternalEventKind,
        request_id: &str,
        at: OffsetDateTime,
        cap: usize,
    ) -> ExternalEvent {
        let seq = self.high_water.max(1);
        self.high_water = seq + 1;
        let event = ExternalEvent {
            seq,
            kind,
            request_id: request_id.to_string(),
            at,
        };
        self.events.push(event.clone());
        self.trim(cap);
        event
    }

    /// Record a database-assigned event (its `seq` already allocated by
    /// [`append`]) into the mirror, advancing the high-water mark past it and
    /// trimming the retained window. Idempotent: an event whose seq the mirror
    /// has already recorded, or one at or below the floor, is ignored.
    pub(super) fn record(&mut self, event: ExternalEvent, cap: usize) {
        if event.seq <= self.floor_seq || self.events.iter().any(|e| e.seq == event.seq) {
            return;
        }
        self.high_water = self.high_water.max(event.seq + 1);
        self.events.push(event);
        self.events.sort_by_key(|e| e.seq);
        self.trim(cap);
    }

    /// Trim the retained window to `cap` events from the front, advancing the
    /// floor past every dropped (contiguous, oldest) sequence.
    fn trim(&mut self, cap: usize) {
        if self.events.len() > cap {
            let overflow = self.events.len() - cap;
            if let Some(last_dropped) = self.events.get(overflow - 1) {
                self.floor_seq = self.floor_seq.max(last_dropped.seq);
            }
            self.events.drain(0..overflow);
        }
    }

    /// Age out events older than `cutoff`, dropping the contiguous old prefix
    /// and advancing `floor_seq` past it, mirroring [`expire_feed_before`]. Then
    /// re-apply the count cap. Only a prefix is removed, so the retained range
    /// stays gap-free.
    pub(super) fn expire_before(&mut self, cutoff: OffsetDateTime, cap: usize) {
        // The first still-fresh event: everything before it is the old prefix.
        let first_fresh = self.events.iter().position(|e| e.at >= cutoff);
        let drop_upto = match first_fresh {
            Some(0) => 0,
            Some(idx) => idx,
            None => self.events.len(),
        };
        if drop_upto > 0 {
            if let Some(last_dropped) = self.events.get(drop_upto - 1) {
                self.floor_seq = self.floor_seq.max(last_dropped.seq);
            }
            self.events.drain(0..drop_upto);
        }
        self.trim(cap);
    }

    /// Read events after `after`, with the staleness signal, mirroring
    /// [`read_after`].
    pub(super) fn feed_after(&self, after: u64, limit: usize) -> ExternalFeed {
        let latest_seq = self.high_water.saturating_sub(1);
        // A cursor below the trimmed floor missed events — including a cursor of
        // 0 once anything has been trimmed (`floor_seq > 0`). Mirrors
        // [`read_after`].
        let snapshot_needed = after < self.floor_seq;
        let oldest_retained = self
            .events
            .first()
            .map_or(0, |e| e.seq)
            .max(if self.floor_seq > 0 {
                self.floor_seq + 1
            } else {
                0
            });
        let events = self
            .events
            .iter()
            .filter(|e| e.seq > after)
            .take(limit)
            .cloned()
            .collect();
        ExternalFeed {
            events,
            snapshot_needed,
            oldest_retained,
            latest_seq,
        }
    }
}

/// Append one event to `endpoint`'s feed inside the open `transaction`,
/// returning the row written. The sequence is the endpoint's monotonic
/// high-water mark, bumped and persisted in the `_cursors` table so a sequence
/// is never reused even across trimming. After the insert the feed is trimmed to
/// `cap` events from the front and `floor_seq` advanced past anything dropped, so
/// the retained range stays bounded and contiguous. Read + bump + insert + trim
/// all run inside the caller's transaction, which serializes allocation.
pub(super) fn append(
    transaction: &Connection,
    endpoint: &ExternalEndpoint,
    kind: ExternalEventKind,
    request_id: &str,
    at: OffsetDateTime,
    cap: usize,
) -> rusqlite::Result<ExternalEvent> {
    let key = endpoint_key(endpoint);
    // The next sequence is the persisted high-water mark, never derived from
    // MAX(seq) over the (trimmed) events table.
    let next: i64 = transaction
        .query_row(
            "SELECT next_seq FROM collaboration_external_cursors WHERE endpoint_key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(1);
    let at_ns = i64::try_from(at.unix_timestamp_nanos()).unwrap_or(i64::MAX);
    transaction.execute(
        "INSERT INTO collaboration_external_events (endpoint_key, seq, kind, request_id, at_ns)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![key, next, kind.as_str(), request_id, at_ns],
    )?;
    // Persist the bumped high-water mark. `next_seq` always lands at `next + 1`,
    // whether the row is new or updated, so the next event never reuses this
    // sequence. `floor_seq` is left as-is here; the trim below advances it.
    transaction.execute(
        "INSERT INTO collaboration_external_cursors (endpoint_key, next_seq, floor_seq)
         VALUES (?1, ?2, 0)
         ON CONFLICT(endpoint_key) DO UPDATE SET next_seq = ?2",
        params![key, next + 1],
    )?;
    trim_feed(transaction, &key, cap)?;
    Ok(ExternalEvent {
        seq: u64::try_from(next).unwrap_or(0),
        kind,
        request_id: request_id.to_string(),
        at,
    })
}

/// Trim `endpoint`'s feed to at most `cap` events by deleting the oldest
/// (a contiguous prefix) and advancing the durable `floor_seq` past the highest
/// deleted sequence. Only ever removes a prefix, so the retained range stays
/// gap-free and a cursor at or below `floor_seq` reliably re-snapshots.
fn trim_feed(transaction: &Connection, key: &str, cap: usize) -> rusqlite::Result<()> {
    let count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM collaboration_external_events WHERE endpoint_key = ?1",
        params![key],
        |row| row.get(0),
    )?;
    let cap_i = i64::try_from(cap).unwrap_or(i64::MAX).max(1);
    if count <= cap_i {
        return Ok(());
    }
    let overflow = count - cap_i;
    // The highest seq among the `overflow` oldest events: the new floor.
    let new_floor: Option<i64> = transaction
        .query_row(
            "SELECT MAX(seq) FROM (
                 SELECT seq FROM collaboration_external_events
                 WHERE endpoint_key = ?1 ORDER BY seq ASC LIMIT ?2
             )",
            params![key, overflow],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(new_floor) = new_floor else {
        return Ok(());
    };
    transaction.execute(
        "DELETE FROM collaboration_external_events WHERE endpoint_key = ?1 AND seq <= ?2",
        params![key, new_floor],
    )?;
    transaction.execute(
        "UPDATE collaboration_external_cursors
         SET floor_seq = MAX(floor_seq, ?2) WHERE endpoint_key = ?1",
        params![key, new_floor],
    )?;
    Ok(())
}

/// Age out every endpoint feed, deleting events older than `cutoff` and
/// advancing each endpoint's durable `floor_seq` past them so a reader whose
/// cursor fell behind is told to re-snapshot (`snapshot_needed`). Runs inside
/// the caller's `transaction`, in the periodic prune, so a quiet feed below the
/// count cap still does not retain events indefinitely when `retention_days` is
/// enabled.
///
/// Only a contiguous **prefix** is ever removed, exactly like [`trim_feed`]:
/// events are appended in sequence order with monotonically non-decreasing
/// timestamps, so the aged-out events are the lowest sequences. The deletion
/// boundary is the highest sequence below the first event at or after `cutoff`
/// (or every event, if all are older), which guarantees no interior hole the
/// floor could not describe. Returns the number of events deleted.
pub(super) fn expire_feed_before(
    transaction: &Connection,
    cutoff: OffsetDateTime,
) -> rusqlite::Result<usize> {
    let cutoff_ns = i64::try_from(cutoff.unix_timestamp_nanos()).unwrap_or(i64::MAX);
    // Each endpoint with at least one event older than the cutoff.
    let keys: Vec<String> = {
        let mut statement = transaction.prepare(
            "SELECT DISTINCT endpoint_key FROM collaboration_external_events WHERE at_ns < ?1",
        )?;
        let rows = statement.query_map(params![cutoff_ns], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut deleted = 0usize;
    for key in keys {
        // First sequence at or after the cutoff: everything strictly below it is
        // the old prefix. If there is none, every event is old.
        let first_fresh: Option<i64> = transaction
            .query_row(
                "SELECT MIN(seq) FROM collaboration_external_events
                 WHERE endpoint_key = ?1 AND at_ns >= ?2",
                params![key, cutoff_ns],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        // The new floor: the highest old sequence being removed.
        let new_floor: Option<i64> = match first_fresh {
            Some(first_fresh) => transaction
                .query_row(
                    "SELECT MAX(seq) FROM collaboration_external_events
                     WHERE endpoint_key = ?1 AND seq < ?2",
                    params![key, first_fresh],
                    |row| row.get(0),
                )
                .optional()?
                .flatten(),
            None => transaction
                .query_row(
                    "SELECT MAX(seq) FROM collaboration_external_events WHERE endpoint_key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?
                .flatten(),
        };
        let Some(new_floor) = new_floor else {
            continue;
        };
        let removed = transaction.execute(
            "DELETE FROM collaboration_external_events WHERE endpoint_key = ?1 AND seq <= ?2",
            params![key, new_floor],
        )?;
        transaction.execute(
            "UPDATE collaboration_external_cursors
             SET floor_seq = MAX(floor_seq, ?2) WHERE endpoint_key = ?1",
            params![key, new_floor],
        )?;
        deleted += removed;
    }
    Ok(deleted)
}

/// Which operation a durable idempotency-key row belongs to. Stored in the
/// `kind` column so external updates and owner answers occupy **disjoint** key
/// spaces in the one table — a caller-supplied external-update key string can
/// never collide with an owner-answer row, because the kind (not a forgeable
/// string prefix) separates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyKind {
    /// A caller-supplied external-update idempotency key.
    Update,
    /// An owner answer, keyed by the question sequence it answers (never a
    /// caller-supplied string).
    OwnerAnswer,
}

impl KeyKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::OwnerAnswer => "owner-answer",
        }
    }
}

/// The stable string a [`KeyKind`] stores in the durable `kind` column, for the
/// in-memory mirror's composite key to match the database.
pub(super) fn key_kind_str(kind: KeyKind) -> &'static str {
    kind.as_str()
}

/// A durable record of a prior external update's idempotency key and a
/// fingerprint of the *full payload* it carried (body, question flag, recipient,
/// attempt, generation), so a retry can be recognised across restart and across
/// the bounded in-memory update history — and a reused key carrying a *different*
/// payload is caught as a conflict rather than silently accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UpdateKeyCheck {
    /// No prior update under this key: a fresh update, safe to record.
    Fresh,
    /// A prior update under this key carried the same full payload: an
    /// idempotent retry.
    Duplicate,
    /// A prior update under this key carried a different payload: a conflict.
    Conflict,
}

/// The payload fields that make two external updates the *same* update for
/// idempotency: a retry must match all of them, or it is a conflict (a reused
/// key with changed content) rather than a replay. Borrowed so the caller does
/// not allocate just to fingerprint.
#[derive(Debug, Clone, Copy)]
pub(super) struct UpdatePayload<'a> {
    pub body: &'a str,
    pub is_question: bool,
    pub recipient_key: &'a str,
    pub attempt_id: &'a str,
    pub generation: u64,
}

/// Fingerprint the full update payload for durable idempotency comparison.
/// Stored, never the fields themselves (the body lives in the request's own
/// history). Any difference in body, question flag, recipient, attempt or
/// generation changes the fingerprint, so a reused key with a changed payload is
/// a [`UpdateKeyCheck::Conflict`], not a false replay.
pub(super) fn payload_fingerprint(payload: UpdatePayload<'_>) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    // Length-prefix each field so no concatenation can collide across fields.
    for field in [
        payload.recipient_key,
        payload.attempt_id,
        if payload.is_question { "q" } else { "u" },
        payload.body,
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.update(payload.generation.to_le_bytes());
    format!("{:x}", hasher.finalize())
}

/// Look up `key` of `kind` for `request_id` on `endpoint` in the durable key
/// table. A stored fingerprint that matches the current payload is a `Duplicate`
/// replay; a stored fingerprint that differs is a `Conflict` (the key was reused
/// for a different update). `kind` separates external-update keys from
/// owner-answer keys, so the two never collide.
pub(super) fn check_update_key(
    connection: &Connection,
    endpoint: &ExternalEndpoint,
    request_id: &str,
    kind: KeyKind,
    key: &str,
    payload: UpdatePayload<'_>,
) -> rusqlite::Result<UpdateKeyCheck> {
    let endpoint_key = endpoint_key(endpoint);
    let prior: Option<String> = connection
        .query_row(
            "SELECT body_hash FROM collaboration_external_update_keys
             WHERE endpoint_key = ?1 AND request_id = ?2 AND kind = ?3 AND update_key = ?4",
            params![endpoint_key, request_id, kind.as_str(), key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match prior {
        None => UpdateKeyCheck::Fresh,
        Some(hash) if hash == payload_fingerprint(payload) => UpdateKeyCheck::Duplicate,
        Some(_) => UpdateKeyCheck::Conflict,
    })
}

/// Record `key` of `kind` → payload fingerprint for `request_id` on `endpoint`
/// inside the open `transaction`, in the same commit as the update it fences.
/// `INSERT OR IGNORE` keeps the first write authoritative under a concurrent
/// retry.
pub(super) fn record_update_key(
    transaction: &Connection,
    endpoint: &ExternalEndpoint,
    request_id: &str,
    kind: KeyKind,
    key: &str,
    payload: UpdatePayload<'_>,
    at: OffsetDateTime,
) -> rusqlite::Result<()> {
    let endpoint_key = endpoint_key(endpoint);
    let at_ns = i64::try_from(at.unix_timestamp_nanos()).unwrap_or(i64::MAX);
    transaction.execute(
        "INSERT OR IGNORE INTO collaboration_external_update_keys
             (endpoint_key, request_id, kind, update_key, body_hash, at_ns)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            endpoint_key,
            request_id,
            kind.as_str(),
            key,
            payload_fingerprint(payload),
            at_ns
        ],
    )?;
    Ok(())
}

/// Delete the durable idempotency keys of the named requests when their rows are
/// pruned, so the key table does not outlive the history it fences. Feed events
/// are deliberately *not* deleted here (they age out on the ring bound); only the
/// key table, which is keyed by request, is cleaned up with the request.
pub(super) fn delete_keys_for_requests(
    transaction: &Connection,
    request_ids: &[String],
) -> rusqlite::Result<()> {
    for id in request_ids {
        transaction.execute(
            "DELETE FROM collaboration_external_update_keys WHERE request_id = ?1",
            params![id],
        )?;
    }
    Ok(())
}

/// Record that `endpoint` is closed, inside the open `transaction` (the same one
/// that terminally cancels its open rows). Idempotent: the first reason wins.
pub(super) fn record_closed_endpoint(
    transaction: &Connection,
    endpoint: &ExternalEndpoint,
    reason: &str,
    at: OffsetDateTime,
) -> rusqlite::Result<()> {
    let at_ns = i64::try_from(at.unix_timestamp_nanos()).unwrap_or(i64::MAX);
    transaction.execute(
        "INSERT OR IGNORE INTO collaboration_external_closed_endpoints
             (endpoint_key, reason, at_ns)
         VALUES (?1, ?2, ?3)",
        params![endpoint_key(endpoint), reason, at_ns],
    )?;
    Ok(())
}

/// Keep the ids of external rows being deleted, for good: readers other
/// than the operator keep not learning them from text stored elsewhere.
pub(super) fn record_tombstones(
    transaction: &rusqlite::Transaction<'_>,
    ids: &[String],
) -> rusqlite::Result<()> {
    let mut statement = transaction
        .prepare("INSERT OR IGNORE INTO collaboration_external_tombstones (id) VALUES (?1)")?;
    for id in ids {
        statement.execute([id])?;
    }
    Ok(())
}

/// The ids [`record_tombstones`] kept.
pub(super) fn load_tombstones(
    connection: &Connection,
) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut statement = connection.prepare("SELECT id FROM collaboration_external_tombstones")?;
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

/// Whether `endpoint` has a durable closed marker — a revoked/expired
/// engagement. Every write path checks this under the transaction lock and
/// refuses, so a write that races the close is refused once the close committed.
pub(super) fn endpoint_is_closed(
    connection: &Connection,
    endpoint: &ExternalEndpoint,
) -> rusqlite::Result<bool> {
    let found: Option<i64> = connection
        .query_row(
            "SELECT 1 FROM collaboration_external_closed_endpoints WHERE endpoint_key = ?1",
            params![endpoint_key(endpoint)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Read `endpoint`'s events after cursor `after`, oldest first, capped at
/// `limit`. A fresh reader passes `after = 0`. The result flags whether the
/// cursor fell at or below the trimmed floor.
pub(super) fn read_after(
    connection: &Connection,
    endpoint: &ExternalEndpoint,
    after: u64,
    limit: usize,
) -> rusqlite::Result<ExternalFeed> {
    let key = endpoint_key(endpoint);
    let after_i = i64::try_from(after).unwrap_or(i64::MAX);
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    // Cursor bookkeeping: high-water mark and trimmed floor.
    let (next_seq, floor_seq): (i64, i64) = connection
        .query_row(
            "SELECT next_seq, floor_seq FROM collaboration_external_cursors WHERE endpoint_key = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or((1, 0));
    let latest_seq = (next_seq - 1).max(0);
    // A cursor below the trimmed floor missed events: re-snapshot. This includes
    // a cursor of 0: once anything has been trimmed (`floor_seq > 0`) a reader at
    // 0 can no longer assume an empty return means "nothing happened" — an open
    // assignment's first event may have aged out. A feed that has never trimmed
    // has `floor_seq == 0`, so a genuinely fresh reader never re-snapshots.
    let snapshot_needed = after_i < floor_seq;
    let lowest_live: Option<i64> = connection
        .query_row(
            "SELECT MIN(seq) FROM collaboration_external_events WHERE endpoint_key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    // With every event aged out, the oldest one a reader can still get is the
    // next to come. At 0 a stale reader would resume at 0, below the floor, and
    // be told to re-snapshot on every poll.
    let oldest_retained = lowest_live.unwrap_or(if floor_seq > 0 { floor_seq + 1 } else { 0 });
    let mut statement = connection.prepare(
        "SELECT seq, kind, request_id, at_ns FROM collaboration_external_events
         WHERE endpoint_key = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
    )?;
    let rows = statement.query_map(params![key, after_i, limit_i], |row| {
        let seq: i64 = row.get(0)?;
        let kind: String = row.get(1)?;
        let request_id: String = row.get(2)?;
        let at_ns: i64 = row.get(3)?;
        Ok((seq, kind, request_id, at_ns))
    })?;
    let mut events = Vec::new();
    for row in rows {
        let (seq, kind, request_id, at_ns) = row?;
        let Some(kind) = ExternalEventKind::from_str(&kind) else {
            // Forward-compatible: skip an event kind a newer daemon wrote.
            tracing::debug!(kind, "skipping unknown external event kind");
            continue;
        };
        events.push(ExternalEvent {
            seq: u64::try_from(seq).unwrap_or(0),
            kind,
            request_id,
            at: OffsetDateTime::from_unix_timestamp_nanos(i128::from(at_ns))
                .unwrap_or(OffsetDateTime::UNIX_EPOCH),
        });
    }
    Ok(ExternalFeed {
        events,
        snapshot_needed,
        oldest_retained: u64::try_from(oldest_retained).unwrap_or(0),
        latest_seq: u64::try_from(latest_seq).unwrap_or(0),
    })
}
