//! The external participant's event feed.
//!
//! An external endpoint is not a pane, so it is never woken. Everything it
//! needs to learn — a subtask it was dispatched, an update or answer on an
//! open request, a cancellation — is written to a per-endpoint, monotonically
//! sequenced feed instead, which the endpoint polls through `external_events`.
//!
//! Each event is written in the *same database transaction* as the mailbox
//! mutation that produced it (see [`super::CollaborationStore`]'s external
//! methods). The feed and the request rows therefore never disagree: a reader
//! that sees event seq N can read every request mutation up to N, and a crash
//! between the two is impossible because there is only one commit.
use super::ExternalEndpoint;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// What happened to an external endpoint's request. The body itself is read
/// with `external_get_assignment`/the mailbox projection; the event carries
/// only metadata so the feed stays a cursor, never a second copy of content.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExternalEventKind {
    /// A new subtask was dispatched to this endpoint.
    Dispatched,
    /// The endpoint's claim of the dispatched attempt was accepted.
    Claimed,
    /// A progress update or question was appended (either direction).
    Updated,
    /// The endpoint submitted a report (promoted, or recorded late).
    Submitted,
    /// The request was cancelled by its local sender.
    Cancelled,
    /// A terminal reply reached the request.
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

/// The stable key of an endpoint's feed: its participant and engagement.
pub(super) fn endpoint_key(endpoint: &ExternalEndpoint) -> String {
    format!("{}:{}", endpoint.participant_id, endpoint.engagement_id)
}

/// The table backing every endpoint feed. The composite primary key makes
/// `(endpoint, seq)` unique, so two events can never share a sequence number,
/// and the per-endpoint `MAX(seq)` read + insert happen inside the caller's
/// transaction, which serializes allocation.
pub(super) const CREATE_TABLE_SQL: &str =
    "CREATE TABLE IF NOT EXISTS collaboration_external_events (
    endpoint_key TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    request_id TEXT NOT NULL,
    at_ns INTEGER NOT NULL,
    PRIMARY KEY (endpoint_key, seq)
);";

/// Append one event to `endpoint`'s feed inside the open `transaction`,
/// returning the row written. The next sequence is `MAX(seq)+1` for this
/// endpoint, read under the same transaction the request mutation holds.
pub(super) fn append(
    transaction: &Connection,
    endpoint: &ExternalEndpoint,
    kind: ExternalEventKind,
    request_id: &str,
    at: OffsetDateTime,
) -> rusqlite::Result<ExternalEvent> {
    let key = endpoint_key(endpoint);
    let next: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM collaboration_external_events WHERE endpoint_key = ?1",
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
    Ok(ExternalEvent {
        seq: u64::try_from(next).unwrap_or(0),
        kind,
        request_id: request_id.to_string(),
        at,
    })
}

/// Read `endpoint`'s events after cursor `after`, oldest first, capped at
/// `limit`. A fresh reader passes `after = 0`.
pub(super) fn read_after(
    connection: &Connection,
    endpoint: &ExternalEndpoint,
    after: u64,
    limit: usize,
) -> rusqlite::Result<Vec<ExternalEvent>> {
    let key = endpoint_key(endpoint);
    let after = i64::try_from(after).unwrap_or(i64::MAX);
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut statement = connection.prepare(
        "SELECT seq, kind, request_id, at_ns FROM collaboration_external_events
         WHERE endpoint_key = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
    )?;
    let rows = statement.query_map(params![key, after, limit], |row| {
        let seq: i64 = row.get(0)?;
        let kind: String = row.get(1)?;
        let request_id: String = row.get(2)?;
        let at_ns: i64 = row.get(3)?;
        Ok((seq, kind, request_id, at_ns))
    })?;
    let mut events = Vec::new();
    for row in rows {
        let (seq, kind, request_id, at_ns) = row?;
        let kind = match kind.as_str() {
            "dispatched" => ExternalEventKind::Dispatched,
            "claimed" => ExternalEventKind::Claimed,
            "updated" => ExternalEventKind::Updated,
            "submitted" => ExternalEventKind::Submitted,
            "cancelled" => ExternalEventKind::Cancelled,
            "replied" => ExternalEventKind::Replied,
            other => {
                // Forward-compatible: skip an event kind a newer daemon wrote.
                tracing::debug!(kind = other, "skipping unknown external event kind");
                continue;
            }
        };
        events.push(ExternalEvent {
            seq: u64::try_from(seq).unwrap_or(0),
            kind,
            request_id,
            at: OffsetDateTime::from_unix_timestamp_nanos(i128::from(at_ns))
                .unwrap_or(OffsetDateTime::UNIX_EPOCH),
        });
    }
    Ok(events)
}
