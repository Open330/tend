//! The outbound relay's durable rows: every proposal to send something to an
//! external participant (what, to whom, its state and the owner's approval),
//! each engagement's fixed input set, and which external updates a local
//! agent has been told about. Owner-only, its own application id and lock,
//! beside `external.sqlite3` but never inside it.
use super::Payload;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::{fs::File, io, path::Path, sync::Mutex, time::Duration};

/// `MXEO`: refuses to adopt a database written by anything else.
const APPLICATION_ID: i64 = 0x4D58_454F;
const SCHEMA: &str = "PRAGMA application_id=0x4D58454F; PRAGMA user_version=1; \
    CREATE TABLE IF NOT EXISTS outbound (id TEXT PRIMARY KEY, kind TEXT NOT NULL, \
      engagement_id TEXT NOT NULL, participant_id TEXT NOT NULL, \
      participant_name TEXT NOT NULL, proposer TEXT NOT NULL, \
      workspace_id TEXT NOT NULL, work_id TEXT NOT NULL, payload TEXT NOT NULL, \
      state TEXT NOT NULL, approval_request_id TEXT, request_id TEXT, \
      note TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL); \
    CREATE INDEX IF NOT EXISTS outbound_request ON outbound(request_id); \
    CREATE TABLE IF NOT EXISTS fixed_inputs (engagement_id TEXT NOT NULL, \
      input_key TEXT NOT NULL, created_at INTEGER NOT NULL, \
      PRIMARY KEY (engagement_id, input_key)); \
    CREATE TABLE IF NOT EXISTS notified (request_id TEXT PRIMARY KEY, \
      sequence INTEGER NOT NULL); \
    CREATE TABLE IF NOT EXISTS relayed (row_id TEXT PRIMARY KEY, \
      request_id TEXT NOT NULL, sequence INTEGER NOT NULL);";

/// Where a proposal is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum State {
    /// Waiting for the owner's approval card.
    AwaitingApproval,
    /// Sent to the participant (directly, or after approval).
    Sent,
    /// The owner declined (or the card closed unanswered).
    Declined,
    /// Approved, but the engagement closed or the send failed: not sent.
    Refused,
    /// An inbound row: an external participant's message to the owner.
    Inbound,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingApproval => "awaiting_approval",
            Self::Sent => "sent",
            Self::Declined => "declined",
            Self::Refused => "refused",
            Self::Inbound => "inbound",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "awaiting_approval" => Self::AwaitingApproval,
            "sent" => Self::Sent,
            "declined" => Self::Declined,
            "inbound" => Self::Inbound,
            _ => Self::Refused,
        }
    }
}

/// One outbound (or inbound message) row.
#[derive(Debug, Clone, Serialize)]
pub(in crate::dashboard) struct Row {
    pub id: String,
    pub engagement_id: String,
    pub participant_id: String,
    pub participant_name: String,
    /// The proposing participant, as JSON (`collaboration::Participant`).
    #[serde(skip)]
    pub proposer: String,
    pub workspace_id: String,
    pub work_id: String,
    pub payload: Payload,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_request_id: Option<String>,
    /// The mailbox request this became (the assignment, the answered
    /// request, or the inbound message).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

pub(in crate::dashboard) struct Store {
    connection: Mutex<Connection>,
    _lock: Option<File>,
}

impl Store {
    /// An in-memory store (tests, and a dashboard without a token).
    pub(in crate::dashboard) fn memory() -> Self {
        let connection = Connection::open_in_memory().expect("an in-memory sqlite opens");
        connection
            .execute_batch(SCHEMA)
            .expect("the outbound schema applies");
        Self {
            connection: Mutex::new(connection),
            _lock: None,
        }
    }

