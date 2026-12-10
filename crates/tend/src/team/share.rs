//! Explicit publication of the public fields of a durable local Work.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use super::membership::{self, Role};
use super::{TeamError, TeamResult};
use crate::work::{RunState, WorkRecord, WorkStage};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSource {
    pub instance_id: Uuid,
    pub workspace_id: String,
    pub work_id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Local launch plans, external references, and result evidence cannot enter
/// the publication through these fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareableWorkFields {
    pub title: Option<String>,
    pub goal: Option<String>,
    pub local_stage: WorkStage,
    pub run_state: Option<RunState>,
}

impl ShareableWorkFields {
    pub fn from_local(record: &WorkRecord, run_state: Option<RunState>) -> Self {
        Self {
            title: record.metadata.title.clone(),
            goal: record.metadata.goal.clone(),
            local_stage: record.metadata.stage,
            run_state,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkPreview {
    pub source: WorkSource,
    pub fields: ShareableWorkFields,
}

impl WorkPreview {
    fn validate(&self) -> TeamResult<()> {
        if self.source.instance_id.is_nil() {
            return Err(TeamError::Invalid("source instance ID is required"));
        }
        for key in [&self.source.workspace_id, &self.source.work_id] {
            if key.trim().is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
                return Err(TeamError::Invalid("invalid local Work key"));
            }
        }
        for (value, limit) in [
            (self.fields.title.as_deref(), 160),
            (self.fields.goal.as_deref(), 4_000),
        ] {
            if value.is_some_and(|s| s.len() > limit || s.contains('\0')) {
                return Err(TeamError::Invalid("invalid shared Work text"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceCollision {
    #[default]
    Reject,
    CreateNew,
    AttachTo(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedWork {
    pub id: Uuid,
    pub display_key: String,
    pub title: Option<String>,
    pub goal: Option<String>,
    pub local_stage: WorkStage,
    pub run_state: Option<RunState>,
    pub published_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub published_at: OffsetDateTime,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub updated_by: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub updated_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub run_posted_by: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub run_posted_at: Option<OffsetDateTime>,
}

pub struct WorkUpdate {
    pub revision: u64,
    pub title: Option<String>,
    pub goal: Option<String>,
    pub assignee: Option<String>,
    /// `None` leaves the existing snapshot alone.
    pub run_state: Option<RunState>,
}

/// Require that the exact local record was published as this team Work.
pub(super) fn require_source(
    conn: &Connection,
    workspace: &str,
    id: Uuid,
    source: &WorkSource,
) -> TeamResult<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM team_work_sources WHERE workspace_id = ?1 AND team_work_id = ?2
           AND instance_id = ?3 AND local_workspace_id = ?4 AND local_work_id = ?5 AND created_at_ns = ?6)",
        params![workspace, id.to_string(), source.instance_id.to_string(), source.workspace_id,
            source.work_id, source.created_at.unix_timestamp_nanos().to_string()],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(TeamError::Conflict);
    }
    Ok(())
}

pub(super) fn init(conn: &Connection) -> TeamResult<()> {
    conn.execute_batch(
        "CREATE TABLE team_shared_works (
            workspace_id TEXT NOT NULL REFERENCES team_workspaces (workspace_id),
            id TEXT NOT NULL,
            body TEXT NOT NULL,
            PRIMARY KEY (workspace_id, id)
        );
        CREATE TABLE team_work_sources (
            workspace_id TEXT NOT NULL,
            instance_id TEXT NOT NULL,
            local_workspace_id TEXT NOT NULL,
            local_work_id TEXT NOT NULL,
            created_at_ns TEXT NOT NULL,
            team_work_id TEXT NOT NULL,
            PRIMARY KEY (workspace_id, instance_id, local_workspace_id, local_work_id, created_at_ns),
            FOREIGN KEY (workspace_id, team_work_id) REFERENCES team_shared_works (workspace_id, id)
        );",
    )?;
    Ok(())
}

/// Publish once. A retry of the same source returns its existing team Work.
/// Reusing the local key with a new creation time requires an explicit choice.
pub fn publish(
    conn: &mut Connection,
    workspace_id: &str,
    actor: &str,
    preview: WorkPreview,
    collision: SourceCollision,
    now: OffsetDateTime,
) -> TeamResult<Uuid> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    membership::require(&tx, workspace_id, actor, Role::Member)?;
    let id = publish_with_actor(&tx, workspace_id, actor, preview, collision, now)?;
    tx.commit()?;
    Ok(id)
}

pub fn publish_with_token(
    conn: &mut Connection,
    workspace_id: &str,
    bearer: &str,
    preview: WorkPreview,
    collision: SourceCollision,
    now: OffsetDateTime,
) -> TeamResult<Uuid> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = super::token::authorize(&tx, workspace_id, bearer, now)?;
    let id = publish_with_actor(&tx, workspace_id, &actor, preview, collision, now)?;
    tx.commit()?;
    Ok(id)
}

fn publish_with_actor(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &str,
    actor: &str,
    preview: WorkPreview,
    collision: SourceCollision,
    now: OffsetDateTime,
) -> TeamResult<Uuid> {
    preview.validate()?;

    let source = preview.source;
    let instance_id = source.instance_id.to_string();
    let created_at_ns = source.created_at.unix_timestamp_nanos().to_string();
    let mut stmt = tx.prepare(
        "SELECT team_work_id, created_at_ns FROM team_work_sources
            WHERE workspace_id = ?1 AND instance_id = ?2
            AND local_workspace_id = ?3 AND local_work_id = ?4",
    )?;
    let mut rows = stmt.query(params![
        workspace_id,
        instance_id,
        source.workspace_id,
        source.work_id
    ])?;
    let mut has_collision = false;
    let mut can_attach = false;
    while let Some(row) = rows.next()? {
        let id = parse_id(&row.get::<_, String>(0)?)?;
        if row.get::<_, String>(1)? == created_at_ns {
            return Ok(id);
        }
        has_collision = true;
        can_attach |= collision == SourceCollision::AttachTo(id);
    }
    drop(rows);
    drop(stmt);

    let id = match collision {
        SourceCollision::Reject if has_collision => return Err(TeamError::Conflict),
        SourceCollision::AttachTo(id) if can_attach => id,
        SourceCollision::AttachTo(_) => return Err(TeamError::Conflict),
        _ => {
            let work = SharedWork {
                id: Uuid::new_v4(),
                display_key: source.work_id.clone(),
                title: preview.fields.title,
                goal: preview.fields.goal,
                local_stage: preview.fields.local_stage,
                run_state: preview.fields.run_state,
                published_by: actor.to_owned(),
                published_at: now,
                revision: 0,
                assignee: None,
                updated_by: None,
                updated_at: None,
                run_posted_by: preview.fields.run_state.map(|_| actor.to_owned()),
                run_posted_at: preview.fields.run_state.map(|_| now),
            };
            let body = serde_json::to_string(&work)
                .map_err(|_| TeamError::Invalid("invalid Work snapshot"))?;
            tx.execute(
                "INSERT INTO team_shared_works (workspace_id, id, body) VALUES (?1, ?2, ?3)",
                params![workspace_id, work.id.to_string(), body],
            )?;
            work.id
        }
    };
    tx.execute(
        "INSERT INTO team_work_sources (workspace_id, instance_id, local_workspace_id,
          local_work_id, created_at_ns, team_work_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            workspace_id,
            instance_id,
            source.workspace_id,
            source.work_id,
            created_at_ns,
            id.to_string()
        ],
    )?;
    Ok(id)
}

pub fn get(
    conn: &mut Connection,
    workspace_id: &str,
    actor: &str,
    id: Uuid,
) -> TeamResult<SharedWork> {
    let tx = conn.transaction()?;
    membership::require(&tx, workspace_id, actor, Role::Viewer)?;
    let work = read(&tx, workspace_id, id)?;
    tx.commit()?;
    Ok(work)
}

fn read(conn: &Connection, workspace_id: &str, id: Uuid) -> TeamResult<SharedWork> {
    let body: String = conn
        .query_row(
            "SELECT body FROM team_shared_works WHERE workspace_id = ?1 AND id = ?2",
            params![workspace_id, id.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(TeamError::NotFound)?;
    decode_work(&body)
}

pub fn update(
    conn: &mut Connection,
    workspace: &str,
    actor: &str,
    id: Uuid,
    input: WorkUpdate,
    now: OffsetDateTime,
) -> TeamResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    membership::require(&tx, workspace, actor, Role::Member)?;
    let mut work = read(&tx, workspace, id)?;
    if input.revision != work.revision {
        return Err(TeamError::Conflict);
    }
    if let Some(assignee) = &input.assignee {
        membership::require(&tx, workspace, assignee, Role::Member)?;
    }
    for (value, limit) in [
        (input.title.as_deref(), 160),
        (input.goal.as_deref(), 4_000),
    ] {
        if value.is_some_and(|s| s.len() > limit || s.contains('\0')) {
            return Err(TeamError::Invalid("invalid shared Work text"));
        }
    }
    work.title = input.title;
    work.goal = input.goal;
    work.assignee = input.assignee;
    work.revision += 1;
    work.updated_by = Some(actor.to_owned());
    work.updated_at = Some(now);
    if let Some(run_state) = input.run_state {
        work.run_state = Some(run_state);
        work.run_posted_by = Some(actor.to_owned());
        work.run_posted_at = Some(now);
    }
    let body =
        serde_json::to_string(&work).map_err(|_| TeamError::Invalid("invalid Work snapshot"))?;
    tx.execute(
        "UPDATE team_shared_works SET body = ?3 WHERE workspace_id = ?1 AND id = ?2",
        params![workspace, id.to_string(), body],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn list(conn: &mut Connection, workspace_id: &str, actor: &str) -> TeamResult<Vec<SharedWork>> {
    let tx = conn.transaction()?;
    membership::require(&tx, workspace_id, actor, Role::Viewer)?;
    let mut works = {
        let mut stmt = tx.prepare("SELECT body FROM team_shared_works WHERE workspace_id = ?1")?;
        let rows = stmt.query_map([workspace_id], |row| row.get::<_, String>(0))?;
        rows.map(|body| decode_work(&body?))
            .collect::<TeamResult<Vec<_>>>()?
    };
    works.sort_unstable_by_key(|work| std::cmp::Reverse((work.published_at, work.id)));
    tx.commit()?;
    Ok(works)
}

fn decode_work(body: &str) -> TeamResult<SharedWork> {
    serde_json::from_str(body).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
            .into()
    })
}

fn parse_id(s: &str) -> TeamResult<Uuid> {
    Uuid::parse_str(s).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
            .into()
    })
}
