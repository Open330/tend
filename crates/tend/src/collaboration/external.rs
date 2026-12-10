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
//! The feed is pruned with request history: [`super::CollaborationStore`]'s
//! `prune_history` deletes the events of any request it removes, so a cursor is
//! valid only as long as its request rows are retained (the configured
//! `retention_days`). A reader whose cursor predates retention re-reads from
//! `after = 0` and reconciles against the surviving assignment rows.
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
/// the next sequence to hand out) that survives pruning, so a sequence number
/// is never reused even after every event of an endpoint is deleted — a reader
/// holding cursor `N` can never be shown a *different* event re-numbered `N`.
/// It also records `oldest_retained`, the lowest seq still in the events table,
/// so a reader whose cursor is older than what we kept is told to re-snapshot
/// instead of silently missing the gap.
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
    oldest_retained INTEGER NOT NULL DEFAULT 0
);";

/// What a feed read returns: the events after the cursor, plus whether the
/// cursor fell behind retention so the reader must re-snapshot.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalFeed {
    pub events: Vec<ExternalEvent>,
    /// The reader's cursor is older than the oldest retained event: events
    /// between the cursor and `oldest_retained - 1` were pruned. The reader
    /// should reconcile against the surviving assignment rows (a snapshot)
    /// rather than assume it saw everything.
    pub snapshot_needed: bool,
    /// The lowest sequence still retained for this endpoint (0 when empty).
    pub oldest_retained: u64,
    /// The highest sequence ever assigned to this endpoint (its high-water
    /// mark minus one; 0 when none assigned). A reader can poll from here.
    pub latest_seq: u64,
}

/// A no-database endpoint feed held in memory (tests). Tracks its own
/// high-water mark so a sequence is never reused across trimming/pruning,
/// mirroring the durable `_cursors` row.
#[derive(Debug, Clone, Default)]
pub(super) struct MirrorFeed {
    /// Next sequence to hand out (monotonic; survives trimming).
    pub(super) high_water: u64,
    /// Lowest sequence still retained (0 when empty).
    pub(super) oldest_retained: u64,
    pub(super) events: Vec<ExternalEvent>,
}

impl MirrorFeed {
    /// Append an event with the next monotonic sequence, bounding the retained
    /// window. Returns the event written.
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
        if self.oldest_retained == 0 {
            self.oldest_retained = seq;
        }
        self.events.push(event.clone());
        if self.events.len() > cap {
            let overflow = self.events.len() - cap;
            self.events.drain(0..overflow);
            self.oldest_retained = self.events.first().map_or(self.high_water, |e| e.seq);
        }
        event
    }

    /// Record a database-assigned event (its `seq` already allocated by
    /// [`append`]) into the mirror, advancing the high-water mark past it and
    /// bounding the retained window. Idempotent: an event whose seq the mirror
    /// has already recorded is ignored.
    pub(super) fn record(&mut self, event: ExternalEvent, cap: usize) {
        if self.events.iter().any(|e| e.seq == event.seq) {
            return;
        }
        self.high_water = self.high_water.max(event.seq + 1);
        if self.oldest_retained == 0 {
            self.oldest_retained = event.seq;
        }
        self.events.push(event);
        if self.events.len() > cap {
            let overflow = self.events.len() - cap;
            self.events.drain(0..overflow);
            self.oldest_retained = self.events.first().map_or(self.high_water, |e| e.seq);
        }
    }

    /// Drop events of pruned requests and refresh `oldest_retained`. The
    /// high-water mark is never lowered.
    pub(super) fn drop_requests(&mut self, dropped: &std::collections::HashSet<&String>) {
        let before = self.events.len();
        self.events.retain(|e| !dropped.contains(&e.request_id));
        if self.events.len() != before {
            self.oldest_retained = self.events.first().map_or(self.high_water, |e| e.seq);
        }
    }

    /// Read events after `after`, with the staleness signal, mirroring
    /// [`read_after`].
    pub(super) fn feed_after(&self, after: u64, limit: usize) -> ExternalFeed {
        let latest_seq = self.high_water.saturating_sub(1);
        let snapshot_needed =
            after > 0 && self.oldest_retained > 1 && after < self.oldest_retained - 1;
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
            oldest_retained: self.oldest_retained,
            latest_seq,
        }
    }
}

