//! The outbound relay's durable rows: every proposal to send something to an
//! external participant (what, to whom, its state and the owner's approval),
//! each engagement's fixed input set, and which external updates a local
//! agent has been told about. Owner-only, its own application id and lock,
//! beside `external.sqlite3` but never inside it.
use super::Payload;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::{fs::File, io, path::Path, sync::Mutex, time::Duration};

mod standing;
pub(in crate::dashboard) use standing::{Charge, Standing, MAX_DAILY, MAX_DAYS};

/// `MXEO`: refuses to adopt a database written by anything else.
const APPLICATION_ID: i64 = 0x4D58_454F;
/// The current on-disk layout. This store holds only the outbound relay's own
/// derived rows (proposals, fixed inputs, approved payloads, notified/relayed
/// bookkeeping) — never the sole record of anything the owner must not lose. So
/// an open against any *other* version simply drops and recreates the tables in
/// one transaction (see [`Store::open`]); there is no migration to preserve the
/// old rows. Bump this whenever a column, index, or table shape changes in a
/// way a released build could not work beside. A purely additive table or
/// column does not bump it ([`standing`], [`add_relayed_identity`]): a bump
/// would drop an installed host's rows on upgrade and again on rollback.
const SCHEMA_VERSION: i64 = 4;
/// The whole schema, created in one batch after any version reset.
const SCHEMA: &str = "PRAGMA application_id=0x4D58454F; \
    CREATE TABLE IF NOT EXISTS outbound (id TEXT PRIMARY KEY, kind TEXT NOT NULL, \
      engagement_id TEXT NOT NULL, participant_id TEXT NOT NULL, \
      participant_name TEXT NOT NULL, proposer TEXT NOT NULL, \
      workspace_id TEXT NOT NULL, work_id TEXT NOT NULL, payload TEXT NOT NULL, \
      state TEXT NOT NULL, approval_request_id TEXT, request_id TEXT, \
      note TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, \
      dispatch_id TEXT, approval_reason TEXT, card_body TEXT); \
    CREATE INDEX IF NOT EXISTS outbound_request ON outbound(request_id); \
    CREATE UNIQUE INDEX IF NOT EXISTS outbound_dispatch \
      ON outbound(participant_id, dispatch_id) WHERE dispatch_id IS NOT NULL; \
    CREATE TABLE IF NOT EXISTS fixed_inputs (engagement_id TEXT NOT NULL, \
      input_key TEXT NOT NULL, created_at INTEGER NOT NULL, \
      PRIMARY KEY (engagement_id, input_key)); \
    CREATE TABLE IF NOT EXISTS approved_payloads (engagement_id TEXT NOT NULL, \
      payload_hash TEXT NOT NULL, created_at INTEGER NOT NULL, \
      PRIMARY KEY (engagement_id, payload_hash)); \
    CREATE TABLE IF NOT EXISTS notified (request_id TEXT PRIMARY KEY, \
      sequence INTEGER NOT NULL); \
    CREATE TABLE IF NOT EXISTS relayed (row_id TEXT PRIMARY KEY, \
      request_id TEXT NOT NULL, sequence INTEGER, body TEXT); \
    CREATE TABLE IF NOT EXISTS fixed_inputs_set (engagement_id TEXT PRIMARY KEY, \
      created_at INTEGER NOT NULL); \
    CREATE TABLE IF NOT EXISTS expiry_reminders (row_id TEXT NOT NULL, \
      expires_at INTEGER NOT NULL, stage INTEGER NOT NULL, attempts INTEGER NOT NULL, \
      retry_at INTEGER, PRIMARY KEY (row_id, expires_at, stage));";
/// Drop every table this store owns, so a version reset starts from a clean
/// shape (old indexes and columns go with the tables). Run inside the reset
/// transaction, before [`SCHEMA`].
const DROP_ALL: &str = "DROP TABLE IF EXISTS outbound; \
    DROP TABLE IF EXISTS fixed_inputs; \
    DROP TABLE IF EXISTS approved_payloads; \
    DROP TABLE IF EXISTS notified; \
    DROP TABLE IF EXISTS relayed; \
    DROP TABLE IF EXISTS fixed_inputs_set; \
    DROP TABLE IF EXISTS expiry_reminders;";

/// How often one expiry warning is tried before it is given up: at once, then
/// 1, 4, 16 and 64 minutes after each failure.
const REMINDER_ATTEMPTS: i64 = 5;

/// The note on an approved assignment marked `Sent` before its mailbox
/// dispatch is confirmed. The mark comes first so that no build, this one or
/// an earlier one that knows dispatch ids only as `dispatch-<uuid>`, ever
/// dispatches the same approved row twice after a stop between the two
/// writes: a row in this state is `Sent` to every build, and this build
/// dispatches it again at its next sweep (the mailbox dedupes it by its
/// dispatch id), then clears the note. This build reads such a row as
/// [`State::Sending`], never as `Sent`.
pub(in crate::dashboard) const DISPATCHING_NOTE: &str = "dispatching";

