//! Durable external participants, their engagements, credentials and
//! mutation keys. Owner-only, with its own application id and exclusive
//! lock, in `external.sqlite3` beside the device store — never mixed with
//! it, so an external credential and a device token never share a row, a
//! table or a validator.
use super::tokens::RefreshState;
use super::{Action, Credential, Engagement, InputLevel, Participant, ParticipantKind};
use rusqlite::{params, Connection};
use std::{fs::File, io, path::Path, sync::Mutex, time::Duration};

/// `TEXT` → `MXEX`: refuses to adopt a database written by anything else.
const APPLICATION_ID: i64 = 0x4D58_4558;
/// The one and only schema version. A database is either empty (created here
/// in one transaction) or already at version 1. There is no `ALTER`: a later
/// table (`device_links`) is added with `CREATE TABLE IF NOT EXISTS`, so a
/// version-1 store written before it gains it on the next open.
const SCHEMA_VERSION: i64 = 1;

pub(super) struct Storage {
    connection: Mutex<Connection>,
    lock: File,
    /// Test-only: the number of upcoming durable writes to fail (each one
    /// decrements this), so a test can prove the durable-first, fail-closed
    /// behaviour without a real disk fault.
    #[cfg(test)]
    fail_writes: std::sync::atomic::AtomicU64,
    /// Test-only: fail the **credential delete** step of the next
    /// [`Self::delete_family`] *after* its tombstone has committed, so a test
    /// can prove the tombstone survives a failed cleanup.
    #[cfg(test)]
    fail_family_cleanup: std::sync::atomic::AtomicBool,
    /// Test-only: fail the next [`Self::delete_engagement_mutations`] (the
    /// revoke cleanup), without failing the revoke marker, so a test can prove
    /// the in-memory rows are kept for the sweep / a repeat revoke to retry.
    #[cfg(test)]
    fail_mutation_delete: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl Storage {
    /// Make the next `count` durable writes fail (then succeed). Used by the
    /// durability tests.
    pub(super) fn fail_next_writes(&self, count: u64) {
        self.fail_writes
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Make the next [`Self::delete_family`]'s credential-delete step fail,
    /// *after* its tombstone has committed. Proves the tombstone survives a
    /// failed cleanup.
    pub(super) fn fail_next_family_cleanup(&self) {
        self.fail_family_cleanup
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Make the next [`Self::delete_engagement_mutations`] (revoke cleanup)
    /// fail, without touching the revoke marker.
    pub(super) fn fail_next_mutation_delete(&self) {
        self.fail_mutation_delete
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// If a failure is pending, consume one and return an error.
    fn injected_failure(&self) -> io::Result<()> {
        use std::sync::atomic::Ordering;
        if self
            .fail_writes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(io::Error::other("injected external store write failure"));
        }
        Ok(())
    }
}

/// Everything loaded from the store at open.
pub(super) struct Loaded {
    pub participants: Vec<Participant>,
    pub engagements: Vec<Engagement>,
    pub credentials: Vec<Credential>,
    pub mutations: Vec<super::MutationRow>,
}

fn validate_database(connection: &Connection) -> io::Result<()> {
    let application: i64 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(io::Error::other)?;
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(io::Error::other)?;
    let tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table'",
            [],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    if (application == 0 && tables != 0)
        || (application != 0 && (application != APPLICATION_ID || version != SCHEMA_VERSION))
    {
        return Err(io::Error::other(
            "not a supported tend external participant database",
        ));
    }
    Ok(())
}

impl Storage {
    /// Open (creating if needed) the store and load everything. An exclusive
    /// lease on a sibling lock file keeps a second daemon out.
    pub(super) fn open(path: &Path) -> io::Result<(Self, Loaded)> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            crate::dashboard::sharing::private_dir(parent)?;
        }
        let private_file = crate::dashboard::sharing::private_file;
        let lock = private_file(&path.with_extension("lock")).map_err(|error| {
            io::Error::other(format!("cannot open external storage lock: {error}"))
        })?;
        lock.try_lock()
            .map_err(|error| io::Error::other(format!("cannot lock external storage: {error}")))?;
        private_file(path)?;
        let mut connection = Connection::open(path).map_err(io::Error::other)?;
        validate_database(&connection)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(io::Error::other)?;
        // Create the application id, every table and the schema version in one
        // transaction. There is no migration path (this store has never
        // shipped): an interrupted first initialization leaves the database
        // empty — not a half-made one with the application id stamped but no
        // version — so the next open creates it cleanly instead of rejecting it.
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute_batch(
            "PRAGMA application_id=0x4D584558; PRAGMA user_version=1; \
                 CREATE TABLE IF NOT EXISTS participants (id TEXT PRIMARY KEY, \
                 name TEXT NOT NULL, kind TEXT NOT NULL, client TEXT, \
                 created_at INTEGER NOT NULL, revoked_at INTEGER); \
                 CREATE TABLE IF NOT EXISTS engagements (id TEXT PRIMARY KEY, \
                 participant_id TEXT NOT NULL, host_node TEXT NOT NULL, \
                 workspace_id TEXT NOT NULL, work_id TEXT NOT NULL, \
                 expires_at INTEGER NOT NULL, actions TEXT NOT NULL, \
                 input_level TEXT NOT NULL, max_concurrent INTEGER NOT NULL, \
                 storage_bytes INTEGER NOT NULL, created_by TEXT NOT NULL, \
                 revoked_at INTEGER); \
                 CREATE TABLE IF NOT EXISTS credentials (token_hash BLOB PRIMARY KEY, \
                 participant_id TEXT NOT NULL, client TEXT NOT NULL, \
                 refresh_hash BLOB NOT NULL, refresh_family BLOB NOT NULL, \
                 refresh_generation INTEGER NOT NULL, refresh_issued_at INTEGER NOT NULL, \
                 access_expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL); \
                 CREATE TABLE IF NOT EXISTS mutation_keys (engagement_id TEXT NOT NULL, \
                 op TEXT NOT NULL, key TEXT NOT NULL, payload_sha256 BLOB NOT NULL, \
                 result TEXT, reservation INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, \
                 PRIMARY KEY (engagement_id, op, key)); \
                 CREATE TABLE IF NOT EXISTS voided_families (family BLOB PRIMARY KEY, \
                 voided_at INTEGER NOT NULL); \
                 CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL); \
                 CREATE TABLE IF NOT EXISTS device_links (participant_id TEXT PRIMARY KEY, \
                 device_id TEXT NOT NULL);",
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        let participants = Self::load_participants(&connection)?;
        let engagements = Self::load_engagements(&connection)?;
        let credentials = Self::load_credentials(&connection)?;
        let mutations = Self::load_mutations(&connection)?;
        Ok((
            Self {
                connection: Mutex::new(connection),
                lock,
                #[cfg(test)]
                fail_writes: std::sync::atomic::AtomicU64::new(0),
                #[cfg(test)]
                fail_family_cleanup: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                fail_mutation_delete: std::sync::atomic::AtomicBool::new(false),
            },
            Loaded {
                participants,
                engagements,
                credentials,
                mutations,
            },
        ))
    }

    fn connection(&self) -> io::Result<std::sync::MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| io::Error::other("external storage unavailable"))
    }

