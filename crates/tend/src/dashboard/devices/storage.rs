//! Durable paired devices. Each row holds the SHA-256 of the device token,
//! never the token, plus what the access dialog lists.
use super::{refresh::RefreshState, ApprovedBy, Device, PushRow, Scope, MAX_DEVICES};
use rusqlite::{params, Connection, OptionalExtension};
use std::{fs::File, io, path::Path, sync::Mutex, time::Duration};

/// How many later revisions, of any work, a finished one is kept for.
const WORK_KEPT: i64 = 10_000;

/// `MXDV`: refuses to adopt a database written by anything else.
const APPLICATION_ID: i64 = 0x4D58_4456;
/// 1: phase 1 (every device may decide). 2: adds `scope`; a version 1
/// store is migrated in place on open, every device keeping `decide`.
/// `device_push` (push registrations) is an extra table at version 2, with
/// no foreign key or trigger: an older tendd opens the store, ignores it,
/// and can still delete a device. Task receipts use the same additive
/// scheme, so an older daemon still opens the device store.
/// 3: the store holds a `read` device (a remote MCP client). A tendd that
/// predates `read` would read it as `decide`, a wider grant, so the first
/// `read` row raises the version and such a daemon refuses the store
/// instead (fail closed). Stores without one stay at 2.
/// 4: the store holds a remote MCP client with a refresh token. A tendd
/// that predates refresh tokens would ignore `access_expires_at` and take
/// an expired access token again, so the first such row raises the version
/// and that daemon refuses the store (fail closed).
const SCHEMA_VERSION: i64 = 4;
/// What a store holding a `read` row (and no refreshable one) is marked.
const READ_SCHEMA_VERSION: i64 = 3;
/// What opening or migrating a store writes when it holds no `read` row.
const BASE_SCHEMA_VERSION: i64 = 2;

pub(super) struct Storage {
    connection: Mutex<Connection>,
    lock: File,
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
        return Err(io::Error::other("not a supported tend device database"));
    }
    Ok(())
}