/// Where a proposal is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::dashboard) enum State {
    /// Waiting for the owner's approval card.
    AwaitingApproval,
    /// Sent to the participant (directly, or after approval).
    Sent,
    /// Approved and on its way, not yet confirmed in the mailbox: stored as
    /// `sent` with [`DISPATCHING_NOTE`] (so no build sends it twice), read
    /// by this one as not sent. It takes a slot of the engagement's
    /// concurrency budget, is no prior send for the first-send rules, and
    /// its receipt says it has not been delivered yet.
    Sending,
    /// The owner declined (or the card closed unanswered).
    Declined,
    /// The approval card became terminal with no owner decision (it was
    /// withdrawn, superseded, or expired) — distinct from an explicit decline,
    /// so the receipt never attributes the outcome to the owner.
    Expired,
    /// Approved, but the engagement closed or the send failed: not sent.
    Refused,
    /// An inbound row: an external participant's message to the owner.
    Inbound,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingApproval => "awaiting_approval",
            Self::Sent | Self::Sending => "sent",
            Self::Declined => "declined",
            Self::Expired => "expired",
            Self::Refused => "refused",
            Self::Inbound => "inbound",
        }
    }

    fn parse(value: &str, note: Option<&str>) -> Self {
        match value {
            "awaiting_approval" => Self::AwaitingApproval,
            "sent" if note == Some(DISPATCHING_NOTE) => Self::Sending,
            "sent" => Self::Sent,
            "declined" => Self::Declined,
            "expired" => Self::Expired,
            "inbound" => Self::Inbound,
            _ => Self::Refused,
        }
    }

    /// A stable audit verb for the row's current state.
    pub(in crate::dashboard) fn as_audit(self) -> &'static str {
        match self {
            Self::AwaitingApproval => "awaiting_approval",
            Self::Sent => "sent",
            Self::Sending => "sending",
            Self::Declined => "declined",
            Self::Expired => "expired",
            Self::Refused => "refused",
            Self::Inbound => "inbound",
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
    /// The caller's dispatch id (the external `tend_call_peer` retry key), if
    /// one was given. Rows are deduped by `(engagement_id, dispatch_id)` so a
    /// retry reuses the existing proposal instead of creating a second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    /// The approval reason frozen at insert: `Some` when the proposal needs the
    /// owner, `None` for a direct send within the fixed set. Computed once under
    /// the store lock so every later card create is byte-identical.
    #[serde(skip)]
    pub approval_reason: Option<String>,
    /// The exact approval card body, rendered and frozen at insert (for a row
    /// that needs approval). Card creation anywhere reuses this verbatim with the
    /// deterministic dispatch id, so a re-create dedupes to the same card instead
    /// of a `DispatchConflict` on a differently-rendered body.
    #[serde(skip)]
    pub card_body: Option<String>,
}

pub(in crate::dashboard) struct Store {
    connection: Mutex<Connection>,
    _lock: Option<File>,
    /// Makes [`Self::recent`] fail, for a test of a store read error.
    #[cfg(test)]
    fail_recent: std::sync::atomic::AtomicBool,
    /// How many next budget reads ([`Self::sending_assignment_ids`]) fail.
    #[cfg(test)]
    fail_budget_reads: std::sync::atomic::AtomicUsize,
    /// Held by a test to keep a mailbox write from finishing.
    #[cfg(test)]
    pub(in crate::dashboard) write_gate: tokio::sync::Mutex<()>,
    /// Makes the next [`Self::set_approval`] fail.
    #[cfg(test)]
    fail_set_approval: std::sync::atomic::AtomicBool,
}

