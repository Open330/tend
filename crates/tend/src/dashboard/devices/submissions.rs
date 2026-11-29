//! Decision submissions (`decision_submission_v1`): one answer or review
//! decision sent from the web dashboard or a paired device, under a
//! client-chosen key the client reuses for every retry of it.
//!
//! The decision stores already make an identical decision a replay, so a
//! retry never posts a second reply to the asker. This ledger adds what a
//! client on a bad connection needs on top: the answer to *its* submission.
//! A key is reserved (durably) before the decision is applied and settled
//! with the response the person should see; the same key and body again
//! get that response back without touching the stores, and the same key
//! with another body is refused. A key cut off mid-flight (a restart, a
//! Fleet host that did not answer) stays reserved and is applied again on
//! its next retry, which the stores turn into a replay if it had landed.
//!
//! Keys are per actor (a device id, or the web operator's label), so one
//! person's key never answers for another's.
use super::{now_unix, storage::Storage, Devices};
use rusqlite::params;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io;

/// Settled submissions are kept this long (seconds): far longer than any
/// client retries one.
const SETTLED_KEPT: i64 = 7 * 24 * 3600;
/// At most this many kept per actor; the oldest settled ones go first.
const MAX_PER_ACTOR: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dashboard) struct Submission {
    pub actor: String,
    pub key: String,
    pub fingerprint: Vec<u8>,
    /// `<host>/<kind>/<id>`: what it decides.
    pub item: String,
    /// The settled response, `None` while reserved.
    pub settled: Option<(u16, Value)>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Default)]
pub(super) struct Ledger {
    rows: HashMap<(String, String), Submission>,
    /// Reserved and being applied now, in this process.
    in_flight: HashSet<(String, String)>,
}

/// What [`Devices::begin_submission`] gave.
#[derive(Debug)]
pub(in crate::dashboard) enum Begin {
    /// Apply it now; settle or release it after.
    Apply,
    /// Already settled: answer this, change nothing.
    Settled(u16, Value),
    /// The same submission is being applied by another request right now.
    InFlight,
    /// This key was used for a different decision.
    Reused,
}

impl Devices {
    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.submissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Reserve `key` for this decision, or say what it already is.
    pub(in crate::dashboard) fn begin_submission(
        &self,
        actor: &str,
        key: &str,
        fingerprint: &[u8],
        item: &str,
    ) -> io::Result<Begin> {
        let at = now_unix();
        let id = (actor.to_owned(), key.to_owned());
        let mut ledger = self.ledger();
        if let Some(row) = ledger.rows.get(&id) {
            if row.fingerprint != fingerprint || row.item != item {
                return Ok(Begin::Reused);
            }
            if let Some((status, body)) = &row.settled {
                return Ok(Begin::Settled(*status, body.clone()));
            }
            if ledger.in_flight.contains(&id) {
                return Ok(Begin::InFlight);
            }
            // Reserved by a request that did not settle it: apply again.
            ledger.in_flight.insert(id);
            return Ok(Begin::Apply);
        }
        let row = Submission {
            actor: actor.to_owned(),
            key: key.to_owned(),
            fingerprint: fingerprint.to_vec(),
            item: item.to_owned(),
            settled: None,
            created_at: at,
            updated_at: at,
        };
        let pruned = prune(&mut ledger.rows, actor, at);
        if let Some(storage) = self.storage()? {
            storage.forget_submissions(&pruned)?;
            storage.reserve_submission(&row)?;
        }
        ledger.rows.insert(id.clone(), row);
        ledger.in_flight.insert(id);
        Ok(Begin::Apply)
    }

    /// Record the response for this submission: later retries get it back.
    pub(in crate::dashboard) fn settle_submission(
        &self,
        actor: &str,
        key: &str,
        status: u16,
        body: &Value,
    ) {
        let at = now_unix();
        let id = (actor.to_owned(), key.to_owned());
        let mut ledger = self.ledger();
        ledger.in_flight.remove(&id);
        if let Ok(Some(storage)) = self.storage() {
            if let Err(error) = storage.settle_submission(actor, key, status, body, at) {
                // Left reserved in the store: a retry applies it again,
                // which the decision stores make a replay.
                tracing::warn!(%error, "could not record how a decision submission ended");
            }
        }
        if let Some(row) = ledger.rows.get_mut(&id) {
            row.settled = Some((status, body.clone()));
            row.updated_at = at;
        }
    }

