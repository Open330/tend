//! The owner's standing text setting: for one participant, for a while and up
//! to a number of times in any 24 hours, a question that is only text may go
//! out without another card (`docs/EXTERNAL.md`).
//!
//! Three additive tables beside the others, within the same schema version (a
//! released build neither reads nor writes them, so after a rollback it asks
//! about every new text, as before):
//!
//! * `standing_text`, the setting. Off is the absence of a line, or one with
//!   `enabled = 0`.
//! * `standing_text_charges`, one line per send that went without asking.
//!   Kept apart from the setting, so changing it, or turning it off and on,
//!   leaves the last 24 hours' count as it is.
//! * `ask_findings`, why the text check sent a proposal to the owner instead
//!   (the kinds only, never the matched text).
//!
//! [`Store::insert_charged`] is the only place a send skips the owner. What
//! went out that way is also marked on the outbound row itself ([`CHARGED`]),
//! in the same transaction. The count takes a send found in either place, so
//! neither losing the charges nor pruning outbound rows gives one back.
use super::super::unread::{Cleared, SignedInOwner};
use super::{Payload, Row, Store, Undecodable, DISPATCHING_NOTE};
use rusqlite::{named_params, params, Connection, OptionalExtension};
use std::{
    collections::{HashMap, HashSet},
    io,
};

/// The longest the setting lasts before the owner has to turn it on again.
pub(in crate::dashboard) const MAX_DAYS: u32 = 30;
/// The most sends in any 24 hours. With a payload of at most 12 KiB each,
/// 300 KiB a day is what can leave before the owner sees it.
pub(in crate::dashboard) const MAX_DAILY: u32 = 25;
const DAY: i64 = 24 * 60 * 60;

pub(super) const SCHEMA: &str = "\
    CREATE TABLE IF NOT EXISTS standing_text (participant_id TEXT PRIMARY KEY, \
      grant_id TEXT NOT NULL, enabled INTEGER NOT NULL, daily_limit INTEGER NOT NULL, \
      expires_at INTEGER NOT NULL, updated_at INTEGER NOT NULL); \
    CREATE TABLE IF NOT EXISTS standing_text_charges (row_id TEXT PRIMARY KEY, \
      participant_id TEXT NOT NULL, grant_id TEXT NOT NULL, charged_at INTEGER NOT NULL); \
    CREATE TABLE IF NOT EXISTS ask_findings (row_id TEXT PRIMARY KEY, \
      findings TEXT NOT NULL);";
/// The charges stay through a version reset: the setting is gone with it, but
/// turning it on again must not start a new count.
pub(super) const DROP_ALL: &str = "DROP TABLE IF EXISTS standing_text; \
    DROP TABLE IF EXISTS ask_findings;";

/// Marks a row sent without asking, in `approval_reason`. A row that needed
/// the owner has a card and another reason; a released build shows the reason
/// only for a row with a card.
const CHARGED: &str = "standing text";
/// [`CHARGED`] rows, as an SQL condition on `outbound`.
const IS_CHARGED: &str = "(card_body IS NULL AND approval_reason IS 'standing text')";

/// Whether a `standing_text` line lets a text go now (`:now`). Anything out of
/// range, set in the future (the clock was moved back) or not a number does
/// not.
const IN_FORCE: &str = "(enabled = 1 AND daily_limit BETWEEN 1 AND 25 \
     AND updated_at <= :now AND expires_at > :now \
     AND expires_at <= updated_at + 30 * 86400)";

/// The participant's (`:participant`) sends without asking after `:since`,
/// those dated in the future included: a clock moved back gives none back.
/// One that is not known to have gone, and still may, holds its place
/// whatever its age, so nothing takes it before it is dated to its delivery
/// ([`date_delivery`]). One that asks the owner or is refused stops holding
/// it in the write that makes it so, and counts for the rest of the 24 hours
/// from when it was charged: an attempt is never given back early.
///
/// The line and the row each do this alone, in case the other is lost. The
/// row has no delivery date, so its last change stands for it: no write moves
/// that back, and [`Store::confirm_dispatch`] makes it with the date. Without
/// the line, a refused row counts from its refusal, which may be too long but
/// is never too short. A row that asks the owner after all is known by its
/// reason (`STANDING_ENDED`, which only a charged row gets).
const USED: &str = "(SELECT COUNT(*) FROM (\
     SELECT row_id FROM standing_text_charges \
       WHERE participant_id = :participant AND charged_at > :since \
     UNION SELECT id FROM outbound WHERE participant_id = :participant \
       AND ((card_body IS NULL AND approval_reason = 'standing text' \
           AND (created_at > :since OR state = 'awaiting_approval' \
             OR (state = 'sent' AND note = 'dispatching') \
             OR (updated_at > :since AND (state = 'sent' OR NOT EXISTS \
               (SELECT 1 FROM standing_text_charges WHERE row_id = outbound.id))))) \
         OR (created_at > :since AND approval_reason = 'you turned off sending text \
without asking, its time ran out, or this text waited a day, before it was sent'))))";

