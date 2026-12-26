//! The owner's text allowance: approving an engagement's first send, the
//! owner may let up to N later text-only assignments on that engagement go
//! out without another card (`docs/EXTERNAL.md`).
//!
//! The owner's choice is one additive table, `text_allowance`, created beside
//! the others within the same schema version (a released build neither reads
//! nor writes it, so after a rollback it asks about every new text, as
//! before). A choice is keyed by the approved row and written before that row
//! is sent. It becomes the engagement's allowance (its `engagement_id` is
//! set, at most one per engagement) only in the transaction that confirms
//! that row as the engagement's first send. Its `used` count is on the same
//! line, so no part of the store can be lost that gives units back.
//!
//! What went out under it is marked on the outbound row itself
//! ([`CHARGED`]), in the transaction that counts it. The row is charged once
//! whatever happens to it afterwards (a retry, a crash, the recovery sweep),
//! and no unit is given back if the send is refused later.
use super::{Payload, Row, Store, DISPATCHING_NOTE};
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
      used INTEGER NOT NULL DEFAULT 0, \
      created_at INTEGER NOT NULL, ended_at INTEGER);";
pub(super) const DROP_ALL: &str = "DROP TABLE IF EXISTS text_allowance;";

/// Marks a charged outbound row, in `approval_reason` with its number after
/// it. A row that needed the owner has a card and another reason; a released
/// build shows the reason only for a row with a card.
const CHARGED: &str = "text allowance use ";
/// [`CHARGED`] rows, as an SQL condition on `outbound`.
pub(super) const IS_CHARGED: &str =
    "(card_body IS NULL AND approval_reason LIKE 'text allowance use %')";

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
        let used: Option<i64> = transaction
            .query_row(
                "UPDATE text_allowance SET used = used + 1 \
                 WHERE engagement_id = ?1 AND ended_at IS NULL AND used < MIN(granted, ?2) \
                 RETURNING used",
                params![row.engagement_id, MAX_TEXT_ALLOWANCE],
                |row| row.get(0),
            )
            .optional()
            .map_err(io::Error::other)?;
        let Some(used) = used else {
            return Ok(None);
        };
        let mut row = row.clone();
        row.approval_reason = Some(format!("{CHARGED}{used}"));
        row.card_body = None;
        Self::insert_in(&transaction, &row)?;
        transaction.commit().map_err(io::Error::other)?;
        Ok(Some((row, true)))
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
                &format!(
                    "UPDATE outbound SET state = 'refused', note = ?2, updated_at = ?3 \
                     WHERE state = 'awaiting_approval' AND engagement_id = ?1 AND {IS_CHARGED}"
                ),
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
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM outbound o \
                     WHERE o.id = ?1 AND {IS_CHARGED} AND NOT EXISTS \
                     (SELECT 1 FROM text_allowance a \
                      WHERE a.engagement_id = o.engagement_id AND a.ended_at IS NULL))"
                ),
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
            .prepare(&format!(
                "SELECT o.id, o.approval_reason, COALESCE(a.granted, 0) FROM outbound o \
                 LEFT JOIN text_allowance a ON a.engagement_id = o.engagement_id \
                 WHERE {IS_CHARGED}"
            ))
            .map_err(io::Error::other)?;
        let uses = statement
            .query_map([], |row| {
                let granted = units(row.get(2)?);
                let reason: String = row.get(1)?;
                let used = reason
                    .strip_prefix(CHARGED)
                    .and_then(|used| used.parse().ok())
                    .unwrap_or(granted);
                Ok((
                    row.get(0)?,
                    AllowanceUse {
                        granted,
                        remaining: granted.saturating_sub(used),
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
                "SELECT engagement_id, granted, ended_at, used \
                 FROM text_allowance WHERE engagement_id IS NOT NULL",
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

    /// The payload hashes on an engagement that went out under the allowance
    /// and that the owner never approved: no sent row with the same payload
    /// has an approval card. A released build run in between (a rollback) may
    /// have recorded them as approved, and sent them again as such, so for
    /// these neither that record nor an uncharged send counts.
    pub(super) fn unseen_hashes(&self, engagement_id: &str) -> io::Result<HashSet<String>> {
        let connection = self.connection();
        let hashes = |condition: &str| -> io::Result<HashSet<String>> {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT payload FROM outbound WHERE engagement_id = ?1 \
                     AND kind = 'assignment' AND {condition}"
                ))
                .map_err(io::Error::other)?;
            let payloads = statement
                .query_map(params![engagement_id], |row| row.get::<_, String>(0))
                .map_err(io::Error::other)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(io::Error::other)?;
            payloads
                .iter()
                .map(|payload| {
                    serde_json::from_str::<Payload>(payload)
                        .map(|payload| payload.approval_hash())
                        .map_err(io::Error::other)
                })
                .collect()
        };
        let charged = hashes(IS_CHARGED)?;
        if charged.is_empty() {
            return Ok(charged);
        }
        let seen = hashes("state = 'sent' AND approval_request_id IS NOT NULL")?;
        Ok(charged.difference(&seen).cloned().collect())
    }

    /// Whether `row` is an assignment recorded to go out without a card and
    /// uncharged, though the owner never approved its payload
    /// ([`Self::unseen_hashes`]): a released build's repeat that stopped
    /// before the mailbox had it.
    pub(in crate::dashboard) fn unseen_direct(&self, row: &Row) -> io::Result<bool> {
        let charged = row
            .approval_reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with(CHARGED));
        if charged
            || row.card_body.is_some()
            || row.approval_request_id.is_some()
            || !matches!(row.payload, Payload::Assignment { .. })
        {
            return Ok(false);
        }
        Ok(self
            .unseen_hashes(&row.engagement_id)?
            .contains(&row.payload.approval_hash()))
    }

    /// Turn a direct send that is waiting, or marked on its way with nothing
    /// in the mailbox, into one that asks the owner: its card is frozen here,
    /// as [`Store::insert_deduped`] freezes a proposal's.
    pub(in crate::dashboard) fn ask_instead(
        &self,
        row_id: &str,
        reason: &str,
        card_body: &str,
        at: i64,
    ) -> io::Result<bool> {
        self.connection()
            .execute(
                "UPDATE outbound SET state = 'awaiting_approval', note = NULL, \
                 request_id = NULL, approval_reason = ?2, card_body = ?3, updated_at = ?4 \
                 WHERE id = ?1 AND card_body IS NULL AND approval_request_id IS NULL \
                 AND (state = 'awaiting_approval' OR (state = 'sent' AND note = ?5))",
                params![row_id, reason, card_body, at, DISPATCHING_NOTE],
            )
            .map(|changed| changed == 1)
            .map_err(io::Error::other)
    }

    /// Run `sql` as it is, to damage or inspect a store in a test.
    #[cfg(test)]
    pub(in crate::dashboard) fn execute_for_test(&self, sql: &str) {
        self.connection().execute_batch(sql).unwrap();
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn tables_for_test(&self) -> Vec<String> {
        self.connection()
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[cfg(test)]
    pub(in crate::dashboard) fn count_for_test(&self, sql: &str) -> i64 {
        self.connection()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }
}