/// Append one event to `endpoint`'s feed inside the open `transaction`,
/// returning the row written. The sequence is the endpoint's monotonic
/// high-water mark, which is bumped and persisted in the `_cursors` table so a
/// sequence is never reused even across pruning. Read + bump + insert all run
/// inside the caller's transaction, which serializes allocation.
pub(super) fn append(
    transaction: &Connection,
    endpoint: &ExternalEndpoint,
    kind: ExternalEventKind,
    request_id: &str,
    at: OffsetDateTime,
) -> rusqlite::Result<ExternalEvent> {
    let key = endpoint_key(endpoint);
    // The next sequence is the persisted high-water mark, never derived from
    // MAX(seq) over the (prunable) events table.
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
    // Persist the bumped high-water mark and, for a first event, seed
    // oldest_retained with the seq just used. The high-water mark
    // (`next_seq`) always lands at `next + 1`, whether the row is new or
    // updated, so the next event never reuses this sequence.
    transaction.execute(
        "INSERT INTO collaboration_external_cursors (endpoint_key, next_seq, oldest_retained)
         VALUES (?1, ?3, ?2)
         ON CONFLICT(endpoint_key) DO UPDATE SET next_seq = ?3",
        params![key, next, next + 1],
    )?;
    Ok(ExternalEvent {
        seq: u64::try_from(next).unwrap_or(0),
        kind,
        request_id: request_id.to_string(),
        at,
    })
}

/// Delete every event of the named requests inside the open `transaction`,
/// called when their rows are pruned so the feed does not outlive its history.
/// The high-water mark is untouched (never reused); `oldest_retained` is
/// recomputed per affected endpoint so a stale cursor can be detected.
pub(super) fn delete_for_requests(
    transaction: &Connection,
    request_ids: &[String],
) -> rusqlite::Result<()> {
    if request_ids.is_empty() {
        return Ok(());
    }
    // Endpoints touched by this prune, so we can refresh their oldest_retained.
    let mut touched: std::collections::HashSet<String> = std::collections::HashSet::new();
    for id in request_ids {
        let mut statement = transaction.prepare(
            "SELECT DISTINCT endpoint_key FROM collaboration_external_events WHERE request_id = ?1",
        )?;
        let keys = statement.query_map(params![id], |row| row.get::<_, String>(0))?;
        for key in keys {
            touched.insert(key?);
        }
        transaction.execute(
            "DELETE FROM collaboration_external_events WHERE request_id = ?1",
            params![id],
        )?;
    }
    for key in touched {
        // The lowest seq still present, or the high-water mark when the feed is
        // now empty (so oldest_retained == next_seq means "nothing retained").
        let oldest: i64 = transaction
            .query_row(
                "SELECT COALESCE(
                     (SELECT MIN(seq) FROM collaboration_external_events WHERE endpoint_key = ?1),
                     (SELECT next_seq FROM collaboration_external_cursors WHERE endpoint_key = ?1),
                     0)",
                params![key],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        transaction.execute(
            "UPDATE collaboration_external_cursors SET oldest_retained = ?2 WHERE endpoint_key = ?1",
            params![key, oldest],
        )?;
    }
    Ok(())
}

/// Read `endpoint`'s events after cursor `after`, oldest first, capped at
/// `limit`. A fresh reader passes `after = 0`. The result flags whether the
/// cursor fell behind retention.
pub(super) fn read_after(
    connection: &Connection,
    endpoint: &ExternalEndpoint,
    after: u64,
    limit: usize,
) -> rusqlite::Result<ExternalFeed> {
    let key = endpoint_key(endpoint);
    let after_i = i64::try_from(after).unwrap_or(i64::MAX);
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    // Cursor bookkeeping: high-water mark and oldest retained seq.
    let (next_seq, oldest_retained): (i64, i64) = connection
        .query_row(
            "SELECT next_seq, oldest_retained FROM collaboration_external_cursors WHERE endpoint_key = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or((1, 0));
    let latest_seq = (next_seq - 1).max(0);
    // A non-fresh cursor that is older than the oldest retained event (and
    // something was pruned above it) missed a gap: signal a re-snapshot.
    let snapshot_needed = after > 0
        && oldest_retained > 0
        && after_i < oldest_retained - 1
        && oldest_retained - 1 > 0;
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