impl Store {
    /// An in-memory store (tests, and a dashboard without a token).
    pub(in crate::dashboard) fn memory() -> Self {
        let connection = Connection::open_in_memory().expect("an in-memory sqlite opens");
        connection
            .execute_batch(&format!("{SCHEMA} {}", standing::SCHEMA))
            .expect("the outbound schema applies");
        add_relayed_identity(&connection).expect("the relay identity applies");
        connection
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .expect("stamp the schema version");
        Self {
            connection: Mutex::new(connection),
            _lock: None,
            #[cfg(test)]
            fail_recent: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_budget_reads: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            write_gate: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            fail_set_approval: std::sync::atomic::AtomicBool::new(false),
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
            .pragma_update(None, "synchronous", "FULL")
            .map_err(io::Error::other)?;
        // The on-disk layout is version-gated. If `user_version` does not match
        // the current `SCHEMA_VERSION`, drop and recreate every table in ONE
        // transaction. This store holds only derived relay bookkeeping (no
        // durable owner record), so a reset loses nothing the owner must keep —
        // and it means neither an older never-released shape nor a half-migrated
        // one can keep a stale index or column that would fail a later
        // read/write. A fresh database reports version 0 and takes the same path
        // (its empty tables are dropped and recreated). `user_version` is set
        // after the commit — SQLite forbids setting it inside a transaction.
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(io::Error::other)?;
        let batch = if version == SCHEMA_VERSION {
            let repair = standing::repair(&connection)?;
            format!("BEGIN; {SCHEMA} {} {repair} COMMIT;", standing::SCHEMA)
        } else {
            format!(
                "BEGIN; {DROP_ALL} {} {SCHEMA} {} COMMIT;",
                standing::DROP_ALL,
                standing::SCHEMA
            )
        };
        connection.execute_batch(&batch).map_err(io::Error::other)?;
        add_relayed_identity(&connection)?;
        connection
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(io::Error::other)?;
        Ok(Self {
            connection: Mutex::new(connection),
            _lock: Some(lock),
            #[cfg(test)]
            fail_recent: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_budget_reads: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            write_gate: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            fail_set_approval: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn connection(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(in crate::dashboard) fn insert(&self, row: &Row) -> io::Result<()> {
        Self::insert_in(&self.connection(), row)
    }

    /// Insert one row through the given connection (a plain connection or a
    /// transaction), so dedupe-and-insert can share one lock.
    fn insert_in(connection: &Connection, row: &Row) -> io::Result<()> {
        let payload = serde_json::to_string(&row.payload).map_err(io::Error::other)?;
        connection
            .execute(
                "INSERT INTO outbound (id, kind, engagement_id, participant_id, participant_name, \
                 proposer, workspace_id, work_id, payload, state, approval_request_id, request_id, \
                 note, created_at, updated_at, dispatch_id, approval_reason, card_body) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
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
                    row.dispatch_id,
                    row.approval_reason,
                    row.card_body,
                ],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// Insert `row`, unless a proposal for `(engagement_id, dispatch_id)`
    /// already exists — then return that existing row and insert nothing. The
    /// check and the insert run under one connection lock inside a transaction,
    /// so two concurrent retries create exactly one row. With no `dispatch_id`
    /// (the owner CLI path) this is a plain insert. Returns the row that is now
    /// on record (the existing one, or the freshly inserted `row`), and whether
    /// it was freshly inserted.
    /// Insert `row`, unless a proposal for `(participant_id, dispatch_id)`
    /// already exists — then return that existing row and insert nothing. A
    /// `UNIQUE` index on `(participant_id, dispatch_id)` makes this atomic even
    /// across the open-engagement and bound paths: the check and the insert run
    /// under one connection lock inside a transaction, and the unique index is
    /// the final backstop (a losing concurrent insert gets the existing row).
    /// With no `dispatch_id` (the owner CLI path) this is a plain insert.
    /// Returns the row that is now on record (the existing one, or the freshly
    /// inserted `row`), and whether it was freshly inserted.
    pub(in crate::dashboard) fn insert_deduped(&self, row: &Row) -> io::Result<(Row, bool)> {
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(io::Error::other)?;
        if let Some(dispatch_id) = row.dispatch_id.as_deref() {
            let existing = Self::rows_in(
                &transaction,
                "participant_id = ?1 AND dispatch_id = ?2",
                params![row.participant_id, dispatch_id],
            )?
            .pop();
            if let Some(existing) = existing {
                transaction.commit().map_err(io::Error::other)?;
                return Ok((existing, false));
            }
        }
        match Self::insert_in(&transaction, row) {
            Ok(()) => {
                transaction.commit().map_err(io::Error::other)?;
                Ok((row.clone(), true))
            }
            // A concurrent insert won the (participant, dispatch_id) race between
            // our read and our insert: the unique index refused the duplicate.
            // Roll back and return the row that landed.
            Err(error) if row.dispatch_id.is_some() => {
                drop(transaction);
                let dispatch_id = row.dispatch_id.as_deref().unwrap_or_default();
                let existing = Self::rows_in(
                    &connection,
                    "participant_id = ?1 AND dispatch_id = ?2",
                    params![row.participant_id, dispatch_id],
                )
                .ok()
                .and_then(|mut rows| rows.pop());
                match existing {
                    Some(existing) => Ok((existing, false)),
                    None => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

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
                 note = CASE WHEN ?8 THEN ?7 WHEN ?9 THEN ?5 ELSE COALESCE(?5, note) END, \
                 updated_at = ?6 WHERE id = ?1 AND state = ?2 AND \
                 (CASE WHEN ?10 THEN note IS ?7 ELSE note IS NOT ?7 END)",
                params![
                    id,
                    from.as_str(),
                    to.as_str(),
                    request_id,
                    note,
                    at,
                    DISPATCHING_NOTE,
                    // Into `Sending`: the note is the mark itself.
                    to == State::Sending,
                    // Out of `Sending`: the mark goes (the given note or none).
                    from == State::Sending,
                    from == State::Sending,
                ],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// Attach the owner's approval card id to a freshly inserted row, while it
    /// is still `AwaitingApproval` and has no card yet. Returns whether it was
    /// set (a row that already has a card, or is no longer awaiting, is left
    /// alone).
    pub(in crate::dashboard) fn set_approval(
        &self,
        id: &str,
        approval_request_id: &str,
        at: i64,
    ) -> io::Result<bool> {
        #[cfg(test)]
        if self
            .fail_set_approval
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(io::Error::other("injected write failure"));
        }
        self.connection()
            .execute(
                "UPDATE outbound SET approval_request_id = ?2, updated_at = ?3 \
                 WHERE id = ?1 AND state = 'awaiting_approval' AND approval_request_id IS NULL",
                params![id, approval_request_id, at],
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

    /// The approved assignments marked `Sent` before their dispatch was
    /// confirmed ([`DISPATCHING_NOTE`]): the mailbox write may not have
    /// happened yet, so they are dispatched again (the mailbox dedupes by
    /// dispatch id). The sweep reads them with [`Self::dispatching_checked`].
    #[cfg(test)]
    pub(in crate::dashboard) fn dispatching(&self) -> io::Result<Vec<Row>> {
        self.rows("state = 'sent' AND note = ?1", &DISPATCHING_NOTE)
    }

    /// The ids of an engagement's assignment rows on their way, read by id
    /// alone (no payload decoding, so a row whose payload no longer decodes
    /// is still one): the budget's rows the mailbox may not hold yet.
    pub(in crate::dashboard) fn sending_assignment_ids(
        &self,
        engagement_id: &str,
    ) -> io::Result<Vec<String>> {
        #[cfg(test)]
        if self.fail_recent.load(std::sync::atomic::Ordering::SeqCst) || self.take_budget_failure()
        {
            return Err(io::Error::other("injected read failure"));
        }
        let connection = self.connection();
        let mut statement = connection
            .prepare(
                "SELECT id FROM outbound WHERE engagement_id = ?1 AND state = 'sent' \
                 AND note = ?2 AND kind = 'assignment' ORDER BY created_at, id",
            )
            .map_err(io::Error::other)?;
        let ids = statement
            .query_map(params![engagement_id, DISPATCHING_NOTE], |row| {
                row.get::<_, String>(0)
            })
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other);
        ids
    }

    /// The dispatch of a row marked `Sent` ahead of it is confirmed, in one
    /// transaction: the engagement's inputs fixed (`fix_keys`, given for its
    /// first send; nothing changes when a set is already fixed), the payload
    /// remembered as approved, a charge to the standing text setting dated to
    /// `at` (read after the mailbox had it), and last the row's [`DISPATCHING_NOTE`]
    /// cleared with `request_id` recorded (a retry may have found it under
    /// the other id shape). Only a row with a linked card is remembered as
    /// approved: the owner saw no other. A stop before the commit leaves all
    /// of it undone and the row pending. `false` when the row was not pending.
    pub(in crate::dashboard) fn confirm_dispatch(
        &self,
        id: &str,
        request_id: &str,
        engagement_id: &str,
        fix_keys: Option<&[String]>,
        payload_hash: &str,
        at: i64,
    ) -> io::Result<bool> {
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(io::Error::other)?;
        if let Some(keys) = fix_keys {
            fix_set_once(&transaction, engagement_id, keys, at)?;
        }
        transaction
            .execute(
                "INSERT OR IGNORE INTO approved_payloads (engagement_id, payload_hash, created_at) \
                 SELECT ?1, ?2, ?3 WHERE EXISTS \
                 (SELECT 1 FROM outbound WHERE id = ?4 AND approval_request_id IS NOT NULL)",
                params![engagement_id, payload_hash, at, id],
            )
            .map_err(io::Error::other)?;
        standing::date_delivery(&transaction, id, at)?;
        let cleared = transaction
            .execute(
                "UPDATE outbound SET note = NULL, request_id = ?3, updated_at = ?4 \
                 WHERE id = ?1 AND state = 'sent' AND note = ?2",
                params![id, DISPATCHING_NOTE, request_id, at],
            )
            .map_err(io::Error::other)?;
        transaction.commit().map_err(io::Error::other)?;
        Ok(cleared == 1)
    }

    /// Finish the approval bookkeeping of an engagement's confirmed sends,
    /// idempotently and in one transaction (the rule `confirm_dispatch`
    /// keeps): the payload hashes of the sent assignments the owner approved
    /// (`payload_hashes`) remembered as such,
    /// and, when the engagement has no fixed input set yet, the first send's
    /// inputs fixed. A released build wrote `Sent` before that bookkeeping,
    /// so a stop in between left it undone. A payload that
    /// only ever went out without asking is not remembered, and what a released
    /// build recorded about it is removed ([`Self::unseen_hashes`]).
    pub(in crate::dashboard) fn repair_sent_bookkeeping(
        &self,
        engagement_id: &str,
        common_keys: &[String],
        payload_hashes: &[String],
        at: i64,
    ) -> io::Result<()> {
        let unseen = self.unseen_hashes(engagement_id)?;
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(io::Error::other)?;
        fix_set_once(&transaction, engagement_id, common_keys, at)?;
        for hash in payload_hashes.iter().filter(|hash| !unseen.contains(*hash)) {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO approved_payloads (engagement_id, payload_hash, created_at) \
                     VALUES (?1, ?2, ?3)",
                    params![engagement_id, hash, at],
                )
                .map_err(io::Error::other)?;
        }
        for hash in &unseen {
            transaction
                .execute(
                    "DELETE FROM approved_payloads WHERE engagement_id = ?1 AND payload_hash = ?2",
                    params![engagement_id, hash],
                )
                .map_err(io::Error::other)?;
        }
        transaction.commit().map_err(io::Error::other)
    }

    /// Move a row's creation time, for a sweep-order test.
    #[cfg(test)]
    pub(in crate::dashboard) fn set_created_at_for_test(&self, id: &str, at: i64) {
        self.connection()
            .execute(
                "UPDATE outbound SET created_at = ?2 WHERE id = ?1",
                params![id, at],
            )
            .unwrap();
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn set_updated_at_for_test(&self, id: &str, at: i64) {
        self.connection()
            .execute(
                "UPDATE outbound SET updated_at = ?2 WHERE id = ?1",
                params![id, at],
            )
            .unwrap();
    }

    /// Whether this budget read is one made to fail (and counts it).
    #[cfg(test)]
    fn take_budget_failure(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let left = self.fail_budget_reads.load(SeqCst);
        left > 0
            && self
                .fail_budget_reads
                .compare_exchange(left, left - 1, SeqCst, SeqCst)
                .is_ok()
    }

    /// Make the next approval-card link fail.
    #[cfg(test)]
    pub(in crate::dashboard) fn fail_set_approval_for_test(&self) {
        self.fail_set_approval
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Make the next `count` budget reads fail.
    #[cfg(test)]
    pub(in crate::dashboard) fn fail_budget_reads_for_test(&self, count: usize) {
        self.fail_budget_reads
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Give the relay table the shape a released build created.
    #[cfg(test)]
    pub(in crate::dashboard) fn downgrade_relayed_for_test(&self) {
        self.connection()
            .execute_batch(
                "DROP INDEX relayed_answer; ALTER TABLE relayed DROP COLUMN answers_seq;",
            )
            .unwrap();
    }

    /// A relay record's stored answer identity column.
    #[cfg(test)]
    pub(in crate::dashboard) fn stored_answers_seq_for_test(&self, row_id: &str) -> Option<i64> {
        self.connection()
            .query_row(
                "SELECT answers_seq FROM relayed WHERE row_id = ?1",
                params![row_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// A relay record as a released build writes it: no answer identity.
    #[cfg(test)]
    pub(in crate::dashboard) fn insert_released_relayed_for_test(
        &self,
        row_id: &str,
        request_id: &str,
        sequence: Option<u64>,
        body: &str,
    ) {
        self.connection()
            .execute(
                "INSERT INTO relayed (row_id, request_id, sequence, body) VALUES (?1, ?2, ?3, ?4)",
                params![
                    row_id,
                    request_id,
                    sequence.map(|s| i64::try_from(s).unwrap()),
                    body
                ],
            )
            .unwrap();
    }

    /// Clear the body of `request_id`'s relay records, as a damaged store.
    #[cfg(test)]
    pub(in crate::dashboard) fn null_relayed_body_for_test(&self, request_id: &str) {
        self.connection()
            .execute(
                "UPDATE relayed SET body = NULL WHERE request_id = ?1",
                params![request_id],
            )
            .unwrap();
    }

    /// Store a proposer record no build can decode for a row.
    #[cfg(test)]
    pub(in crate::dashboard) fn corrupt_proposer_for_test(&self, id: &str) {
        self.connection()
            .execute(
                "UPDATE outbound SET proposer = '{not json' WHERE id = ?1",
                params![id],
            )
            .unwrap();
    }

    /// Store a payload no build can decode for a row.
    #[cfg(test)]
    pub(in crate::dashboard) fn corrupt_payload_for_test(&self, id: &str) {
        self.connection()
            .execute(
                "UPDATE outbound SET payload = '{not json' WHERE id = ?1",
                params![id],
            )
            .unwrap();
    }

    /// Make every later read and write of the outbound rows fail.
    #[cfg(test)]
    pub(in crate::dashboard) fn break_outbound_for_test(&self) {
        self.connection()
            .execute_batch("DROP TABLE outbound")
            .unwrap();
    }

    /// Make every later [`Self::recent`], [`Self::in_state`],
    /// [`Self::live`] and [`Self::sending_assignment_ids`] read fail.
    #[cfg(test)]
    pub(in crate::dashboard) fn fail_recent_for_test(&self) {
        self.fail_recent
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The state column as stored, as any build reads it.
    #[cfg(test)]
    pub(in crate::dashboard) fn stored_state_for_test(&self, id: &str) -> String {
        self.connection()
            .query_row(
                "SELECT state FROM outbound WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// Make every later write of an approved payload fail, for a test of
    /// what a failure inside [`Self::confirm_dispatch`] leaves behind.
    #[cfg(test)]
    pub(in crate::dashboard) fn break_approved_payloads_for_test(&self) {
        self.connection()
            .execute_batch("DROP TABLE approved_payloads")
            .unwrap();
    }

    fn rows(&self, filter: &str, value: &dyn rusqlite::ToSql) -> io::Result<Vec<Row>> {
        Self::rows_in(&self.connection(), filter, [value])
    }

    /// Read rows through the given connection (a plain connection or a
    /// transaction), so a dedupe check can read under the same lock as its
    /// insert. `params` binds the `?n` placeholders in `filter`.
    fn rows_in<P: rusqlite::Params>(
        connection: &Connection,
        filter: &str,
        params: P,
    ) -> io::Result<Vec<Row>> {
        let (rows, undecodable) = Self::rows_checked_in(connection, filter, params)?;
        for row in &undecodable {
            tracing::warn!(row = %row.id, engagement = %row.engagement_id, "an outbound row's payload does not decode; it is left out of this read");
        }
        Ok(rows)
    }

    /// [`Self::rows_in`], with every row whose payload does not decode
    /// reported (its id and engagement, read from their own columns) instead
    /// of only left out: what the approval sweep reads, so such a row holds
    /// its engagement rather than vanishing from the read.
    fn rows_checked_in<P: rusqlite::Params>(
        connection: &Connection,
        filter: &str,
        params: P,
    ) -> io::Result<(Vec<Row>, Vec<Undecodable>)> {
        let mut statement = connection
            .prepare(&format!(
                "SELECT id, engagement_id, participant_id, participant_name, proposer, \
                 workspace_id, work_id, payload, state, approval_request_id, request_id, note, \
                 created_at, updated_at, dispatch_id, approval_reason, card_body \
                 FROM outbound WHERE {filter} ORDER BY created_at, id"
            ))
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map(params, |row| {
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
                            answers_seq: 0,
                        },
                        state: State::parse(
                            &row.get::<_, String>(8)?,
                            row.get::<_, Option<String>>(11)?.as_deref(),
                        ),
                        approval_request_id: row.get(9)?,
                        request_id: row.get(10)?,
                        note: row.get(11)?,
                        created_at: row.get(12)?,
                        updated_at: row.get(13)?,
                        dispatch_id: row.get(14)?,
                        approval_reason: row.get(15)?,
                        card_body: row.get(16)?,
                    },
                    row.get::<_, String>(7)?,
                ))
            })
            .map_err(io::Error::other)?;
        let mut out = Vec::new();
        let mut undecodable = Vec::new();
        for row in rows {
            let (mut row, payload) = row.map_err(io::Error::other)?;
            let Ok(payload) = serde_json::from_str(&payload) else {
                undecodable.push(Undecodable {
                    id: row.id,
                    engagement_id: row.engagement_id,
                });
                continue;
            };
            row.payload = payload;
            out.push(row);
        }
        Ok((out, undecodable))
    }

    /// [`Self::in_state`] for the approval sweep: the rows whose payload
    /// does not decode are reported, not dropped.
    pub(in crate::dashboard) fn in_state_checked(
        &self,
        state: State,
    ) -> io::Result<(Vec<Row>, Vec<Undecodable>)> {
        #[cfg(test)]
        if self.fail_recent.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("injected read failure"));
        }
        let (rows, undecodable) =
            Self::rows_checked_in(&self.connection(), "state = ?1", [&state.as_str()])?;
        // `Sent` and `Sending` share their stored value: an undecodable row
        // of either is reported for both, which only holds more.
        Ok((
            rows.into_iter().filter(|row| row.state == state).collect(),
            undecodable,
        ))
    }

    /// [`Self::dispatching`] for the approval sweep: the rows whose payload
    /// does not decode are reported, not dropped.
    pub(in crate::dashboard) fn dispatching_checked(
        &self,
    ) -> io::Result<(Vec<Row>, Vec<Undecodable>)> {
        Self::rows_checked_in(
            &self.connection(),
            "state = 'sent' AND note = ?1",
            [&DISPATCHING_NOTE],
        )
    }

    pub(in crate::dashboard) fn get(&self, id: &str) -> io::Result<Option<Row>> {
        Ok(self.rows("id = ?1", &id)?.pop())
    }

    /// The send `id`, for the owner's status read: unlike [`Self::get`], one
    /// on record whose payload does not decode is an
    /// [`io::ErrorKind::InvalidData`] error, not a missing row. An inbound
    /// message shares the table and is no send, readable or not.
    pub(in crate::dashboard) fn send_checked(&self, id: &str) -> io::Result<Option<Row>> {
        let (mut rows, undecodable) =
            Self::rows_checked_in(&self.connection(), "id = ?1 AND kind != 'message'", [id])?;
        if undecodable.is_empty() {
            Ok(rows.pop())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the outbound row's payload does not decode",
            ))
        }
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

    /// The rows in `state` as this build reads it (`Sent` and `Sending`
    /// share their stored value; the note tells them apart).
    pub(in crate::dashboard) fn in_state(&self, state: State) -> io::Result<Vec<Row>> {
        #[cfg(test)]
        if self.fail_recent.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("injected read failure"));
        }
        Ok(self
            .rows("state = ?1", &state.as_str())?
            .into_iter()
            .filter(|row| row.state == state)
            .collect())
    }

    /// The existing proposal for `(participant_id, dispatch_id)`, if any — the
    /// same key `insert_deduped` dedupes on. A caller checks this BEFORE any
    /// cost (e.g. a card-size check) so a retry carrying a known dispatch id
    /// returns the existing row's receipt instead of being refused afresh.
    pub(in crate::dashboard) fn by_dispatch(
        &self,
        participant_id: &str,
        dispatch_id: &str,
    ) -> io::Result<Option<Row>> {
        Ok(Self::rows_in(
            &self.connection(),
            "participant_id = ?1 AND dispatch_id = ?2",
            rusqlite::params![participant_id, dispatch_id],
        )?
        .pop())
    }

    /// Every row newer than `since` (unix seconds), for the owner's view.
    pub(in crate::dashboard) fn recent(&self, since: i64) -> io::Result<Vec<Row>> {
        #[cfg(test)]
        if self.fail_recent.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("injected read failure"));
        }
        self.rows("updated_at >= ?1", &since)
    }

    /// Every row newer than `since`, and every older row that may still be
    /// open: awaiting the owner, an inbound message, or sent (an engagement
    /// can outlive any window, so what is open never drops out of a view or
    /// a count by age). The caller tells an old sent row's request closed.
    pub(in crate::dashboard) fn live(&self, since: i64) -> io::Result<Vec<Row>> {
        #[cfg(test)]
        if self.fail_recent.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("injected read failure"));
        }
        self.rows(
            "updated_at >= ?1 OR state IN ('awaiting_approval', 'inbound', 'sent')",
            &since,
        )
    }

    /// Whether this engagement has sent anything yet: its first send always
    /// needs the owner.
    /// Only a confirmed send counts: a row still [`State::Sending`] is not one.
    pub(in crate::dashboard) fn has_sent(&self, engagement_id: &str) -> io::Result<bool> {
        self.connection()
            .query_row(
                "SELECT COUNT(*) FROM outbound WHERE engagement_id = ?1 AND state = 'sent' \
                 AND note IS NOT ?2 AND kind IN ('assignment', 'answer')",
                params![engagement_id, DISPATCHING_NOTE],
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
        fix_set_once(&transaction, engagement_id, keys, at)?;
        transaction.commit().map_err(io::Error::other)
    }

    /// Record that the owner approved exactly this payload (its canonical hash)
    /// on this engagement, so a later send of an identical payload goes without
    /// asking again while any change to the objective, criteria, brief, basis
    /// or inputs is a fresh approval.
    pub(in crate::dashboard) fn approve_payload(
        &self,
        engagement_id: &str,
        payload_hash: &str,
        at: i64,
    ) -> io::Result<()> {
        self.connection()
            .execute(
                "INSERT OR IGNORE INTO approved_payloads (engagement_id, payload_hash, created_at) \
                 VALUES (?1, ?2, ?3)",
                params![engagement_id, payload_hash, at],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// Whether this exact payload hash was approved on this engagement before.
    /// One that ever went out without asking counts only with the
    /// owner's own approval of it on record ([`Self::unseen_hashes`]).
    pub(in crate::dashboard) fn payload_approved(
        &self,
        engagement_id: &str,
        payload_hash: &str,
    ) -> io::Result<bool> {
        if self.unseen_hashes(engagement_id)?.contains(payload_hash) {
            return Ok(false);
        }
        self.connection()
            .query_row(
                "SELECT COUNT(*) FROM approved_payloads WHERE engagement_id = ?1 \
                 AND payload_hash = ?2",
                params![engagement_id, payload_hash],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .map_err(io::Error::other)
    }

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

    /// The relay record row `row_id` wrote, if it was the row that recorded
    /// its answer (the send paths look a record up by its mailbox answer
    /// identity instead, [`Self::relayed_answer_to`]).
    #[cfg(test)]
    pub(in crate::dashboard) fn relayed(&self, row_id: &str) -> io::Result<Option<RelayedAnswer>> {
        self.connection()
            .query_row(
                "SELECT sequence, body, answers_seq FROM relayed WHERE row_id = ?1",
                params![row_id],
                relayed_answer,
            )
            .optional()
            .map_err(io::Error::other)
    }

    /// The relay record of the answer to question `answers_seq` on
    /// `request_id` (the mailbox answer identity), whichever row recorded it.
    pub(in crate::dashboard) fn relayed_answer_to(
        &self,
        request_id: &str,
        answers_seq: u64,
    ) -> io::Result<Option<RelayedAnswer>> {
        let answers_seq = i64::try_from(answers_seq).unwrap_or(i64::MAX);
        self.connection()
            .query_row(
                &format!(
                    "SELECT r.sequence, r.body, {EFFECTIVE_ANSWERS_SEQ} FROM relayed r \
                     LEFT JOIN outbound o ON o.id = r.row_id \
                     WHERE r.request_id = ?1 AND {EFFECTIVE_ANSWERS_SEQ} = ?2 \
                     ORDER BY r.rowid LIMIT 1"
                ),
                params![request_id, answers_seq],
                relayed_answer,
            )
            .optional()
            .map_err(io::Error::other)
    }

    /// Record that an approved answer `row_id` was relayed onto `request_id`,
    /// answering question `answers_seq`. C stores the approved body itself
    /// (so the external projection serves the exact approved text without
    /// searching mailbox history) and the answer's own update `sequence`
    /// when the mailbox could name it — `None` when it could not (e.g. the
    /// answer aged out of history before this recorded): the answer still
    /// counts as delivered, never re-sent. One record per mailbox answer
    /// identity `(request_id, answers_seq)`: another row's identical answer
    /// (proposals carry no dedupe key) adds none, checked in the same
    /// transaction and held by a unique index.
    pub(in crate::dashboard) fn set_relayed(
        &self,
        row_id: &str,
        request_id: &str,
        answers_seq: u64,
        sequence: Option<u64>,
        body: &str,
        announce: bool,
    ) -> io::Result<()> {
        let sequence = sequence.map(|s| i64::try_from(s).unwrap_or(i64::MAX));
        let answers_seq = i64::try_from(answers_seq).unwrap_or(i64::MAX);
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(io::Error::other)?;
        let known = transaction
            .query_row(
                &format!(
                    "SELECT 1 FROM relayed r LEFT JOIN outbound o ON o.id = r.row_id \
                     WHERE r.request_id = ?1 AND {EFFECTIVE_ANSWERS_SEQ} = ?2 LIMIT 1"
                ),
                params![request_id, answers_seq],
                |_| Ok(()),
            )
            .optional()
            .map_err(io::Error::other)?
            .is_some();
        if !known {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO relayed \
                     (row_id, request_id, sequence, body, answers_seq, announce_pending) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![row_id, request_id, sequence, body, answers_seq, announce],
                )
                .map_err(io::Error::other)?;
        }
        transaction.commit().map_err(io::Error::other)
    }

    /// Restored answers whose announcement is still owed: each record's row
    /// id, request and the row's engagement and participant (the endpoint
    /// the announcement goes to).
    pub(in crate::dashboard) fn pending_announcements(
        &self,
    ) -> io::Result<Vec<PendingAnnouncement>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(
                "SELECT r.row_id, r.request_id, o.engagement_id, o.participant_id \
                 FROM relayed r JOIN outbound o ON o.id = r.row_id \
                 WHERE r.announce_pending != 0 ORDER BY r.rowid",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok(PendingAnnouncement {
                    row: row.get(0)?,
                    request: row.get(1)?,
                    engagement: row.get(2)?,
                    participant: row.get(3)?,
                })
            })
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other);
        rows
    }

    /// The announcement of `row_id`'s record was published (or is no longer
    /// owed to anyone).
    pub(in crate::dashboard) fn clear_announcement(&self, row_id: &str) -> io::Result<()> {
        self.connection()
            .execute(
                "UPDATE relayed SET announce_pending = 0 WHERE row_id = ?1",
                params![row_id],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// The approved answers C relayed onto `request_id`, each with its mailbox
    /// `sequence` (when one was named) and the exact approved `body`. The
    /// external projection serves these as the only requester text — the body
    /// comes from C's own record, never from reading back mailbox history.
    pub(in crate::dashboard) fn relayed_answers(
        &self,
        request_id: &str,
    ) -> io::Result<Vec<RelayedAnswer>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(&format!(
                "SELECT r.sequence, r.body, {EFFECTIVE_ANSWERS_SEQ} FROM relayed r \
                 LEFT JOIN outbound o ON o.id = r.row_id \
                 WHERE r.request_id = ?1 ORDER BY r.sequence IS NULL, r.sequence, r.rowid"
            ))
            .map_err(io::Error::other)?;
        let rows: Vec<RelayedAnswer> = statement
            .query_map(params![request_id], relayed_answer)
            .map_err(io::Error::other)?
            .filter_map(Result::ok)
            .collect();
        // One answer per mailbox answer identity, even for duplicates
        // recorded before the identity was kept (the first, preferring one
        // with a mailbox sequence, stands for it).
        let mut seen = std::collections::HashSet::new();
        Ok(rows
            .into_iter()
            .filter(|answer| answer.answers_seq.is_none_or(|seq| seen.insert(seq)))
            .collect())
    }

    /// The rows waiting on an approval card, by their ids alone: no payload
    /// is read or decoded.
    pub(in crate::dashboard) fn awaiting_cards(&self) -> io::Result<Vec<AwaitingCard>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(
                "SELECT id, engagement_id, participant_id, workspace_id, work_id, \
                 approval_request_id FROM outbound \
                 WHERE state = 'awaiting_approval' AND approval_request_id IS NOT NULL",
            )
            .map_err(io::Error::other)?;
        let cards = statement
            .query_map([], |row| {
                Ok(AwaitingCard {
                    row_id: row.get(0)?,
                    engagement_id: row.get(1)?,
                    participant_id: row.get(2)?,
                    workspace_id: row.get(3)?,
                    work_id: row.get(4)?,
                    approval_request: row.get(5)?,
                })
            })
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other);
        cards
    }

    /// Whether [`Self::claim_reminder`] could still take this warning at `now`.
    pub(in crate::dashboard) fn reminder_open(
        &self,
        reminder: &Reminder,
        now: i64,
    ) -> io::Result<bool> {
        self.connection()
            .query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM expiry_reminders \
                 WHERE row_id = ?1 AND expires_at = ?2 AND stage = ?3 \
                 AND (retry_at IS NULL OR retry_at > ?4 OR attempts >= ?5))",
                params![
                    reminder.row_id,
                    reminder.expires_at,
                    reminder.stage,
                    now,
                    REMINDER_ATTEMPTS
                ],
                |row| row.get(0),
            )
            .map_err(io::Error::other)
    }

    /// Write this warning's receipt, before it is posted. `false` when it was
    /// already given, its retry is not due, its attempts are used up, or the
    /// row no longer waits. Receipts a day past their deadline go.
    pub(in crate::dashboard) fn claim_reminder(
        &self,
        reminder: &Reminder,
        now: i64,
    ) -> io::Result<bool> {
        let connection = self.connection();
        connection
            .execute(
                "DELETE FROM expiry_reminders WHERE expires_at < ?1",
                params![now.saturating_sub(24 * 60 * 60)],
            )
            .map_err(io::Error::other)?;
        connection
            .execute(
                "INSERT INTO expiry_reminders (row_id, expires_at, stage, attempts, retry_at) \
                 SELECT ?1, ?2, ?3, 1, NULL WHERE EXISTS \
                   (SELECT 1 FROM outbound WHERE id = ?1 AND state = 'awaiting_approval') \
                 ON CONFLICT(row_id, expires_at, stage) DO UPDATE \
                   SET attempts = attempts + 1, retry_at = NULL \
                   WHERE retry_at <= ?4 AND attempts < ?5",
                params![
                    reminder.row_id,
                    reminder.expires_at,
                    reminder.stage,
                    now,
                    REMINDER_ATTEMPTS
                ],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// A claimed warning was not posted: allow it again, later each time.
    pub(in crate::dashboard) fn retry_reminder(
        &self,
        reminder: &Reminder,
        now: i64,
    ) -> io::Result<()> {
        self.connection()
            .execute(
                "UPDATE expiry_reminders SET retry_at = ?4 + (60 << (2 * (attempts - 1))) \
                 WHERE row_id = ?1 AND expires_at = ?2 AND stage = ?3",
                params![reminder.row_id, reminder.expires_at, reminder.stage, now],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

/// A row waiting on its approval card, without what it would send.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct AwaitingCard {
    pub row_id: String,
    pub engagement_id: String,
    pub participant_id: String,
    pub workspace_id: String,
    pub work_id: String,
    /// The approval card's mailbox request id.
    pub approval_request: String,
}

/// One expiry warning: a row, the deadline it is about, and how many seconds
/// before it the warning belongs to.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct Reminder {
    pub row_id: String,
    pub expires_at: i64,
    pub stage: i64,
}

/// Whether an engagement's fixed input set exists: marked as set (even
/// empty), or, for one a released build fixed (it keeps no mark), holding
/// any key. An empty set a released build fixed reads as not set yet.
fn fixed_set_exists(connection: &Connection, engagement_id: &str) -> io::Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM fixed_inputs_set WHERE engagement_id = ?1) \
             OR EXISTS(SELECT 1 FROM fixed_inputs WHERE engagement_id = ?1)",
            params![engagement_id],
            |row| row.get(0),
        )
        .map_err(io::Error::other)
}

/// Fix an engagement's input set to `keys` (possibly none) and mark it set,
/// unless one exists: a set is never widened.
fn fix_set_once(
    connection: &Connection,
    engagement_id: &str,
    keys: &[String],
    at: i64,
) -> io::Result<()> {
    if fixed_set_exists(connection, engagement_id)? {
        return Ok(());
    }
    for key in keys {
        connection
            .execute(
                "INSERT OR IGNORE INTO fixed_inputs (engagement_id, input_key, created_at) \
                 VALUES (?1, ?2, ?3)",
                params![engagement_id, key, at],
            )
            .map_err(io::Error::other)?;
    }
    connection
        .execute(
            "INSERT OR IGNORE INTO fixed_inputs_set (engagement_id, created_at) VALUES (?1, ?2)",
            params![engagement_id, at],
        )
        .map(|_| ())
        .map_err(io::Error::other)
}

/// An outbound row whose payload does not decode: its id and engagement
/// (empty for an unbound row), read from their own columns.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct Undecodable {
    pub id: String,
    pub engagement_id: String,
}

/// One relay record from `sequence, body, answers_seq` columns.
fn relayed_answer(row: &rusqlite::Row<'_>) -> rusqlite::Result<RelayedAnswer> {
    Ok(RelayedAnswer {
        sequence: row
            .get::<_, Option<i64>>(0)?
            .and_then(|s| u64::try_from(s).ok()),
        // A record without its body is a damaged record, not an empty
        // answer: reading it as "" would take any answer for a conflict.
        body: row.get::<_, Option<String>>(1)?.ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                1,
                rusqlite::types::Type::Null,
                "a relay record without its body".into(),
            )
        })?,
        answers_seq: row
            .get::<_, Option<i64>>(2)?
            .and_then(|s| u64::try_from(s).ok()),
    })
}

