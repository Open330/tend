//! Revocable workspace credentials for CLI publication and decision reads.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::membership::{self, Role};
use super::{TeamError, TeamResult};

const PREFIX: &str = "tend_team_";

/// The bearer value is available only at issuance.
pub struct IssuedToken {
    pub id: Uuid,
    pub bearer: String,
    pub expires_at: OffsetDateTime,
}

pub(super) fn init(conn: &Connection) -> TeamResult<()> {
    conn.execute_batch(
        "CREATE TABLE team_cli_tokens (
            id TEXT PRIMARY KEY NOT NULL,
            bearer_hash BLOB NOT NULL UNIQUE,
            workspace_id TEXT NOT NULL,
            user_id TEXT NOT NULL,
            expires_at INTEGER NOT NULL,
            FOREIGN KEY (workspace_id, user_id)
                REFERENCES team_memberships (workspace_id, user_id) ON DELETE CASCADE
        );
        CREATE INDEX team_cli_tokens_member ON team_cli_tokens (workspace_id, user_id);",
    )?;
    Ok(())
}

/// Issue a token for the authenticated web user. The web session and request
/// origin must already have been verified by the caller.
pub fn issue(
    conn: &mut Connection,
    workspace_id: &str,
    user_id: &str,
    now: OffsetDateTime,
) -> TeamResult<IssuedToken> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    membership::require(&tx, workspace_id, user_id, Role::Member)?;
    let id = Uuid::new_v4();
    let bearer = format!(
        "{PREFIX}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    let hash = Sha256::digest(bearer.as_bytes());
    let expires_at = now
        .checked_add(Duration::days(1))
        .ok_or(TeamError::Invalid("invalid token expiry"))?;
    tx.execute(
        "INSERT INTO team_cli_tokens (id, bearer_hash, workspace_id, user_id, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            id.to_string(),
            &hash[..],
            workspace_id,
            user_id,
            expires_at.unix_timestamp()
        ],
    )?;
    tx.commit()?;
    Ok(IssuedToken {
        id,
        bearer,
        expires_at,
    })
}

/// Resolve a token inside the same transaction as the authorized operation.
/// This only grants CLI access for the requested workspace.
pub(super) fn authorize(
    tx: &rusqlite::Transaction<'_>,
    workspace_id: &str,
    bearer: &str,
    now: OffsetDateTime,
) -> TeamResult<String> {
    let Some(secret) = bearer.strip_prefix(PREFIX) else {
        return Err(TeamError::Forbidden);
    };
    if secret.len() != 64 || !secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(TeamError::Forbidden);
    }
    let hash = Sha256::digest(bearer.as_bytes());
    let user_id: String = tx
        .query_row(
            "SELECT user_id FROM team_cli_tokens
         WHERE bearer_hash = ?1 AND workspace_id = ?2 AND expires_at > ?3",
            params![&hash[..], workspace_id, now.unix_timestamp()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(TeamError::Forbidden)?;
    membership::require(tx, workspace_id, &user_id, Role::Member)?;
    Ok(user_id)
}

/// Revoke one credential as its holder or a workspace Owner.
pub fn revoke(conn: &mut Connection, workspace_id: &str, actor: &str, id: Uuid) -> TeamResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    membership::require(&tx, workspace_id, actor, Role::Viewer)?;
    let id = id.to_string();
    let own = tx.execute(
        "DELETE FROM team_cli_tokens WHERE workspace_id = ?1 AND id = ?2 AND user_id = ?3",
        params![workspace_id, id, actor],
    )?;
    if own == 0 {
        membership::require(&tx, workspace_id, actor, Role::Owner)?;
        tx.execute(
            "DELETE FROM team_cli_tokens WHERE workspace_id = ?1 AND id = ?2",
            params![workspace_id, id],
        )?;
    }
    tx.commit()?;
    Ok(())
}