impl Storage {
    /// Open (creating if needed) the store and load every device. An
    /// exclusive lease on a sibling lock file keeps a second daemon out.
    #[allow(clippy::too_many_lines)] // one schema, one load
    pub(super) fn open(path: &Path) -> io::Result<(Self, Vec<Device>)> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            crate::dashboard::sharing::private_dir(parent)?;
        }
        let private_file = crate::dashboard::sharing::private_file;
        let lock = private_file(&path.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|error| io::Error::other(format!("cannot lock device storage: {error}")))?;
        private_file(path)?;
        let connection = Connection::open(path).map_err(io::Error::other)?;
        validate_database(&connection)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        connection
            .execute_batch(
                "PRAGMA synchronous=FULL; PRAGMA application_id=0x4D584456; \
                 CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, \
                 token_hash BLOB NOT NULL UNIQUE, name TEXT NOT NULL, platform TEXT NOT NULL, \
                 approved_by TEXT NOT NULL, created_at INTEGER NOT NULL, \
                 last_seen_at INTEGER NOT NULL, scope TEXT NOT NULL DEFAULT 'decide', \
                 client TEXT, refresh_hash BLOB, refresh_family BLOB, \
                 refresh_generation INTEGER, refresh_issued_at INTEGER, \
                 access_expires_at INTEGER); \
                 CREATE TABLE IF NOT EXISTS device_starts (device_id TEXT NOT NULL, \
                 key TEXT NOT NULL, fingerprint BLOB NOT NULL, work TEXT NOT NULL, \
                 state TEXT NOT NULL, detail TEXT, created_at INTEGER NOT NULL, \
                 updated_at INTEGER NOT NULL, PRIMARY KEY (device_id, key)); \
                 CREATE TABLE IF NOT EXISTS task_start_receipts (device_id TEXT NOT NULL, \
                 key TEXT NOT NULL, receipt TEXT NOT NULL, PRIMARY KEY (device_id, key)); \
                 CREATE TABLE IF NOT EXISTS device_push (device_id TEXT PRIMARY KEY, \
                 token TEXT NOT NULL UNIQUE, environment TEXT NOT NULL, \
                 content INTEGER NOT NULL, channel TEXT NOT NULL, ref_key BLOB NOT NULL, \
                 generation INTEGER NOT NULL, updated_at INTEGER NOT NULL); \
                 CREATE TABLE IF NOT EXISTS work_revisions (work TEXT NOT NULL, \
                 revision INTEGER NOT NULL, epoch INTEGER NOT NULL, owner TEXT NOT NULL, \
                 request TEXT NOT NULL UNIQUE, active INTEGER NOT NULL, PRIMARY KEY(work,revision)); \
                 CREATE TABLE IF NOT EXISTS device_followups (id TEXT PRIMARY KEY, \
                 device_id TEXT NOT NULL, key TEXT NOT NULL, record TEXT NOT NULL, \
                 updated_at INTEGER NOT NULL, UNIQUE (device_id, key));",
            )
            .map_err(io::Error::other)?;
        migrate(&connection)?;
        // A start still reserved was cut off by a restart: it may have run.
        // It becomes unknown and is never dispatched again.
        connection
            .execute(
                "UPDATE device_starts SET state = 'unknown', detail = 'tendd restarted during the start' \
                 WHERE state = 'reserved'",
                [],
            )
            .map_err(io::Error::other)?;
        let devices = {
            let mut statement = connection
                .prepare(
                    "SELECT id, token_hash, name, platform, approved_by, created_at, last_seen_at, \
                     scope, client, refresh_hash, refresh_family, refresh_generation, \
                     refresh_issued_at, access_expires_at FROM devices \
                     ORDER BY created_at, id",
                )
                .map_err(io::Error::other)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        (
                            row.get::<_, Option<Vec<u8>>>(9)?,
                            row.get::<_, Option<Vec<u8>>>(10)?,
                            row.get::<_, Option<i64>>(11)?,
                            row.get::<_, Option<i64>>(12)?,
                        ),
                        row.get::<_, Option<i64>>(13)?,
                    ))
                })
                .map_err(io::Error::other)?;
            let mut devices = Vec::new();
            for row in rows {
                let (
                    id,
                    hash,
                    name,
                    platform,
                    approved_by,
                    created_at,
                    last_seen_at,
                    scope,
                    client,
                    refresh,
                    access_expires_at,
                ) = row.map_err(io::Error::other)?;
                let token_hash: [u8; 32] = hash
                    .try_into()
                    .map_err(|_| io::Error::other("device storage holds an invalid token hash"))?;
                let refresh = refresh_state(refresh)?;
                let approved_by: ApprovedBy = serde_json::from_str(&approved_by)
                    .map_err(|_| io::Error::other("device storage holds an invalid record"))?;
                devices.push(Device {
                    id,
                    name,
                    platform,
                    approved_by,
                    created_at,
                    last_seen_at,
                    // Anything but a known wider scope reads as `decide`.
                    scope: Scope::from_stored(&scope),
                    client,
                    token_hash,
                    refresh,
                    access_expires_at,
                });
            }
            devices
        };
        if devices.len() > MAX_DEVICES {
            return Err(io::Error::other("device storage exceeds supported limits"));
        }
        Ok((
            Self {
                connection: Mutex::new(connection),
                lock,
            },
            devices,
        ))
    }

    fn connection(&self) -> io::Result<std::sync::MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| io::Error::other("device storage unavailable"))
    }

    pub(super) fn insert(&self, device: &Device) -> io::Result<()> {
        let approved_by = serde_json::to_string(&device.approved_by).map_err(io::Error::other)?;
        let connection = self.connection()?;
        if device.scope == Scope::Read {
            mark_read_scope(&connection)?;
        }
        connection
            .execute(
                "INSERT INTO devices (id, token_hash, name, platform, approved_by, created_at, \
                 last_seen_at, scope, client) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    device.id,
                    device.token_hash.as_slice(),
                    device.name,
                    device.platform,
                    approved_by,
                    device.created_at,
                    device.last_seen_at,
                    device.scope.as_str(),
                    device.client
                ],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    pub(super) fn touch(&self, id: &str, at: i64) -> io::Result<()> {
        self.connection()?
            .execute(
                "UPDATE devices SET last_seen_at = ?2 WHERE id = ?1",
                params![id, at],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    /// Narrow a device's scope. Persisted before the caller reports it.
    pub(super) fn set_scope(&self, id: &str, scope: Scope) -> io::Result<()> {
        let changed = self
            .connection()?
            .execute(
                "UPDATE devices SET scope = ?2 WHERE id = ?1",
                params![id, scope.as_str()],
            )
            .map_err(io::Error::other)?;
        if changed == 1 {
            Ok(())
        } else {
            Err(io::Error::other("the device is not in storage"))
        }
    }

    /// A remote MCP client's tokens: the device token's hash, its refresh
    /// token family's state and when the device token stops working, all
    /// at once, with the use it counts as. Persisted before either token is
    /// handed out; raises the store to [`SCHEMA_VERSION`] first.
    pub(super) fn set_tokens(
        &self,
        id: &str,
        token_hash: &[u8; 32],
        refresh: &RefreshState,
        access_expires_at: i64,
        last_seen_at: i64,
    ) -> io::Result<()> {
        let connection = self.connection()?;
        raise_version(&connection, SCHEMA_VERSION)?;
        let changed = connection
            .execute(
                "UPDATE devices SET token_hash = ?2, refresh_hash = ?3, refresh_family = ?4, \
                 refresh_generation = ?5, refresh_issued_at = ?6, access_expires_at = ?7, \
                 last_seen_at = ?8 WHERE id = ?1",
                params![
                    id,
                    token_hash.as_slice(),
                    refresh.hash.as_slice(),
                    refresh.family.as_slice(),
                    refresh.generation,
                    refresh.issued_at,
                    access_expires_at,
                    last_seen_at
                ],
            )
            .map_err(io::Error::other)?;
        if changed == 1 {
            Ok(())
        } else {
            Err(io::Error::other("the device is not in storage"))
        }
    }

    /// Every device, start, push registration and follow-up, in one
    /// transaction.
    pub(super) fn clear(&self) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute_batch(
            "UPDATE work_revisions SET active=0 WHERE request IN
                (SELECT id FROM device_followups WHERE json_extract(record,'$.state')='accepted'
                AND json_extract(record,'$.phase') IN ('reserving','queued_until_idle','host_unreachable'));
             DELETE FROM task_start_receipts; DELETE FROM device_starts; DELETE FROM device_push; \
             DELETE FROM device_followups; DELETE FROM devices;",
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// A device with its starts, its push registration and its follow-ups,
    /// in one transaction.
    pub(super) fn remove(&self, id: &str) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute("DELETE FROM task_start_receipts WHERE device_id = ?1", [id])
            .map_err(io::Error::other)?;
        tx.execute("DELETE FROM device_starts WHERE device_id = ?1", [id])
            .map_err(io::Error::other)?;
        tx.execute("DELETE FROM device_push WHERE device_id = ?1", [id])
            .map_err(io::Error::other)?;
        // A queued instruction is removed before it can be authorized.
        // Dispatching, handed-off and unknown requests remain fenced.
        tx.execute("UPDATE work_revisions SET active=0 WHERE request IN
            (SELECT id FROM device_followups WHERE device_id=?1 AND json_extract(record,'$.state')='accepted'
             AND json_extract(record,'$.phase') IN ('reserving','queued_until_idle','host_unreachable'))", [id])
            .map_err(io::Error::other)?;
        tx.execute("DELETE FROM device_followups WHERE device_id = ?1", [id])
            .map_err(io::Error::other)?;
        tx.execute("DELETE FROM devices WHERE id = ?1", [id])
            .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// Every push registration, for loading at open.
    pub(super) fn push_rows(&self) -> io::Result<Vec<PushRow>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT device_id, token, environment, content, channel, ref_key, generation, \
                 updated_at FROM device_push",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok(PushRow {
                    device: row.get(0)?,
                    token: row.get(1)?,
                    environment: row.get(2)?,
                    content: row.get::<_, i64>(3)? != 0,
                    channel: row.get(4)?,
                    ref_key: row.get(5)?,
                    generation: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(io::Error::other)?;
        rows.collect::<Result<_, _>>().map_err(io::Error::other)
    }

    /// Store `row` as its device's registration, in one transaction: that
    /// device's earlier row, and any row holding the same token (a phone
    /// that paired again), are replaced.
    pub(super) fn put_push(&self, row: &PushRow) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "DELETE FROM device_push WHERE device_id = ?1 OR token = ?2",
            params![row.device, row.token],
        )
        .map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO device_push (device_id, token, environment, content, channel, \
             ref_key, generation, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                row.device,
                row.token,
                row.environment,
                i64::from(row.content),
                row.channel,
                row.ref_key,
                row.generation,
                row.updated_at
            ],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// Delete the push rows of these devices, in one transaction.
    pub(super) fn remove_push(&self, devices: &[String]) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        for device in devices {
            tx.execute("DELETE FROM device_push WHERE device_id = ?1", [device])
                .map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)
    }

    /// Delete a registration only while it is exactly the one a send used.
    pub(super) fn remove_push_if(&self, sent: &PushRow) -> io::Result<()> {
        self.connection()?
            .execute(
                "DELETE FROM device_push WHERE device_id = ?1 AND token = ?2 \
                 AND environment = ?3 AND generation = ?4",
                params![sent.device, sent.token, sent.environment, sent.generation],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    /// Every start kept, for loading at open.
    pub(super) fn starts(&self) -> io::Result<Vec<super::Start>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT s.device_id, s.key, s.fingerprint, s.work, s.state, s.detail, s.created_at, s.updated_at, r.receipt \
                 FROM device_starts AS s LEFT JOIN task_start_receipts AS r USING (device_id, key)",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok(super::Start {
                    device: row.get(0)?,
                    key: row.get(1)?,
                    fingerprint: row.get(2)?,
                    work: row.get(3)?,
                    state: row.get(4)?,
                    detail: row.get(5)?,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                    task_receipt: row
                        .get::<_, Option<String>>(8)?
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()
                        .map_err(|err| {
                            rusqlite::Error::FromSqlConversionFailure(
                                8,
                                rusqlite::types::Type::Text,
                                Box::new(err),
                            )
                        })?,
                })
            })
            .map_err(io::Error::other)?;
        rows.collect::<Result<_, _>>().map_err(io::Error::other)
    }

    /// Reserve a start; fails if (device, key) is already there.
    pub(super) fn reserve(&self, start: &super::Start) -> io::Result<()> {
        self.connection()?
            .execute(
                "INSERT INTO device_starts (device_id, key, fingerprint, work, state, detail, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    start.device,
                    start.key,
                    start.fingerprint,
                    start.work,
                    start.state,
                    start.detail,
                    start.created_at,
                    start.updated_at
                ],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    pub(super) fn finish_start(
        &self,
        device: &str,
        key: &str,
        state: &str,
        detail: Option<&str>,
        task_receipt: Option<&super::super::TaskReceipt>,
        at: i64,
    ) -> io::Result<()> {
        let receipt = task_receipt
            .map(serde_json::to_string)
            .transpose()
            .map_err(io::Error::other)?;
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        let changed = tx
            .execute(
                "UPDATE device_starts SET state = ?3, detail = ?4, updated_at = ?5
             WHERE device_id = ?1 AND key = ?2",
                params![device, key, state, detail, at],
            )
            .map_err(io::Error::other)?;
        if let Some(receipt) = receipt.filter(|_| changed == 1) {
            tx.execute(
                "INSERT OR REPLACE INTO task_start_receipts VALUES (?1, ?2, ?3)",
                params![device, key, receipt],
            )
            .map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)
    }

    /// Drop starts that settled before `settled`. A reserved or unknown
    /// start is never dropped (only with its device).
    pub(super) fn prune_starts(&self, settled: i64) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        tx.execute(
            "DELETE FROM device_starts WHERE state IN ('started', 'failed', 'refused', 'launch_failed')
             AND updated_at < ?1",
            [settled],
        ).map_err(io::Error::other)?;
        tx.execute(
            "DELETE FROM task_start_receipts AS receipt WHERE NOT EXISTS (
                SELECT 1 FROM device_starts AS start
                WHERE start.device_id = receipt.device_id AND start.key = receipt.key
            )",
            [],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// Every follow-up kept, for loading at open.
    pub(super) fn followups(&self) -> io::Result<Vec<super::followup::Followup>> {
        let connection = self.connection()?;
        let mut statement = connection
            .prepare(
                "SELECT record, outcome, work, revision, epoch FROM device_followups \
                 LEFT JOIN work_revisions ON request = id ORDER BY updated_at, id",
            )
            .map_err(io::Error::other)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<u32>>(3)?,
                    row.get::<_, Option<u32>>(4)?,
                ))
            })
            .map_err(io::Error::other)?;
        let mut out = Vec::new();
        for row in rows {
            let (record, outcome, work, revision, epoch) = row.map_err(io::Error::other)?;
            let mut followup = serde_json::from_str::<super::followup::Followup>(&record)
                .map_err(|_| io::Error::other("device storage holds an invalid follow-up"))?;
            // Rewritten by an older tendd: its outcome is in its own column.
            if !followup.outcome.tracked {
                if let Some(kept) = outcome.and_then(|o| serde_json::from_str(&o).ok()) {
                    followup.outcome = kept;
                }
            }
            // Its work, which that tendd dropped, is in the fence.
            if let (None, Some(id), Some(revision), Some(owner_epoch)) = (
                followup.work,
                work.and_then(|id| uuid::Uuid::parse_str(&id).ok()),
                revision,
                epoch,
            ) {
                followup.restore_work(super::followup::Work {
                    id,
                    revision,
                    owner_epoch,
                });
            }
            out.push(followup.loaded());
        }
        Ok(out)
    }

    /// Bring each loaded follow-up's fence to what its row says: an older
    /// tendd moves the row and not the fence.
    pub(super) fn sync_work(&self, followups: &[super::followup::Followup]) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        for followup in followups.iter().filter(|f| f.work.is_some()) {
            tx.execute(
                "UPDATE work_revisions SET active = ?2 WHERE request = ?1 AND active != ?2",
                params![followup.id, followup.holds_work()],
            )
            .map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)
    }

    /// A compact fence survives device removal and receipt expiry. It
    /// contains no prompt, device identity, session name or reply. Removing
    /// a device does not prove the worker it reached has stopped.
    pub(super) fn work_head(&self, id: uuid::Uuid) -> io::Result<Option<super::followup::Head>> {
        self.connection()?.query_row(
            "SELECT revision, epoch, owner, EXISTS(SELECT 1 FROM work_revisions WHERE work=?1 AND active=1)
             FROM work_revisions WHERE work=?1 ORDER BY revision DESC LIMIT 1",
            [id.to_string()], |row| Ok(super::followup::Head {
                revision: row.get(0)?, owner_epoch: row.get(1)?, owner: row.get(2)?, active: row.get(3)?,
            })
        ).optional().map_err(io::Error::other)
    }

    /// Write one follow-up as it is now (insert or replace). A new one with
    /// a (device, key) already stored fails.
    pub(super) fn put_followup(&self, followup: &super::followup::Followup) -> io::Result<()> {
        let record = serde_json::to_string(&followup.stored()).map_err(io::Error::other)?;
        let outcome = followup
            .outcome
            .tracked
            .then(|| serde_json::to_string(&followup.outcome))
            .transpose()
            .map_err(io::Error::other)?;
        let mut conn = self.connection()?;
        let tx = conn.transaction().map_err(io::Error::other)?;
        if let Some(work) = followup.work {
            let id = work.id.to_string();
            tx.execute(
                "INSERT INTO work_revisions(work,revision,epoch,owner,request,active)
                 VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(request) DO UPDATE SET active=excluded.active",
                params![id, work.revision, work.owner_epoch, followup.owner(), followup.id, followup.holds_work()]
            ).map_err(io::Error::other)?;
            // Keep the latest revision and every unresolved predecessor.
            tx.execute(
                "DELETE FROM work_revisions WHERE work=?1 AND active=0 AND revision <
                (SELECT MAX(revision) FROM work_revisions WHERE work=?1)",
                [id],
            )
            .map_err(io::Error::other)?;
            // Finished work far in the past is forgotten; never the latest
            // revision of work that is open at an earlier one.
            tx.execute(
                "DELETE FROM work_revisions WHERE rowid < (SELECT MAX(rowid) FROM work_revisions) - ?1
                 AND work NOT IN (SELECT work FROM work_revisions WHERE active=1)",
                [WORK_KEPT],
            )
            .map_err(io::Error::other)?;
        }
        tx.execute(
            "INSERT INTO device_followups (id, device_id, key, record, updated_at, outcome) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(id) DO UPDATE SET \
                 record = excluded.record, updated_at = excluded.updated_at, \
                 outcome = excluded.outcome",
            params![
                followup.id,
                followup.device,
                followup.key,
                record,
                followup.updated_at,
                outcome
            ],
        )
        .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    /// Test-only: write a follow-up as a tendd that predates outcomes
    /// does: the record without its outcome, the rest of the row untouched.
    #[cfg(test)]
    pub(super) fn put_followup_as_older(
        &self,
        followup: &super::followup::Followup,
    ) -> io::Result<()> {
        let mut record = serde_json::to_value(followup.stored()).map_err(io::Error::other)?;
        if let Some(fields) = record.as_object_mut() {
            fields.remove("outcome");
            fields.remove("work");
        }
        self.connection()?
            .execute(
                "UPDATE device_followups SET record = ?2, updated_at = ?3 WHERE id = ?1",
                params![followup.id, record.to_string(), followup.updated_at],
            )
            .map(drop)
            .map_err(io::Error::other)
    }

    /// Drop the given follow-ups (settled long ago, or a device's that is
    /// gone).
    pub(super) fn remove_followups(&self, ids: &[String]) -> io::Result<()> {
        let mut connection = self.connection()?;
        let tx = connection.transaction().map_err(io::Error::other)?;
        for id in ids {
            tx.execute("DELETE FROM device_followups WHERE id = ?1", [id])
                .map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)
    }
}