/// Give the relay records the mailbox answer identity, `answers_seq` (with
/// `request_id`, the key the mailbox dedupes an owner answer on), as an
/// additive change within this schema version: a released build reads and
/// writes the table by named columns, so it keeps working beside the new
/// column (its records leave it empty), and the rows it wrote are kept. Each
/// record without one takes its row's `answers_seq`; a record that would
/// repeat an identity another already has keeps it empty and is matched by
/// its row's payload ([`EFFECTIVE_ANSWERS_SEQ`]), so a duplicate written
/// before is still recognised.
fn add_relayed_identity(connection: &Connection) -> io::Result<()> {
    let has_column = connection
        .prepare("SELECT 1 FROM pragma_table_info('relayed') WHERE name = 'answers_seq'")
        .and_then(|mut statement| statement.exists([]))
        .map_err(io::Error::other)?;
    let alter = if has_column {
        ""
    } else {
        "ALTER TABLE relayed ADD COLUMN answers_seq INTEGER;"
    };
    // A restored answer's announcement still owed to its participant
    // (written with the record, cleared once published), additive too.
    let has_announce = connection
        .prepare("SELECT 1 FROM pragma_table_info('relayed') WHERE name = 'announce_pending'")
        .and_then(|mut statement| statement.exists([]))
        .map_err(io::Error::other)?;
    let announce = if has_announce {
        ""
    } else {
        "ALTER TABLE relayed ADD COLUMN announce_pending INTEGER NOT NULL DEFAULT 0;"
    };
    connection
        .execute_batch(&format!(
            "BEGIN; {alter} {announce} \
             CREATE UNIQUE INDEX IF NOT EXISTS relayed_answer \
               ON relayed(request_id, answers_seq) WHERE answers_seq IS NOT NULL; \
             UPDATE OR IGNORE relayed SET answers_seq = (SELECT \
               CASE WHEN json_valid(o.payload) THEN json_extract(o.payload, '$.answers_seq') END \
               FROM outbound o WHERE o.id = relayed.row_id) WHERE answers_seq IS NULL; \
             COMMIT;"
        ))
        .map_err(io::Error::other)
}

/// A relay record's answer identity: its own `answers_seq`, or for one
/// written without it (a released build's, or a duplicate kept empty) its
/// row's payload. Over `relayed r LEFT JOIN outbound o ON o.id = r.row_id`.
const EFFECTIVE_ANSWERS_SEQ: &str = "COALESCE(r.answers_seq, CASE WHEN json_valid(o.payload) \
     THEN json_extract(o.payload, '$.answers_seq') END)";

/// A restored answer's announcement still owed to its participant: the
/// record's row id, its request, and the row's engagement and participant.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct PendingAnnouncement {
    pub row: String,
    pub request: String,
    pub engagement: String,
    pub participant: String,
}

/// One approved answer C relayed onto an external request: its mailbox update
/// `sequence` when the mailbox named one (`None` when it could not), and the
/// exact approved `body` C recorded.
#[derive(Debug, Clone)]
pub(in crate::dashboard) struct RelayedAnswer {
    pub sequence: Option<u64>,
    pub body: String,
    /// The question it answers (the mailbox answer identity with the
    /// request), when known.
    pub answers_seq: Option<u64>,
}