/// What the setting says of a row about to be written to the mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::dashboard) enum Charge {
    /// It was not to go without asking.
    None,
    /// It may, while the clock is before this time.
    Until(i64),
    /// It was to, and may not any more.
    Lapsed,
}

/// Date a charge to its delivery, in the transaction that records the
/// delivery: until then the row holds its place by its state ([`USED`]). `at`
/// is read after the mailbox has it, so it is never too early; a delivery
/// found by recovery is dated to when it was found. Only for a row still on
/// its way without a card, so an approved card is not dated again. A charge
/// whose line was lost gets one.
pub(super) fn date_delivery(connection: &Connection, row_id: &str, at: i64) -> io::Result<()> {
    connection
        .execute(
            &format!(
                "INSERT INTO standing_text_charges (row_id, participant_id, grant_id, charged_at) \
                 SELECT id, participant_id, '', ?2 FROM outbound \
                   WHERE id = ?1 AND {IS_CHARGED} AND state = 'sent' AND note = ?3 \
                 ON CONFLICT(row_id) DO UPDATE SET \
                   charged_at = MAX(charged_at, excluded.charged_at)"
            ),
            params![row_id, at, DISPATCHING_NOTE],
        )
        .map(|_| ())
        .map_err(io::Error::other)
}

/// What to run right after [`SCHEMA`], read before it. A store with some of
/// the tables but not all has lost one, so its count may be partial: every
/// setting is turned off until the owner turns it on again. One with none is
/// a released build's, and has no setting.
pub(super) fn repair(connection: &Connection) -> io::Result<&'static str> {
    let present: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
             AND name IN ('standing_text', 'standing_text_charges', 'ask_findings')",
            [],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    if present == 0 || present == 3 {
        return Ok("");
    }
    tracing::warn!("the outbound store lost a standing text table; every setting is turned off");
    Ok("UPDATE standing_text SET enabled = 0;")
}

/// A participant's setting, as the owner's list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) struct Standing {
    /// On and in force: `false` once it is turned off or past `expires_at`.
    pub enabled: bool,
    pub expires_at: i64,
    pub daily_limit: u32,
    pub used_24h: u32,
}

fn count(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(if value < 0 { 0 } else { u32::MAX })
}

fn standing_in(
    connection: &Connection,
    participant_id: &str,
    at: i64,
) -> io::Result<Option<Standing>> {
    connection
        .query_row(
            &format!(
                "SELECT {IN_FORCE}, expires_at, daily_limit, {USED} FROM standing_text \
                 WHERE participant_id = :participant"
            ),
            named_params! {
                ":participant": participant_id, ":since": at - DAY, ":now": at,
            },
            |row| {
                Ok(Standing {
                    enabled: row.get::<_, i64>(0)? == 1,
                    expires_at: row.get(1)?,
                    daily_limit: count(row.get(2)?),
                    used_24h: count(row.get(3)?),
                })
            },
        )
        .optional()
        .map_err(io::Error::other)
}

impl Store {
    /// The participant's setting, whether or not it is in force.
    pub(in crate::dashboard) fn standing(
        &self,
        participant_id: &str,
        at: i64,
    ) -> io::Result<Option<Standing>> {
        standing_in(&self.connection(), participant_id, at)
    }