    /// Leave it reserved for the next retry (the outcome is not known).
    pub(in crate::dashboard) fn release_submission(&self, actor: &str, key: &str) {
        self.ledger()
            .in_flight
            .remove(&(actor.to_owned(), key.to_owned()));
    }

    /// Whether this actor has a settled, successful submission for `item`
    /// other than `key`: a 409 then is this actor's own earlier answer.
    pub(in crate::dashboard) fn recorded_before(&self, actor: &str, key: &str, item: &str) -> bool {
        self.ledger().rows.values().any(|row| {
            row.actor == actor
                && row.key != key
                && row.item == item
                && row
                    .settled
                    .as_ref()
                    .is_some_and(|(status, _)| *status == 200)
        })
    }

    pub(super) fn load_submissions(&self, rows: Vec<Submission>) {
        let mut ledger = self.ledger();
        for row in rows {
            ledger
                .rows
                .insert((row.actor.clone(), row.key.clone()), row);
        }
    }
}

/// Drop this actor's expired settled rows and, past the cap, its oldest
/// settled ones. Reserved rows are never dropped here. The ids dropped.
fn prune(
    rows: &mut HashMap<(String, String), Submission>,
    actor: &str,
    at: i64,
) -> Vec<(String, String)> {
    let mut gone: Vec<(String, String)> = rows
        .iter()
        .filter(|(_, row)| row.settled.is_some() && at - row.created_at >= SETTLED_KEPT)
        .map(|(id, _)| id.clone())
        .collect();
    let mut mine: Vec<_> = rows
        .iter()
        .filter(|(id, row)| row.actor == actor && row.settled.is_some() && !gone.contains(id))
        .map(|(id, row)| (row.created_at, id.clone()))
        .collect();
    if mine.len() >= MAX_PER_ACTOR {
        mine.sort();
        let excess = mine.len() + 1 - MAX_PER_ACTOR;
        gone.extend(mine.into_iter().take(excess).map(|(_, id)| id));
    }
    for id in &gone {
        rows.remove(id);
    }
    gone
}

impl Storage {
    pub(super) fn submissions(&self) -> io::Result<Vec<Submission>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT actor, key, fingerprint, item, status, response, created_at, updated_at \
                 FROM decision_submissions",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                let status: Option<u16> = row.get(4)?;
                let response: Option<String> = row.get(5)?;
                let settled =
                    status.zip(response.and_then(|text| serde_json::from_str::<Value>(&text).ok()));
                Ok(Submission {
                    actor: row.get(0)?,
                    key: row.get(1)?,
                    fingerprint: row.get(2)?,
                    item: row.get(3)?,
                    settled,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(io::Error::other)?;
        rows.collect::<Result<_, _>>().map_err(io::Error::other)
    }

    fn reserve_submission(&self, row: &Submission) -> io::Result<()> {
        self.connection()?
            .execute(
                "INSERT OR REPLACE INTO decision_submissions \
                 (actor, key, fingerprint, item, status, response, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?6)",
                params![
                    row.actor,
                    row.key,
                    row.fingerprint,
                    row.item,
                    row.created_at,
                    row.updated_at
                ],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    fn settle_submission(
        &self,
        actor: &str,
        key: &str,
        status: u16,
        body: &Value,
        at: i64,
    ) -> io::Result<()> {
        self.connection()?
            .execute(
                "UPDATE decision_submissions SET status = ?3, response = ?4, updated_at = ?5 \
                 WHERE actor = ?1 AND key = ?2",
                params![actor, key, status, body.to_string(), at],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    fn forget_submissions(&self, ids: &[(String, String)]) -> io::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        for (actor, key) in ids {
            tx.execute(
                "DELETE FROM decision_submissions WHERE actor = ?1 AND key = ?2",
                params![actor, key],
            )
            .map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)
    }
}