/// Bring a store to [`SCHEMA_VERSION`]. A version 1 table has no `scope`
/// column: it is added with `decide` for every row.
fn migrate(connection: &Connection) -> io::Result<()> {
    let has_scope: bool = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('devices') WHERE name = 'scope'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(io::Error::other)?
        > 0;
    if !has_scope {
        connection
            .execute_batch("ALTER TABLE devices ADD COLUMN scope TEXT NOT NULL DEFAULT 'decide';")
            .map_err(io::Error::other)?;
    }
    // The remote MCP client a device was issued to: additive and nullable,
    // so an older tendd still reads, inserts and removes rows.
    let has_client: bool = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('devices') WHERE name = 'client'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(io::Error::other)?
        > 0;
    if !has_client {
        connection
            .execute_batch("ALTER TABLE devices ADD COLUMN client TEXT;")
            .map_err(io::Error::other)?;
    }
    // A remote MCP client's refresh token hash and its device token's
    // expiry: additive and nullable like `client`. An older tendd ignores
    // them (it neither refreshes nor expires the device token early).
    for (column, kind) in [
        ("refresh_hash", "BLOB"),
        ("refresh_family", "BLOB"),
        ("refresh_generation", "INTEGER"),
        ("refresh_issued_at", "INTEGER"),
        ("access_expires_at", "INTEGER"),
    ] {
        let has: bool = connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('devices') WHERE name = ?1",
                [column],
                |row| row.get::<_, i64>(0),
            )
            .map_err(io::Error::other)?
            > 0;
        if !has {
            connection
                .execute_batch(&format!("ALTER TABLE devices ADD COLUMN {column} {kind};"))
                .map_err(io::Error::other)?;
        }
    }
    // A follow-up's outcome, apart from its record: an older tendd rewrites
    // the record without it but never touches this column, so tracking
    // (and the alert it owes) survives a downgrade and upgrade. Not
    // covered: a row the older tendd deletes outright (its retention drops
    // one settled for a week, or its device's unpairing): that follow-up
    // and any alert it still owed are gone after the upgrade.
    let has_outcome: bool = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('device_followups') WHERE name = 'outcome'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(io::Error::other)?
        > 0;
    if !has_outcome {
        connection
            .execute_batch("ALTER TABLE device_followups ADD COLUMN outcome TEXT;")
            .map_err(io::Error::other)?;
    }
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(io::Error::other)?;
    if version < BASE_SCHEMA_VERSION {
        connection
            .execute_batch(&format!("PRAGMA user_version={BASE_SCHEMA_VERSION};"))
            .map_err(io::Error::other)?;
    }
    Ok(())
}