    /// Turn the setting on for `days` from now, or change it. Only for the
    /// owner signed in on the dashboard, which is what [`SignedInOwner`]
    /// proves. The last 24 hours' count is untouched.
    pub(in crate::dashboard) fn set_standing(
        &self,
        _owner: &SignedInOwner,
        participant_id: &str,
        days: u32,
        daily_limit: u32,
        at: i64,
    ) -> io::Result<Standing> {
        if !(1..=MAX_DAYS).contains(&days) || !(1..=MAX_DAILY).contains(&daily_limit) {
            return Err(io::Error::other(
                "the standing text setting is out of range",
            ));
        }
        let mut connection = self.connection();
        let transaction = connection.transaction().map_err(io::Error::other)?;
        // A new grant unless one is in force now: a send charged before the
        // setting ended or ran out never goes out under the next one.
        transaction
            .execute(
                &format!(
                    "INSERT INTO standing_text \
                       (participant_id, grant_id, enabled, daily_limit, expires_at, updated_at) \
                     VALUES (:participant, :grant, 1, :limit, :expires, :now) \
                     ON CONFLICT(participant_id) DO UPDATE SET \
                       grant_id = CASE WHEN {IN_FORCE} THEN grant_id ELSE excluded.grant_id END, \
                       enabled = 1, daily_limit = excluded.daily_limit, \
                       expires_at = excluded.expires_at, updated_at = excluded.updated_at"
                ),
                named_params! {
                    ":participant": participant_id,
                    ":grant": uuid::Uuid::new_v4().simple().to_string(),
                    ":limit": daily_limit,
                    ":expires": at + i64::from(days) * DAY,
                    ":now": at,
                },
            )
            .map_err(io::Error::other)?;
        let standing = standing_in(&transaction, participant_id, at)?
            .ok_or_else(|| io::Error::other("the standing text setting was not stored"))?;
        transaction.commit().map_err(io::Error::other)?;
        Ok(standing)
    }

