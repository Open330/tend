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
/// 1: participants, engagements, credentials, mutation keys.
const SCHEMA_VERSION: i64 = 1;

pub(super) struct Storage {
    connection: Mutex<Connection>,
    lock: File,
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
        || (application != 0
            && (application != APPLICATION_ID || !(1..=SCHEMA_VERSION).contains(&version)))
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
        let connection = Connection::open(path).map_err(io::Error::other)?;
        validate_database(&connection)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        connection
            .execute_batch(
                "PRAGMA synchronous=FULL; PRAGMA application_id=0x4D584558; \
                 PRAGMA user_version=1; \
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
                 voided_at INTEGER NOT NULL);",
            )
            .map_err(io::Error::other)?;
        let participants = Self::load_participants(&connection)?;
        let engagements = Self::load_engagements(&connection)?;
        let credentials = Self::load_credentials(&connection)?;
        let mutations = Self::load_mutations(&connection)?;
        Ok((
            Self {
                connection: Mutex::new(connection),
                lock,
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

    fn load_participants(connection: &Connection) -> io::Result<Vec<Participant>> {
        let mut statement = connection
            .prepare(
                "SELECT id, name, kind, client, created_at, revoked_at FROM participants \
                 ORDER BY created_at, id",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok(Participant {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind: ParticipantKind::from_stored(&row.get::<_, String>(2)?),
                    client: row.get(3)?,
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
                Ok(Engagement {
                    id: row.get(0)?,
                    participant_id: row.get(1)?,
                    host_node: row.get(2)?,
                    workspace_id: row.get(3)?,
                    work_id: row.get(4)?,
                    expires_at: row.get(5)?,
                    actions: Action::from_stored(&row.get::<_, String>(6)?),
                    input_level: InputLevel::from_stored(&row.get::<_, String>(7)?),
                    max_concurrent: row.get(8)?,
                    storage_bytes: row.get(9)?,
                    created_by: row.get(10)?,
                    revoked_at: row.get(11)?,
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
                 WHERE c.refresh_family NOT IN (SELECT family FROM voided_families)",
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

    /// Mark a participant revoked and delete its credentials (its tokens
    /// stop working at once), in one transaction. Engagements are marked
    /// revoked too.
    pub(super) fn revoke_participant(&self, id: &str, at: i64) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "UPDATE participants SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
            params![id, at],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "UPDATE engagements SET revoked_at = ?2 WHERE participant_id = ?1 AND revoked_at IS NULL",
            params![id, at],
        )
        .map_err(io::Error::other)?;
        tx.execute("DELETE FROM credentials WHERE participant_id = ?1", [id])
            .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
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

    pub(super) fn revoke_engagement(&self, id: &str, at: i64) -> io::Result<()> {
        self.connection()?
            .execute(
                "UPDATE engagements SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                params![id, at],
            )
            .map(drop)
            .map_err(io::Error::other)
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

    /// Void a refresh family durably: write a tombstone and delete its
    /// credentials in one transaction. The tombstone survives even if the
    /// credentials row somehow lingers, and [`Self::load_credentials`] skips
    /// any family it names — so a replayed family can never be resurrected by
    /// a restart, closing the gap where an in-memory void outlives a failed
    /// durable delete.
    pub(super) fn delete_family(&self, family: &[u8; 32], at: i64) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "INSERT OR IGNORE INTO voided_families (family, voided_at) VALUES (?1, ?2)",
            params![family.as_slice(), at],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "DELETE FROM credentials WHERE refresh_family = ?1",
            [family.as_slice()],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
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
    pub(super) fn reserve_mutation(
        &self,
        engagement: &str,
        op: &str,
        key: &str,
        payload_sha256: &[u8; 32],
        reservation: u64,
        at: i64,
    ) -> io::Result<()> {
        self.connection()?
            .execute(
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
                    i64::try_from(reservation).unwrap_or(i64::MAX),
                    at
                ],
            )
            .map(drop)
            .map_err(io::Error::other)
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