/// The four refresh columns as read: hash, family, generation, issued at.
type RefreshColumns = (Option<Vec<u8>>, Option<Vec<u8>>, Option<i64>, Option<i64>);

/// A stored refresh token family: all four columns, or none.
fn refresh_state(columns: RefreshColumns) -> io::Result<Option<RefreshState>> {
    let invalid = || io::Error::other("device storage holds an invalid refresh token record");
    match columns {
        (None, None, None, None) => Ok(None),
        (Some(hash), Some(family), Some(generation), Some(issued_at)) => Ok(Some(RefreshState {
            hash: hash.try_into().map_err(|_| invalid())?,
            family: family.try_into().map_err(|_| invalid())?,
            generation,
            issued_at,
        })),
        _ => Err(invalid()),
    }
}

/// Raise the store to [`READ_SCHEMA_VERSION`] before a `read` row is
/// written, so an older tendd never reads it as `decide`.
fn mark_read_scope(connection: &Connection) -> io::Result<()> {
    raise_version(connection, READ_SCHEMA_VERSION)
}

/// Raise the store's version to `version`; never lowers it.
fn raise_version(connection: &Connection, version: i64) -> io::Result<()> {
    let current: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(io::Error::other)?;
    if current < version {
        connection
            .execute_batch(&format!("PRAGMA user_version={version};"))
            .map_err(io::Error::other)?;
    }
    Ok(())
}

impl Drop for Storage {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}