    /// Turn the setting off. The caller holds the send lock, so no charged
    /// send is between its last check and the mailbox. It then makes those
    /// that have not reached it ask ([`Self::charged_unsent`]); one it misses
    /// is caught by [`Self::charge`].
    pub(in crate::dashboard) fn end_standing(
        &self,
        participant_id: &str,
        at: i64,
    ) -> io::Result<()> {
        self.connection()
            .execute(
                "UPDATE standing_text SET enabled = 0, updated_at = ?2 \
                 WHERE participant_id = ?1 AND enabled != 0",
                params![participant_id, at],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// Whether the setting is on and not expired, whatever its count. Only
    /// decides whether the text is worth checking; [`Self::insert_charged`]
    /// decides again.
    pub(in crate::dashboard) fn standing_in_force(
        &self,
        participant_id: &str,
        at: i64,
    ) -> io::Result<bool> {
        self.connection()
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM standing_text \
                     WHERE participant_id = :participant AND {IN_FORCE})"
                ),
                named_params! { ":participant": participant_id, ":now": at },
                |row| row.get(0),
            )
            .map_err(io::Error::other)
    }

    /// Insert `row` as a send that skips the owner, charged to its
    /// participant's setting: the one place that may. In one transaction the
    /// participant and the engagement are live (`live`), the setting is on,
    /// not expired and under its limit, and the row and its charge are
    /// written. `None`, with nothing written, when any of that is not so: the
    /// caller asks the owner. `cleared` is the text check's word on this very
    /// payload. A proposal already on record for the row's dispatch id is
    /// returned as it is, uncharged (see [`Store::insert_deduped`]).
    pub(in crate::dashboard) fn insert_charged(
        &self,
        row: &Row,
        cleared: &Cleared,
        at: i64,
        live: impl FnOnce() -> bool,
    ) -> io::Result<Option<(Row, bool)>> {
        if !row.payload.text_only() || !cleared.covers(&row.payload) {
            return Ok(None);
        }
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
        if !live() {
            return Ok(None);
        }
        let grant: Option<String> = transaction
            .query_row(
                &format!(
                    "SELECT grant_id FROM standing_text WHERE participant_id = :participant \
                     AND {IN_FORCE} AND {USED} < daily_limit"
                ),
                named_params! {
                    ":participant": row.participant_id, ":now": at, ":since": at - DAY,
                },
                |row| row.get(0),
            )
            .optional()
            .map_err(io::Error::other)?;
        let Some(grant) = grant else {
            return Ok(None);
        };
        let mut row = row.clone();
        row.approval_reason = Some(CHARGED.into());
        row.card_body = None;
        row.created_at = at;
        row.updated_at = at;
        Self::insert_in(&transaction, &row)?;
        transaction
            .execute(
                "INSERT INTO standing_text_charges (row_id, participant_id, grant_id, charged_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![row.id, row.participant_id, grant, at],
            )
            .map_err(io::Error::other)?;
        transaction.commit().map_err(io::Error::other)?;
        Ok(Some((row, true)))
    }

    /// Whether `row_id` was to go without asking, and until when it may. It may
    /// not when the setting it was charged to is off, expired, replaced by a
    /// later one or not on record, or 24 hours after it was charged. Asked
    /// right before every write to the mailbox, which is given the time to
    /// refuse a write that comes later. The limit is not asked again: the row
    /// has held its place since it was charged ([`USED`]).
    pub(in crate::dashboard) fn charge(&self, row_id: &str, at: i64) -> io::Result<Charge> {
        let found = self
            .connection()
            .query_row(
                &format!(
                    "SELECT {IS_CHARGED}, (SELECT MIN(s.expires_at, o.created_at + {DAY}, \
                       c.charged_at + {DAY}) \
                       FROM standing_text s \
                       JOIN standing_text_charges c ON c.participant_id = s.participant_id \
                         AND c.grant_id = s.grant_id \
                       WHERE c.row_id = o.id AND s.participant_id = o.participant_id \
                       AND {IN_FORCE}) \
                     FROM outbound o WHERE o.id = :row"
                ),
                named_params! { ":row": row_id, ":now": at },
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
        Ok(match found {
            Some((true, Some(until))) if at < until => Charge::Until(until),
            Some((true, _)) => Charge::Lapsed,
            _ => Charge::None,
        })
    }

    /// [`date_delivery`] by itself, for a write that reached the mailbox just
    /// after the time it was given: it is held there closed, the row is
    /// refused, and the participant may still read it, so it counts.
    pub(in crate::dashboard) fn date_closed_delivery(
        &self,
        row_id: &str,
        at: i64,
    ) -> io::Result<()> {
        date_delivery(&self.connection(), row_id, at)
    }

    /// The participant's rows charged to go without asking and not known to
    /// be in the mailbox, and those whose payload does not decode.
    pub(in crate::dashboard) fn charged_unsent(
        &self,
        participant_id: &str,
    ) -> io::Result<(Vec<Row>, Vec<Undecodable>)> {
        Self::rows_checked_in(
            &self.connection(),
            &format!(
                "participant_id = ?1 AND {IS_CHARGED} \
                 AND (state = 'awaiting_approval' OR (state = 'sent' AND note = ?2))"
            ),
            params![participant_id, DISPATCHING_NOTE],
        )
    }

    /// The rows that went out (or are going out) without asking.
    pub(in crate::dashboard) fn charged_rows(&self) -> io::Result<HashSet<String>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare(&format!("SELECT id FROM outbound WHERE {IS_CHARGED}"))
            .map_err(io::Error::other)?;
        let ids = statement
            .query_map([], |row| row.get(0))
            .map_err(io::Error::other)?
            .collect::<Result<_, _>>()
            .map_err(io::Error::other);
        ids
    }

    /// Record why the text check sent `row_id` to the owner.
    pub(in crate::dashboard) fn set_ask_findings(
        &self,
        row_id: &str,
        findings: &[String],
    ) -> io::Result<()> {
        let findings = serde_json::to_string(findings).map_err(io::Error::other)?;
        self.connection()
            .execute(
                "INSERT OR REPLACE INTO ask_findings (row_id, findings) VALUES (?1, ?2)",
                params![row_id, findings],
            )
            .map(|_| ())
            .map_err(io::Error::other)
    }

    /// Every recorded finding, by outbound row id.
    pub(in crate::dashboard) fn ask_findings(&self) -> io::Result<HashMap<String, Vec<String>>> {
        let connection = self.connection();
        let mut statement = connection
            .prepare("SELECT row_id, findings FROM ask_findings")
            .map_err(io::Error::other)?;
        let lines = statement
            .query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))
            .map_err(io::Error::other)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        lines
            .into_iter()
            .map(|(id, findings)| {
                serde_json::from_str(&findings)
                    .map(|findings| (id, findings))
                    .map_err(io::Error::other)
            })
            .collect()
    }

    /// The payload hashes on an engagement that went out without asking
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
            .is_some_and(|reason| reason == CHARGED);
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