    /// Open (creating if needed) the store at `path`, under an exclusive
    /// lease on a sibling lock file.
    pub(in crate::dashboard) fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            crate::dashboard::sharing::private_dir(parent)?;
        }
        let private_file = crate::dashboard::sharing::private_file;
        let lock = private_file(&path.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|error| io::Error::other(format!("cannot lock outbound storage: {error}")))?;
        private_file(path)?;
        let connection = Connection::open(path).map_err(io::Error::other)?;
        let application: i64 = connection
            .query_row("PRAGMA application_id", [], |row| row.get(0))
            .map_err(io::Error::other)?;
        let tables: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table'",
                [],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?;
        if (application == 0 && tables != 0) || (application != 0 && application != APPLICATION_ID)
        {
            return Err(io::Error::other(
                "not a supported tend external outbound database",
            ));
        }
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        connection
            .execute_batch(&format!("PRAGMA synchronous=FULL; {SCHEMA}"))
            .map_err(io::Error::other)?;
        Ok(Self {
            connection: Mutex::new(connection),
            _lock: Some(lock),
        })
    }

    fn connection(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(in crate::dashboard) fn insert(&self, row: &Row) -> io::Result<()> {
        let payload = serde_json::to_string(&row.payload).map_err(io::Error::other)?;
        self.connection()
            .execute(
                "INSERT INTO outbound (id, kind, engagement_id, participant_id, participant_name, \
                 proposer, workspace_id, work_id, payload, state, approval_request_id, request_id, \
                 note, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    row.id,
                    row.payload.kind(),
                    row.engagement_id,
                    row.participant_id,
                    row.participant_name,
                    row.proposer,
                    row.workspace_id,
                    row.work_id,
                    payload,
                    row.state.as_str(),
                    row.approval_request_id,
                    row.request_id,
                    row.note,
                    row.created_at,
                    row.updated_at,
                ],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// Move a row to `state`, recording what it became. Only from
    /// `from`: a row another pass already moved is left alone (`false`), so
    /// an approval is carried out at most once.
    pub(in crate::dashboard) fn transition(
        &self,
        id: &str,
        from: State,
        to: State,
        request_id: Option<&str>,
        note: Option<&str>,
        at: i64,
    ) -> io::Result<bool> {
        self.connection()
            .execute(
                "UPDATE outbound SET state = ?3, request_id = COALESCE(?4, request_id), \
                 note = COALESCE(?5, note), updated_at = ?6 WHERE id = ?1 AND state = ?2",
                params![id, from.as_str(), to.as_str(), request_id, note, at],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// Bind a still-waiting row to the engagement the owner just opened for
    /// it (the `@name` "open an engagement first" flow). Only while the row is
    /// `AwaitingApproval` and still unbound (its `engagement_id` is empty), so
    /// a second pass cannot repoint a row that already sent.
    pub(in crate::dashboard) fn set_engagement(
        &self,
        id: &str,
        engagement_id: &str,
        at: i64,
    ) -> io::Result<bool> {
        self.connection()
            .execute(
                "UPDATE outbound SET engagement_id = ?2, updated_at = ?3 \
                 WHERE id = ?1 AND engagement_id = '' AND state = 'awaiting_approval'",
                params![id, engagement_id, at],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    fn rows(&self, filter: &str, value: &dyn rusqlite::ToSql) -> io::Result<Vec<Row>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(&format!(
                "SELECT id, engagement_id, participant_id, participant_name, proposer, \
                 workspace_id, work_id, payload, state, approval_request_id, request_id, note, \
                 created_at, updated_at FROM outbound WHERE {filter} ORDER BY created_at, id"
            ))
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([value], |row| {
                Ok((
                    Row {
                        id: row.get(0)?,
                        engagement_id: row.get(1)?,
                        participant_id: row.get(2)?,
                        participant_name: row.get(3)?,
                        proposer: row.get(4)?,
                        workspace_id: row.get(5)?,
                        work_id: row.get(6)?,
                        payload: Payload::Answer {
                            request_id: String::new(),
                            body: String::new(),
                        },
                        state: State::parse(&row.get::<_, String>(8)?),
                        approval_request_id: row.get(9)?,
                        request_id: row.get(10)?,
                        note: row.get(11)?,
                        created_at: row.get(12)?,
                        updated_at: row.get(13)?,
                    },
                    row.get::<_, String>(7)?,
                ))
            })
            .map_err(io::Error::other)?;
        let mut out = Vec::new();
        for row in rows {
            let (mut row, payload) = row.map_err(io::Error::other)?;
            let Ok(payload) = serde_json::from_str(&payload) else {
                continue;
            };
            row.payload = payload;
            out.push(row);
        }
        Ok(out)
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn get(&self, id: &str) -> io::Result<Option<Row>> {
        Ok(self.rows("id = ?1", &id)?.pop())
    }

    /// The row whose mailbox request is `request_id` (an assignment or an
    /// inbound message).
    pub(in crate::dashboard) fn by_request(&self, request_id: &str) -> io::Result<Option<Row>> {
        Ok(self
            .rows(
                "request_id = ?1 AND kind IN ('assignment', 'message')",
                &request_id,
            )?
            .pop())
    }

    pub(in crate::dashboard) fn in_state(&self, state: State) -> io::Result<Vec<Row>> {
        self.rows("state = ?1", &state.as_str())
    }

    /// Every row newer than `since` (unix seconds), for the owner's view.
    pub(in crate::dashboard) fn recent(&self, since: i64) -> io::Result<Vec<Row>> {
        self.rows("updated_at >= ?1", &since)
    }

    /// Whether this engagement has sent anything yet: its first send always
    /// needs the owner.
    pub(in crate::dashboard) fn has_sent(&self, engagement_id: &str) -> io::Result<bool> {
        self.connection()
            .query_row(
                "SELECT COUNT(*) FROM outbound WHERE engagement_id = ?1 AND state = 'sent' \
                 AND kind IN ('assignment', 'answer')",
                params![engagement_id],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .map_err(io::Error::other)
    }

    pub(in crate::dashboard) fn fixed_inputs(
        &self,
        engagement_id: &str,
    ) -> io::Result<Vec<String>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare("SELECT input_key FROM fixed_inputs WHERE engagement_id = ?1")
            .map_err(io::Error::other)?;
        let keys = statement
            .query_map(params![engagement_id], |row| row.get::<_, String>(0))
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other);
        keys
    }

    /// Fix an engagement's input set, once: the inputs of the first send the
    /// owner approved. A set that exists is never widened here.
    pub(in crate::dashboard) fn fix_inputs(
        &self,
        engagement_id: &str,
        keys: &[String],
        at: i64,
    ) -> io::Result<()> {
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(io::Error::other)?;
        let existing: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM fixed_inputs WHERE engagement_id = ?1",
                params![engagement_id],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?;
        if existing == 0 {
            for key in keys {
                transaction
                    .execute(
                        "INSERT OR IGNORE INTO fixed_inputs (engagement_id, input_key, created_at) \
                         VALUES (?1, ?2, ?3)",
                        params![engagement_id, key, at],
                    )
                    .map_err(io::Error::other)?;
            }
        }
        transaction.commit().map_err(io::Error::other)
    }

    /// The highest update sequence a local agent was told about on
    /// `request_id`.
    pub(in crate::dashboard) fn notified(&self, request_id: &str) -> io::Result<u64> {
        self.connection()
            .query_row(
                "SELECT sequence FROM notified WHERE request_id = ?1",
                params![request_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map(|seq| seq.and_then(|s| u64::try_from(s).ok()).unwrap_or(0))
            .map_err(io::Error::other)
    }

    pub(in crate::dashboard) fn set_notified(
        &self,
        request_id: &str,
        sequence: u64,
    ) -> io::Result<()> {
        let sequence = i64::try_from(sequence).unwrap_or(i64::MAX);
        self.connection()
            .execute(
                "INSERT INTO notified (request_id, sequence) VALUES (?1, ?2) \
                 ON CONFLICT(request_id) DO UPDATE SET sequence = MAX(sequence, excluded.sequence)",
                params![request_id, sequence],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// The update sequence an approved answer row became, if it was sent.
    pub(in crate::dashboard) fn relayed(&self, row_id: &str) -> io::Result<Option<u64>> {
        self.connection()
            .query_row(
                "SELECT sequence FROM relayed WHERE row_id = ?1",
                params![row_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map(|seq| seq.and_then(|s| u64::try_from(s).ok()))
            .map_err(io::Error::other)
    }

    pub(in crate::dashboard) fn set_relayed(
        &self,
        row_id: &str,
        request_id: &str,
        sequence: u64,
    ) -> io::Result<()> {
        let sequence = i64::try_from(sequence).unwrap_or(i64::MAX);
        self.connection()
            .execute(
                "INSERT OR IGNORE INTO relayed (row_id, request_id, sequence) VALUES (?1, ?2, ?3)",
                params![row_id, request_id, sequence],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// The update sequences the relay wrote on `request_id`: the only
    /// requester text an external participant is shown.
    pub(in crate::dashboard) fn relayed_sequences(&self, request_id: &str) -> io::Result<Vec<u64>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare("SELECT sequence FROM relayed WHERE request_id = ?1")
            .map_err(io::Error::other)?;
        let sequences = statement
            .query_map(params![request_id], |row| row.get::<_, i64>(0))
            .map_err(io::Error::other)?
            .filter_map(Result::ok)
            .filter_map(|s| u64::try_from(s).ok())
            .collect();
        Ok(sequences)
    }
}
