//! The owner's text allowance: approving an engagement's first send, the
//! owner may let up to N later text-only assignments on that engagement go
//! out without another card (`docs/EXTERNAL.md`).
//!
//! Two tables, created beside the others within the same schema version (a
//! released build neither reads nor writes them, so after a rollback it asks
//! about every send, as before):
//!
//! - `text_allowance`: the owner's choice, keyed by the approved row, written
//!   before that row is sent. It becomes the engagement's allowance (its
//!   `engagement_id` is set, at most one per engagement) only in the
//!   transaction that confirms that row as the engagement's first send.
//! - `text_allowance_uses`: one line per row that went out under it, written
//!   in the transaction that inserts the row. The row is charged once
//!   whatever happens to it afterwards (a retry, a crash, the recovery
//!   sweep), and no unit is given back if the send is refused later.
use super::{Row, Store, DISPATCHING_NOTE};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    io,
};

/// The most text-only sends one allowance may cover: enough for a long
/// conversation, and with a payload of at most 12 KiB each, a bound of
/// 300 KiB on what can leave before the owner sees it.
pub(in crate::dashboard) const MAX_TEXT_ALLOWANCE: u32 = 25;
/// What the approval card suggests.
pub(in crate::dashboard) const TEXT_ALLOWANCE_PRESET: u32 = 10;

pub(super) const SCHEMA: &str = "\
    CREATE TABLE IF NOT EXISTS text_allowance (row_id TEXT PRIMARY KEY, \
      engagement_id TEXT UNIQUE, granted INTEGER NOT NULL, \
      created_at INTEGER NOT NULL, ended_at INTEGER); \
    CREATE TABLE IF NOT EXISTS text_allowance_uses (row_id TEXT PRIMARY KEY, \
      engagement_id TEXT NOT NULL, ordinal INTEGER NOT NULL, \
      created_at INTEGER NOT NULL, UNIQUE (engagement_id, ordinal));";
pub(super) const DROP_ALL: &str = "DROP TABLE IF EXISTS text_allowance; \
    DROP TABLE IF EXISTS text_allowance_uses;";

/// The note on a charged row refused because its allowance ended first.
pub(in crate::dashboard) const ENDED_NOTE: &str =
    "the owner ended the text allowance before this was sent; send it again to ask the owner";

/// The send a row was charged as: `remaining` units were left after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(in crate::dashboard) struct AllowanceUse {
    pub granted: u32,
    pub remaining: u32,
}

/// An engagement's allowance now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(in crate::dashboard) struct Allowance {
    pub granted: u32,
    /// Zero once ended.
    pub remaining: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
}

fn units(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(0).min(MAX_TEXT_ALLOWANCE)
}

/// No confirmed send on the engagement other than `except`.
const NOTHING_SENT: &str = "NOT EXISTS (SELECT 1 FROM outbound s \
     WHERE s.engagement_id = :engagement AND s.id != :except AND s.state = 'sent' \
     AND s.note IS NOT :dispatching AND s.kind IN ('assignment', 'answer'))";

/// Make the owner's choice on `row_id` the engagement's allowance, when that
/// row was the engagement's first send. Run in the transaction confirming it.
pub(super) fn activate(
    connection: &Connection,
    row_id: &str,
    engagement_id: &str,
) -> io::Result<()> {
    connection
        .execute(
            &format!(
                "UPDATE OR IGNORE text_allowance SET engagement_id = :engagement \
                 WHERE row_id = :except AND engagement_id IS NULL AND {NOTHING_SENT}"
            ),
            rusqlite::named_params! {
                ":engagement": engagement_id,
                ":except": row_id,
                ":dispatching": DISPATCHING_NOTE,
            },
        )
        .map(|_| ())
        .map_err(io::Error::other)
}