    /// The monotonic reservation sequence's current value (0 if never set). A
    /// reservation generation is drawn by advancing this, never restarting per
    /// key, so a stale completion's generation can never match a later
    /// reservation's — not even after the key was purged and recreated.
    pub(super) fn load_reservation_seq(&self) -> io::Result<u64> {
        let value: i64 = self
            .connection()?
            .query_row(
                "SELECT value FROM meta WHERE key = 'reservation_seq'",
                [],
                |row| row.get(0),
            )
            .or_else(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => Ok(0),
                other => Err(other),
            })
            .map_err(io::Error::other)?;
        Ok(u64::try_from(value).unwrap_or(0))
    }

    fn load_participants(connection: &Connection) -> io::Result<Vec<Participant>> {
        let mut statement = connection
            .prepare(
                "SELECT p.id, p.name, p.kind, p.client, p.created_at, p.revoked_at, l.device_id \
                 FROM participants p LEFT JOIN device_links l ON l.participant_id = p.id \
                 ORDER BY p.created_at, p.id",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok(Participant {
                    server_started_at: None,
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: ParticipantKind::from_stored(&row.get::<_, String>(2)?),
                    client: row.get(3)?,
                    device: row.get(6)?,
                    created_at: row.get(4)?,
                    revoked_at: row.get(5)?,
                })
            })
            .map_err(io::Error::other)?;
        rows.collect::<Result<_, _>>().map_err(io::Error::other)
    }

    fn load_engagements(connection: &Connection) -> io::Result<Vec<Engagement>> {
        let mut statement = connection
            .prepare(
                "SELECT id, participant_id, host_node, workspace_id, work_id, expires_at, \
                 actions, input_level, max_concurrent, storage_bytes, created_by, revoked_at \
                 FROM engagements ORDER BY id",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                let (actions, actions_unreadable) = Action::from_stored(&row.get::<_, String>(6)?);
                let level = row.get::<_, String>(7)?;
                Ok(Engagement {
                    id: row.get(0)?,
                    participant_id: row.get(1)?,
                    host_node: row.get(2)?,
                    workspace_id: row.get(3)?,
                    work_id: row.get(4)?,
                    expires_at: row.get(5)?,
                    actions,
                    input_level: InputLevel::from_stored(&level),
                    max_concurrent: row.get(8)?,
                    storage_bytes: row.get(9)?,
                    created_by: row.get(10)?,
                    revoked_at: row.get(11)?,
                    actions_unreadable,
                    input_level_unreadable: InputLevel::parse_public(&level).is_none(),
                })
            })
            .map_err(io::Error::other)?;
        rows.collect::<Result<_, _>>().map_err(io::Error::other)
    }

    fn load_credentials(connection: &Connection) -> io::Result<Vec<Credential>> {
        let mut statement = connection
            .prepare(
                "SELECT c.token_hash, c.participant_id, c.client, c.refresh_hash, \
                 c.refresh_family, c.refresh_generation, c.refresh_issued_at, \
                 c.access_expires_at, c.created_at FROM credentials c \
                 WHERE c.refresh_family NOT IN (SELECT family FROM voided_families) \
                 AND c.participant_id NOT IN \
                 (SELECT id FROM participants WHERE revoked_at IS NOT NULL)",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })
            .map_err(io::Error::other)?;
        let mut out = Vec::new();
        for row in rows {
            let (hash, participant, client, rhash, family, gen, issued, until, created) =
                row.map_err(io::Error::other)?;
            let invalid = || io::Error::other("external storage holds an invalid credential");
            out.push(Credential {
                token_hash: hash.try_into().map_err(|_| invalid())?,
                participant_id: participant,
                client,
                refresh: RefreshState {
                    hash: rhash.try_into().map_err(|_| invalid())?,
                    family: family.try_into().map_err(|_| invalid())?,
                    generation: gen,
                    issued_at: issued,
                },
                access_expires_at: until,
                created_at: created,
            });
        }
        Ok(out)
    }

    /// A participant and its first credential, in one transaction, so a
    /// participant row never outlives a failed credential write (and vice
    /// versa).
    pub(super) fn insert_participant_and_credential(
        &self,
        participant: &Participant,
        credential: &Credential,
    ) -> io::Result<()> {
        #[cfg(test)]
        self.injected_failure()?;
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO participants (id, name, kind, client, created_at, revoked_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                participant.id,
                participant.name,
                participant.kind.as_str(),
                participant.client,
                participant.created_at,
                participant.revoked_at,
            ],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO credentials (token_hash, participant_id, client, refresh_hash, \
             refresh_family, refresh_generation, refresh_issued_at, access_expires_at, \
             created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                credential.token_hash.as_slice(),
                credential.participant_id,
                credential.client,
                credential.refresh.hash.as_slice(),
                credential.refresh.family.as_slice(),
                credential.refresh.generation,
                credential.refresh.issued_at,
                credential.access_expires_at,
                credential.created_at,
            ],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// A participant linked to a paired device (no credential), with its
    /// link row, in one transaction.
    pub(super) fn insert_linked_participant(&self, participant: &Participant) -> io::Result<()> {
        #[cfg(test)]
        self.injected_failure()?;
        let device = participant
            .device
            .as_deref()
            .ok_or_else(|| io::Error::other("a linked participant needs a device"))?;
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO participants (id, name, kind, client, created_at, revoked_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                participant.id,
                participant.name,
                participant.kind.as_str(),
                participant.client,
                participant.created_at,
                participant.revoked_at,
            ],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO device_links (participant_id, device_id) VALUES (?1, ?2)",
            params![participant.id, device],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// Mark a participant (and its engagements) revoked, in one transaction —
    /// the durable authority a revoke rests on. This is the single write a
    /// revoke must land before it reports success: once `revoked_at` is set,
    /// [`Self::load_participants`] reloads it and the in-memory checks refuse
    /// the credential across a restart, even if the credential rows were never
    /// deleted. Deleting the now-dead credentials and mutation keys is cleanup
    /// ([`Self::revoke_participant_cleanup`]) that runs after and may fail
    /// harmlessly.
    pub(super) fn revoke_participant_mark(&self, id: &str, at: i64) -> io::Result<bool> {
        #[cfg(test)]
        self.injected_failure()?;
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        let changed = tx
            .execute(
                "UPDATE participants SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                params![id, at],
            )
            .map_err(io::Error::other)?;
        tx.execute(
            "UPDATE engagements SET revoked_at = ?2 WHERE participant_id = ?1 AND revoked_at IS NULL",
            params![id, at],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        Ok(changed > 0)
    }

    /// Delete a revoked participant's credentials (cleanup, after the revoke
    /// marker has committed). A failure here is harmless: the credential is
    /// already dead to the in-memory checks and to a restart, because the
    /// participant carries `revoked_at`.
    pub(super) fn revoke_participant_cleanup(&self, id: &str) -> io::Result<()> {
        self.connection()?
            .execute("DELETE FROM credentials WHERE participant_id = ?1", [id])
            .map(drop)
            .map_err(io::Error::other)
    }

    pub(super) fn insert_engagement(&self, engagement: &Engagement) -> io::Result<()> {
        self.connection()?
            .execute(
                "INSERT INTO engagements (id, participant_id, host_node, workspace_id, work_id, \
                 expires_at, actions, input_level, max_concurrent, storage_bytes, created_by, \
                 revoked_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    engagement.id,
                    engagement.participant_id,
                    engagement.host_node,
                    engagement.workspace_id,
                    engagement.work_id,
                    engagement.expires_at,
                    Action::to_stored(&engagement.actions),
                    engagement.input_level.as_str(),
                    engagement.max_concurrent,
                    engagement.storage_bytes,
                    engagement.created_by,
                    engagement.revoked_at,
                ],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    /// Mark one engagement revoked — the durable authority an engagement
    /// revoke rests on. `true` when it transitioned (was not already revoked on
    /// disk). No cleanup is bundled: the marker alone makes a restart refuse
    /// the engagement; its mutation keys are purged as cleanup after.
    pub(super) fn revoke_engagement(&self, id: &str, at: i64) -> io::Result<bool> {
        #[cfg(test)]
        self.injected_failure()?;
        let changed = self
            .connection()?
            .execute(
                "UPDATE engagements SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                params![id, at],
            )
            .map_err(io::Error::other)?;
        Ok(changed > 0)
    }

    /// Replace a credential's tokens on rotation: delete the old row (by its
    /// old token hash) and insert the new one, in one transaction, so a
    /// family has exactly one live credential row.
    pub(super) fn rotate_credential(
        &self,
        old_hash: &[u8; 32],
        credential: &Credential,
    ) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "DELETE FROM credentials WHERE token_hash = ?1",
            [old_hash.as_slice()],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO credentials (token_hash, participant_id, client, refresh_hash, \
             refresh_family, refresh_generation, refresh_issued_at, access_expires_at, \
             created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                credential.token_hash.as_slice(),
                credential.participant_id,
                credential.client,
                credential.refresh.hash.as_slice(),
                credential.refresh.family.as_slice(),
                credential.refresh.generation,
                credential.refresh.issued_at,
                credential.access_expires_at,
                credential.created_at,
            ],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// Void a refresh family durably. The tombstone is committed in its **own**
    /// transaction first, before the credential delete runs in a second one, so
    /// a failed delete can never roll the tombstone back. [`Self::load_credentials`]
    /// skips any family the tombstone names — so a replayed family can never be
    /// resurrected by a restart, even if its credential row lingers.
    pub(super) fn delete_family(&self, family: &[u8; 32], at: i64) -> io::Result<()> {
        #[cfg(test)]
        self.injected_failure()?;
        let connection = self.connection()?;
        // The tombstone, committed on its own: this is the durable authority.
        connection
            .execute(
                "INSERT OR IGNORE INTO voided_families (family, voided_at) VALUES (?1, ?2)",
                params![family.as_slice(), at],
            )
            .map_err(io::Error::other)?;
        // Cleanup: delete the now-dead credentials. A failure here is harmless
        // — the tombstone already voids the family at load.
        #[cfg(test)]
        if self
            .fail_family_cleanup
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(io::Error::other("injected external family cleanup failure"));
        }
        connection
            .execute(
                "DELETE FROM credentials WHERE refresh_family = ?1",
                [family.as_slice()],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    /// Every mutation key kept, for loading the in-memory mirror at open. A
    /// `NULL` result is a reservation whose call never finished recording;
    /// it still dedupes a retry (as in-flight) and is cleaned with its
    /// engagement.
    fn load_mutations(connection: &Connection) -> io::Result<Vec<super::MutationRow>> {
        let mut statement = connection
            .prepare(
                "SELECT engagement_id, op, key, payload_sha256, result, reservation, created_at \
                 FROM mutation_keys",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })
            .map_err(io::Error::other)?;
        let mut out = Vec::new();
        for row in rows {
            let (engagement, op, key, payload, result, reservation, created_at) =
                row.map_err(io::Error::other)?;
            let payload_sha256: [u8; 32] = payload
                .try_into()
                .map_err(|_| io::Error::other("external storage holds an invalid mutation"))?;
            out.push(super::MutationRow {
                engagement,
                op,
                key,
                payload_sha256,
                result,
                reservation: u64::try_from(reservation).unwrap_or(0),
                created_at,
            });
        }
        Ok(out)
    }

    /// Reserve a mutation key (result NULL) before its op runs. If a row for
    /// this (engagement, op, key) already exists — a stale reservation the
    /// caller decided to take over, or a re-reserve after the TTL — it is
    /// overwritten with the new payload hash, reservation generation and
    /// timestamp and its result is cleared. The caller gates this on the TTL
    /// under the transition lock, so a live reservation is never clobbered.
    ///
    /// `reservation` is a globally monotonic generation (never per-key), so the
    /// sequence high-water mark is persisted in the same transaction: a restart
    /// reloads it and keeps drawing larger numbers, and a completion holding an
    /// older generation can never match a newer reservation.
    pub(super) fn reserve_mutation(
        &self,
        engagement: &str,
        op: &str,
        key: &str,
        payload_sha256: &[u8; 32],
        reservation: u64,
        at: i64,
    ) -> io::Result<()> {
        let reservation = i64::try_from(reservation).unwrap_or(i64::MAX);
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO mutation_keys (engagement_id, op, key, payload_sha256, result, \
             reservation, created_at) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6) \
             ON CONFLICT(engagement_id, op, key) DO UPDATE SET \
             payload_sha256 = excluded.payload_sha256, result = NULL, \
             reservation = excluded.reservation, created_at = excluded.created_at",
            params![
                engagement,
                op,
                key,
                payload_sha256.as_slice(),
                reservation,
                at
            ],
        )
        .map_err(io::Error::other)?;
        // Advance the persisted sequence to at least this generation, so a
        // restart never hands out a generation at or below one already used.
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('reservation_seq', ?1) \
             ON CONFLICT(key) DO UPDATE SET value = MAX(value, excluded.value)",
            params![reservation],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// Fill a reserved mutation key's result once its op finished, but only if
    /// the row still carries the `reservation` the caller holds — a superseded
    /// slow call (the key was re-reserved) writes nothing. `true` when a row
    /// was updated.
    pub(super) fn record_mutation(
        &self,
        engagement: &str,
        op: &str,
        key: &str,
        reservation: u64,
        result: &str,
    ) -> io::Result<bool> {
        let changed = self
            .connection()?
            .execute(
                "UPDATE mutation_keys SET result = ?5 \
                 WHERE engagement_id = ?1 AND op = ?2 AND key = ?3 AND reservation = ?4 \
                 AND result IS NULL",
                params![
                    engagement,
                    op,
                    key,
                    i64::try_from(reservation).unwrap_or(i64::MAX),
                    result
                ],
            )
            .map_err(io::Error::other)?;
        Ok(changed > 0)
    }

    /// Drop every mutation key of an engagement (it closed: its keys are
    /// purged so the table does not grow without bound).
    pub(super) fn delete_engagement_mutations(&self, engagements: &[String]) -> io::Result<()> {
        if engagements.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        if self
            .fail_mutation_delete
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(io::Error::other(
                "injected external mutation delete failure",
            ));
        }
        #[cfg(test)]
        self.injected_failure()?;
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        for engagement in engagements {
            tx.execute(
                "DELETE FROM mutation_keys WHERE engagement_id = ?1",
                [engagement],
            )
            .map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}