impl Store {
    /// The recipient of the waiting card `approval_request_id`, when
    /// approving it may carry a text allowance: an assignment that would be
    /// its engagement's first send (or that opens the engagement).
    pub(in crate::dashboard) fn allowance_offer(
        &self,
        approval_request_id: &str,
    ) -> io::Result<Option<String>> {
        let connection = self.connection();
        let row: Option<(String, String, String)> = connection
            .query_row(
                "SELECT id, engagement_id, participant_name FROM outbound \
                 WHERE approval_request_id = ?1 AND state = 'awaiting_approval' \
                 AND kind = 'assignment' AND card_body IS NOT NULL",
                params![approval_request_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
        let Some((id, engagement_id, name)) = row else {
            return Ok(None);
        };
        // An unbound row always opens an engagement of its own.
        if engagement_id.is_empty() {
            return Ok(Some(name));
        }
        let first: bool = connection
            .query_row(
                &format!(
                    "SELECT {NOTHING_SENT} AND NOT EXISTS (SELECT 1 FROM text_allowance \
                     WHERE engagement_id = :engagement)"
                ),
                rusqlite::named_params! {
                    ":engagement": engagement_id,
                    ":except": id,
                    ":dispatching": DISPATCHING_NOTE,
                },
                |row| row.get(0),
            )
            .map_err(io::Error::other)?;
        Ok(first.then_some(name))
    }

    /// Record what the owner chose when approving `row_id`, before the row is
    /// sent: whichever pass confirms the send then finds it. Idempotent.
    pub(in crate::dashboard) fn choose_allowance(
        &self,
        row_id: &str,
        granted: u32,
        at: i64,
    ) -> io::Result<()> {
        self.connection()
            .execute(
                "INSERT OR IGNORE INTO text_allowance (row_id, granted, created_at) \
                 VALUES (?1, ?2, ?3)",
                params![row_id, granted.min(MAX_TEXT_ALLOWANCE), at],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// Insert `row` as a direct send charged to its engagement's allowance,
    /// both in one transaction. `None`, with nothing written, when there is no
    /// allowance, it ended, or it is used up: the caller asks the owner. A
    /// proposal already on record for the row's dispatch id is returned as it
    /// is, uncharged (see [`Store::insert_deduped`]).
    pub(in crate::dashboard) fn insert_charged(
        &self,
        row: &Row,
    ) -> io::Result<Option<(Row, bool)>> {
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
                return Ok(Some((existing, false)));
            }
        }
        let granted: Option<i64> = transaction
            .query_row(
                "SELECT granted FROM text_allowance \
                 WHERE engagement_id = ?1 AND ended_at IS NULL",
                params![row.engagement_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(io::Error::other)?;
        let Some(granted) = granted.map(units) else {
            return Ok(None);
        };
        let used: i64 = transaction
            .query_row(
                "SELECT COALESCE(MAX(ordinal), 0) FROM text_allowance_uses \
                 WHERE engagement_id = ?1",
                params![row.engagement_id],
                |row| row.get(0),
            )
            .map_err(io::Error::other)?;
        if used >= i64::from(granted) {
            return Ok(None);
        }
        Self::insert_in(&transaction, row)?;
        transaction
            .execute(
                "INSERT INTO text_allowance_uses (row_id, engagement_id, ordinal, created_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![row.id, row.engagement_id, used + 1, row.created_at],
            )
            .map_err(io::Error::other)?;
        transaction.commit().map_err(io::Error::other)?;
        Ok(Some((row.clone(), true)))
    }

    /// End an engagement's allowance now. Its charged sends not on their way
    /// yet are refused in the same transaction (one marked on its way is
    /// refused when it is next retried, [`Self::allowance_ended`]). `false`
    /// when there is no allowance to end. The caller holds the send lock.
    pub(in crate::dashboard) fn end_allowance(
        &self,
        engagement_id: &str,
        at: i64,
    ) -> io::Result<bool> {
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(io::Error::other)?;
        let ended = transaction
            .execute(
                "UPDATE text_allowance SET ended_at = ?2 \
                 WHERE engagement_id = ?1 AND ended_at IS NULL",
                params![engagement_id, at],
            )
            .map_err(io::Error::other)?;
        if ended == 0 {
            return Ok(false);
        }
        transaction
            .execute(
                "UPDATE outbound SET state = 'refused', note = ?2, updated_at = ?3 \
                 WHERE state = 'awaiting_approval' AND id IN \
                 (SELECT row_id FROM text_allowance_uses WHERE engagement_id = ?1)",
                params![engagement_id, ENDED_NOTE, at],
            )
            .map_err(io::Error::other)?;
        transaction.commit().map_err(io::Error::other)?;
        Ok(true)
    }

    /// Whether `row_id` was charged to an allowance that is over (or that is
    /// not on record any more).
    pub(in crate::dashboard) fn allowance_ended(&self, row_id: &str) -> io::Result<bool> {
        self.connection()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM text_allowance_uses u \
                 WHERE u.row_id = ?1 AND NOT EXISTS (SELECT 1 FROM text_allowance a \
                   WHERE a.engagement_id = u.engagement_id AND a.ended_at IS NULL))",
                params![row_id],
                |row| row.get(0),
            )
            .map_err(io::Error::other)
    }

    /// What `row_id`'s approval granted, once it is in force.
    pub(in crate::dashboard) fn allowance_granted_by(
        &self,
        row_id: &str,
    ) -> io::Result<Option<u32>> {
        self.connection()
            .query_row(
                "SELECT granted FROM text_allowance \
                 WHERE row_id = ?1 AND engagement_id IS NOT NULL",
                params![row_id],
                |row| row.get(0),
            )
            .optional()
            .map(|granted| granted.map(units))
            .map_err(io::Error::other)
    }

    /// Every row that went out (or is going out) under an allowance.
    pub(in crate::dashboard) fn allowance_uses(&self) -> io::Result<HashMap<String, AllowanceUse>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(
                "SELECT u.row_id, u.ordinal, COALESCE(a.granted, 0) FROM text_allowance_uses u \
                 LEFT JOIN text_allowance a ON a.engagement_id = u.engagement_id",
            )
            .map_err(io::Error::other)?;
        let uses = statement
            .query_map([], |row| {
                let granted = units(row.get(2)?);
                Ok((
                    row.get(0)?,
                    AllowanceUse {
                        granted,
                        remaining: granted.saturating_sub(units(row.get(1)?)),
                    },
                ))
            })
            .map_err(io::Error::other)?
            .collect::<Result<_, _>>()
            .map_err(io::Error::other);
        uses
    }

    /// Every engagement's allowance, by engagement id.
    pub(in crate::dashboard) fn allowances(&self) -> io::Result<HashMap<String, Allowance>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(
                "SELECT a.engagement_id, a.granted, a.ended_at, \
                 (SELECT COUNT(*) FROM text_allowance_uses u \
                  WHERE u.engagement_id = a.engagement_id) \
                 FROM text_allowance a WHERE a.engagement_id IS NOT NULL",
            )
            .map_err(io::Error::other)?;
        let allowances = statement
            .query_map([], |row| {
                let granted = units(row.get(1)?);
                let ended_at: Option<i64> = row.get(2)?;
                let left = granted.saturating_sub(units(row.get(3)?));
                Ok((
                    row.get(0)?,
                    Allowance {
                        granted,
                        remaining: if ended_at.is_some() { 0 } else { left },
                        ended_at,
                    },
                ))
            })
            .map_err(io::Error::other)?
            .collect::<Result<_, _>>()
            .map_err(io::Error::other);
        allowances
    }

    /// The ids of every charged row: the owner never saw what they hold.
    pub(in crate::dashboard) fn charged_ids(&self) -> io::Result<HashSet<String>> {
        Ok(self.allowance_uses()?.into_keys().collect())
    }

    /// Run `sql` as it is, to damage or inspect a store in a test.
    #[cfg(test)]
    pub(in crate::dashboard) fn execute_for_test(&self, sql: &str) {
        self.connection().execute_batch(sql).unwrap();
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn count_for_test(&self, sql: &str) -> i64 {
        self.connection()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }
}
