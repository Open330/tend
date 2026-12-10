//! Team users, workspaces, memberships and invitations (opt-in team data).
//!
//! A Tend user is an internal `user_id` bound to one OIDC `(issuer, subject)`.
//! The email is kept for display and invitation matching only, so a changed
//! email never moves a membership. Each team workspace has an immutable id
//! apart from its name. A member holds exactly one [`Role`] per workspace.
//!
//! Invitations expire and are accepted once. Only the SHA-256 of the
//! invitation key is stored; the key itself is returned once by
//! [`create_invitation`]. Accepting needs an email the OIDC provider marked
//! verified ([`VerifiedEmail`]) that matches the invited address. Which
//! issuers are allowed is the caller's policy, checked before calling here.
//!
//! The last Owner of a workspace cannot be removed or demoted; ownership has
//! to be given to someone else first.
//!
//! Non-members get [`TeamError::Forbidden`] for every workspace-scoped call,
//! whether or not the workspace exists, so membership checks do not reveal
//! which workspaces exist.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use super::{TeamError, TeamResult};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS team_users (
    user_id TEXT PRIMARY KEY,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    email TEXT,
    created_at_ns INTEGER NOT NULL,
    UNIQUE (issuer, subject)
);
CREATE TABLE IF NOT EXISTS team_workspaces (
    workspace_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_by TEXT NOT NULL REFERENCES team_users (user_id),
    created_at_ns INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS team_memberships (
    workspace_id TEXT NOT NULL REFERENCES team_workspaces (workspace_id),
    user_id TEXT NOT NULL REFERENCES team_users (user_id),
    role TEXT NOT NULL CHECK (role IN ('viewer', 'member', 'owner')),
    created_at_ns INTEGER NOT NULL,
    PRIMARY KEY (workspace_id, user_id)
);
CREATE INDEX IF NOT EXISTS team_memberships_user
    ON team_memberships (user_id);
CREATE TABLE IF NOT EXISTS team_invitations (
    invitation_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES team_workspaces (workspace_id),
    email TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('viewer', 'member', 'owner')),
    key_sha256 TEXT NOT NULL UNIQUE,
    created_by TEXT NOT NULL REFERENCES team_users (user_id),
    created_at_ns INTEGER NOT NULL,
    expires_at_ns INTEGER NOT NULL,
    accepted_at_ns INTEGER,
    accepted_by TEXT REFERENCES team_users (user_id),
    revoked_at_ns INTEGER
);
CREATE INDEX IF NOT EXISTS team_invitations_workspace
    ON team_invitations (workspace_id, accepted_at_ns, revoked_at_ns);
";

const MAX_ISSUER_BYTES: usize = 512;
const MAX_SUBJECT_BYTES: usize = 255;
const MAX_EMAIL_BYTES: usize = 320;
const MAX_NAME_BYTES: usize = 128;
const MAX_ID_BYTES: usize = 64;
const INVITATION_KEY_PREFIX: &str = "tinv_";

/// A member's role in one workspace, ordered by authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// Reads the shared board.
    Viewer,
    /// Viewer, plus sharing Work, requesting reviews and deciding the
    /// reviews assigned to them.
    Member,
    /// Member, plus managing members and workspace settings.
    Owner,
}

impl Role {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Member => "member",
            Self::Owner => "owner",
        }
    }

    pub fn parse(raw: &str) -> TeamResult<Self> {
        match raw {
            "viewer" => Ok(Self::Viewer),
            "member" => Ok(Self::Member),
            "owner" => Ok(Self::Owner),
            _ => Err(TeamError::Invalid("unknown role")),
        }
    }
}

/// An email address the OIDC provider asserted as verified. The only way to
/// build one is from the ID token's `email` and `email_verified` claims, so
/// an unverified or missing address cannot accept an invitation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedEmail(String);

impl VerifiedEmail {
    /// `None` unless `email_verified` is exactly `true` and the address is
    /// well formed.
    #[must_use]
    pub fn from_claims(email: Option<&str>, email_verified: Option<bool>) -> Option<Self> {
        if email_verified != Some(true) {
            return None;
        }
        normalize_email(email?).ok().map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A signed-in OIDC identity, already validated by the login layer.
#[derive(Debug, Clone)]
pub struct OidcIdentity<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    /// Shown to teammates. Updated on every sign-in; never an identity key.
    pub email: Option<VerifiedEmail>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub user_id: String,
    pub email: Option<String>,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub workspace_id: String,
    pub name: String,
    pub role: Role,
}

/// Returned once by [`create_invitation`]. `key` is never stored.
#[derive(Debug, Clone)]
pub struct IssuedInvitation {
    pub invitation_id: String,
    pub key: String,
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingInvitation {
    pub invitation_id: String,
    pub email: String,
    pub role: Role,
    pub created_by: String,
    pub expires_at_ns: i64,
}

/// Creates the membership tables if missing and turns on foreign keys for
/// this connection.
pub fn init(conn: &Connection) -> TeamResult<()> {
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.execute_batch(SCHEMA)?;
    Ok(())
}

/// The user bound to `(issuer, subject)`, created on first sign-in. A
/// verified email replaces the stored display email; an unverified one is
/// ignored.
pub fn sign_in(
    conn: &mut Connection,
    identity: &OidcIdentity<'_>,
    now: OffsetDateTime,
) -> TeamResult<String> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user_id = upsert_user(&tx, identity, now)?;
    tx.commit()?;
    Ok(user_id)
}

/// Creates a workspace with `owner_user_id` as its first Owner.
pub fn create_workspace(
    conn: &mut Connection,
    owner_user_id: &str,
    name: &str,
    now: OffsetDateTime,
) -> TeamResult<String> {
    let name = bounded(name.trim(), MAX_NAME_BYTES, "workspace name")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !user_exists(&tx, owner_user_id)? {
        return Err(TeamError::NotFound);
    }
    let workspace_id = new_id("tw");
    let at = nanos(now)?;
    tx.execute(
        "INSERT INTO team_workspaces (workspace_id, name, created_by, created_at_ns)
         VALUES (?1, ?2, ?3, ?4)",
        params![workspace_id, name, owner_user_id, at],
    )?;
    tx.execute(
        "INSERT INTO team_memberships (workspace_id, user_id, role, created_at_ns)
         VALUES (?1, ?2, 'owner', ?3)",
        params![workspace_id, owner_user_id, at],
    )?;
    tx.commit()?;
    Ok(workspace_id)
}

/// The user's role in the workspace, `None` for a non-member.
pub fn role_of(conn: &Connection, workspace_id: &str, user_id: &str) -> TeamResult<Option<Role>> {
    conn.query_row(
        "SELECT role FROM team_memberships WHERE workspace_id = ?1 AND user_id = ?2",
        params![workspace_id, user_id],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|role| Role::parse(&role))
    .transpose()
}

/// `Ok` when the user holds at least `minimum` in the workspace, otherwise
/// [`TeamError::Forbidden`] (also for an unknown workspace or user).
pub fn require(
    conn: &Connection,
    workspace_id: &str,
    user_id: &str,
    minimum: Role,
) -> TeamResult<()> {
    match role_of(conn, workspace_id, user_id)? {
        Some(role) if role >= minimum => Ok(()),
        _ => Err(TeamError::Forbidden),
    }
}

/// Workspaces the user belongs to, by name.
pub fn workspaces_for(conn: &Connection, user_id: &str) -> TeamResult<Vec<Workspace>> {
    let mut statement = conn.prepare(
        "SELECT w.workspace_id, w.name, m.role
         FROM team_memberships m JOIN team_workspaces w USING (workspace_id)
         WHERE m.user_id = ?1 ORDER BY w.name, w.workspace_id",
    )?;
    let rows = statement.query_map(params![user_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    rows.map(|row| {
        let (workspace_id, name, role) = row?;
        Ok(Workspace {
            workspace_id,
            name,
            role: Role::parse(&role)?,
        })
    })
    .collect()
}

/// Members of the workspace; any member may list them.
pub fn list_members(conn: &Connection, workspace_id: &str, actor: &str) -> TeamResult<Vec<Member>> {
    require(conn, workspace_id, actor, Role::Viewer)?;
    let mut statement = conn.prepare(
        "SELECT m.user_id, u.email, m.role
         FROM team_memberships m JOIN team_users u USING (user_id)
         WHERE m.workspace_id = ?1 ORDER BY m.created_at_ns, m.user_id",
    )?;
    let rows = statement.query_map(params![workspace_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    rows.map(|row| {
        let (user_id, email, role) = row?;
        Ok(Member {
            user_id,
            email,
            role: Role::parse(&role)?,
        })
    })
    .collect()
}

/// Issues a one-time invitation for `email` (Owner only). `expires_at` must
/// be after `now`.
pub fn create_invitation(
    conn: &mut Connection,
    workspace_id: &str,
    actor: &str,
    email: &str,
    role: Role,
    expires_at: OffsetDateTime,
    now: OffsetDateTime,
) -> TeamResult<IssuedInvitation> {
    let email = normalize_email(email)?;
    if expires_at <= now {
        return Err(TeamError::Invalid(
            "invitation must expire after it is issued",
        ));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require(&tx, workspace_id, actor, Role::Owner)?;
    let invitation_id = new_id("ti");
    let key = format!(
        "{INVITATION_KEY_PREFIX}{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    tx.execute(
        "INSERT INTO team_invitations
         (invitation_id, workspace_id, email, role, key_sha256, created_by, created_at_ns, expires_at_ns)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            invitation_id,
            workspace_id,
            email,
            role.as_str(),
            key_digest(&key),
            actor,
            nanos(now)?,
            nanos(expires_at)?
        ],
    )?;
    tx.commit()?;
    Ok(IssuedInvitation {
        invitation_id,
        key,
        expires_at,
    })
}

/// Open (not accepted, revoked or expired) invitations (Owner only).
pub fn pending_invitations(
    conn: &Connection,
    workspace_id: &str,
    actor: &str,
    now: OffsetDateTime,
) -> TeamResult<Vec<PendingInvitation>> {
    require(conn, workspace_id, actor, Role::Owner)?;
    let mut statement = conn.prepare(
        "SELECT invitation_id, email, role, created_by, expires_at_ns FROM team_invitations
         WHERE workspace_id = ?1 AND accepted_at_ns IS NULL AND revoked_at_ns IS NULL
           AND expires_at_ns > ?2
         ORDER BY created_at_ns, invitation_id",
    )?;
    let rows = statement.query_map(params![workspace_id, nanos(now)?], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
        ))
    })?;
    rows.map(|row| {
        let (invitation_id, email, role, created_by, expires_at_ns) = row?;
        Ok(PendingInvitation {
            invitation_id,
            email,
            role: Role::parse(&role)?,
            created_by,
            expires_at_ns,
        })
    })
    .collect()
}

/// Revokes an open invitation (Owner only). Revoking an already revoked one
/// is a no-op; an accepted one is [`TeamError::Conflict`].
pub fn revoke_invitation(
    conn: &mut Connection,
    workspace_id: &str,
    actor: &str,
    invitation_id: &str,
    now: OffsetDateTime,
) -> TeamResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require(&tx, workspace_id, actor, Role::Owner)?;
    let state = tx
        .query_row(
            "SELECT accepted_at_ns, revoked_at_ns FROM team_invitations
             WHERE invitation_id = ?1 AND workspace_id = ?2",
            params![invitation_id, workspace_id],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()?
        .ok_or(TeamError::NotFound)?;
    match state {
        (Some(_), _) => return Err(TeamError::Conflict),
        (None, Some(_)) => {}
        (None, None) => {
            tx.execute(
                "UPDATE team_invitations SET revoked_at_ns = ?1 WHERE invitation_id = ?2",
                params![nanos(now)?, invitation_id],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Accepts an invitation by its key for the signed-in identity, binding the
/// membership to its `(issuer, subject)` user. Returns the workspace id and
/// the resulting role.
///
/// - Unknown key: [`TeamError::NotFound`].
/// - Revoked, expired, no verified email, or a verified email other than
///   the invited one: [`TeamError::Forbidden`].
/// - Already accepted by another user: [`TeamError::Conflict`]. A retry by
///   the user who accepted it returns the same result.
///
/// An existing member keeps a higher role; a lower one is raised to the
/// invited role.
pub fn accept_invitation(
    conn: &mut Connection,
    key: &str,
    identity: &OidcIdentity<'_>,
    now: OffsetDateTime,
) -> TeamResult<(String, Role)> {
    if !key.starts_with(INVITATION_KEY_PREFIX) || key.len() > 128 {
        return Err(TeamError::NotFound);
    }
    let at = nanos(now)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let invitation = tx
        .query_row(
            "SELECT invitation_id, workspace_id, email, role, expires_at_ns, accepted_by, revoked_at_ns
             FROM team_invitations WHERE key_sha256 = ?1",
            params![key_digest(key)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            },
        )
        .optional()?
        .ok_or(TeamError::NotFound)?;
    let (
        invitation_id,
        workspace_id,
        invited_email,
        role,
        expires_at_ns,
        accepted_by,
        revoked_at_ns,
    ) = invitation;
    let invited_role = Role::parse(&role)?;

    if let Some(accepted_by) = accepted_by {
        let caller = find_user(&tx, identity.issuer, identity.subject)?;
        if caller.as_deref() != Some(accepted_by.as_str()) {
            return Err(TeamError::Conflict);
        }
        let role = role_of(&tx, &workspace_id, &accepted_by)?.ok_or(TeamError::Forbidden)?;
        return Ok((workspace_id, role));
    }
    if revoked_at_ns.is_some() || expires_at_ns <= at {
        return Err(TeamError::Forbidden);
    }
    match &identity.email {
        Some(email) if email.as_str() == invited_email => {}
        _ => return Err(TeamError::Forbidden),
    }

    let user_id = upsert_user(&tx, identity, now)?;
    let existing = role_of(&tx, &workspace_id, &user_id)?;
    let role = existing.map_or(invited_role, |current| current.max(invited_role));
    match existing {
        None => {
            tx.execute(
                "INSERT INTO team_memberships (workspace_id, user_id, role, created_at_ns)
                 VALUES (?1, ?2, ?3, ?4)",
                params![workspace_id, user_id, role.as_str(), at],
            )?;
        }
        Some(current) if current != role => {
            tx.execute(
                "UPDATE team_memberships SET role = ?1 WHERE workspace_id = ?2 AND user_id = ?3",
                params![role.as_str(), workspace_id, user_id],
            )?;
        }
        Some(_) => {}
    }
    tx.execute(
        "UPDATE team_invitations SET accepted_at_ns = ?1, accepted_by = ?2 WHERE invitation_id = ?3",
        params![at, user_id, invitation_id],
    )?;
    tx.commit()?;
    Ok((workspace_id, role))
}

/// Changes a member's role (Owner only). Demoting the last Owner is
/// [`TeamError::Conflict`].
pub fn set_role(
    conn: &mut Connection,
    workspace_id: &str,
    actor: &str,
    target: &str,
    role: Role,
) -> TeamResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require(&tx, workspace_id, actor, Role::Owner)?;
    let current = role_of(&tx, workspace_id, target)?.ok_or(TeamError::NotFound)?;
    if current == role {
        return Ok(());
    }
    if current == Role::Owner && owner_count(&tx, workspace_id)? <= 1 {
        return Err(TeamError::Conflict);
    }
    tx.execute(
        "UPDATE team_memberships SET role = ?1 WHERE workspace_id = ?2 AND user_id = ?3",
        params![role.as_str(), workspace_id, target],
    )?;
    tx.commit()?;
    Ok(())
}

/// Removes a member. An Owner may remove anyone; any member may remove
/// themself (leave). Removing the last Owner is [`TeamError::Conflict`].
/// Access ends at the caller's next [`require`].
pub fn remove_member(
    conn: &mut Connection,
    workspace_id: &str,
    actor: &str,
    target: &str,
) -> TeamResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if actor == target {
        require(&tx, workspace_id, actor, Role::Viewer)?;
    } else {
        require(&tx, workspace_id, actor, Role::Owner)?;
    }
    let current = role_of(&tx, workspace_id, target)?.ok_or(TeamError::NotFound)?;
    if current == Role::Owner && owner_count(&tx, workspace_id)? <= 1 {
        return Err(TeamError::Conflict);
    }
    tx.execute(
        "DELETE FROM team_memberships WHERE workspace_id = ?1 AND user_id = ?2",
        params![workspace_id, target],
    )?;
    tx.commit()?;
    Ok(())
}

fn upsert_user(
    conn: &Connection,
    identity: &OidcIdentity<'_>,
    now: OffsetDateTime,
) -> TeamResult<String> {
    let issuer = bounded(identity.issuer, MAX_ISSUER_BYTES, "issuer")?;
    let subject = bounded(identity.subject, MAX_SUBJECT_BYTES, "subject")?;
    let email = identity.email.as_ref().map(VerifiedEmail::as_str);
    if let Some(user_id) = find_user(conn, issuer, subject)? {
        if let Some(email) = email {
            conn.execute(
                "UPDATE team_users SET email = ?1 WHERE user_id = ?2",
                params![email, user_id],
            )?;
        }
        return Ok(user_id);
    }
    let user_id = new_id("tu");
    conn.execute(
        "INSERT INTO team_users (user_id, issuer, subject, email, created_at_ns)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![user_id, issuer, subject, email, nanos(now)?],
    )?;
    Ok(user_id)
}

fn find_user(conn: &Connection, issuer: &str, subject: &str) -> TeamResult<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT user_id FROM team_users WHERE issuer = ?1 AND subject = ?2",
            params![issuer, subject],
            |row| row.get(0),
        )
        .optional()?)
}

fn user_exists(conn: &Connection, user_id: &str) -> TeamResult<bool> {
    if user_id.is_empty() || user_id.len() > MAX_ID_BYTES {
        return Ok(false);
    }
    Ok(conn
        .query_row(
            "SELECT 1 FROM team_users WHERE user_id = ?1",
            params![user_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn owner_count(conn: &Connection, workspace_id: &str) -> TeamResult<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM team_memberships WHERE workspace_id = ?1 AND role = 'owner'",
        params![workspace_id],
        |row| row.get(0),
    )?)
}

fn normalize_email(raw: &str) -> TeamResult<String> {
    let email = raw.trim().to_ascii_lowercase();
    let well_formed = email.len() <= MAX_EMAIL_BYTES
        && !email
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        });
    if well_formed {
        Ok(email)
    } else {
        Err(TeamError::Invalid("invalid email address"))
    }
}

fn bounded<'a>(value: &'a str, max: usize, what: &'static str) -> TeamResult<&'a str> {
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(TeamError::Invalid(what));
    }
    Ok(value)
}

fn key_digest(key: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(key.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn nanos(at: OffsetDateTime) -> TeamResult<i64> {
    i64::try_from(at.unix_timestamp_nanos())
        .map_err(|_| TeamError::Invalid("timestamp out of range"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;

    const ISSUER: &str = "https://login.example.com";

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap(); // idempotent
        conn
    }

    fn now() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap()
    }

    fn verified(email: &str) -> Option<VerifiedEmail> {
        VerifiedEmail::from_claims(Some(email), Some(true))
    }

    fn user(conn: &mut Connection, subject: &str, email: &str) -> String {
        let identity = OidcIdentity {
            issuer: ISSUER,
            subject,
            email: verified(email),
        };
        sign_in(conn, &identity, now()).unwrap()
    }

    fn invite(
        conn: &mut Connection,
        ws: &str,
        owner: &str,
        email: &str,
        role: Role,
    ) -> IssuedInvitation {
        create_invitation(
            conn,
            ws,
            owner,
            email,
            role,
            now() + Duration::days(7),
            now(),
        )
        .unwrap()
    }

    #[test]
    fn user_is_bound_to_issuer_and_subject_not_email() {
        let mut conn = db();
        let first = user(&mut conn, "alice", "alice@example.com");
        let renamed = user(&mut conn, "alice", "alice@new.example.com");
        assert_eq!(first, renamed);
        let other_issuer = sign_in(
            &mut conn,
            &OidcIdentity {
                issuer: "https://other.example.com",
                subject: "alice",
                email: None,
            },
            now(),
        )
        .unwrap();
        assert_ne!(first, other_issuer);
    }

    #[test]
    fn verified_email_requires_true_claim() {
        assert!(VerifiedEmail::from_claims(Some("a@example.com"), None).is_none());
        assert!(VerifiedEmail::from_claims(Some("a@example.com"), Some(false)).is_none());
        assert!(VerifiedEmail::from_claims(None, Some(true)).is_none());
        assert!(VerifiedEmail::from_claims(Some("not-an-email"), Some(true)).is_none());
        assert_eq!(
            VerifiedEmail::from_claims(Some(" A@Example.COM "), Some(true))
                .unwrap()
                .as_str(),
            "a@example.com"
        );
    }

    #[test]
    fn roles_gate_by_minimum_and_hide_other_workspaces() {
        let mut conn = db();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let outsider = user(&mut conn, "out", "out@example.com");
        let ws = create_workspace(&mut conn, &owner, "Team", now()).unwrap();
        require(&conn, &ws, &owner, Role::Owner).unwrap();
        assert!(matches!(
            require(&conn, &ws, &outsider, Role::Viewer),
            Err(TeamError::Forbidden)
        ));
        assert!(matches!(
            require(&conn, "tw_missing", &owner, Role::Viewer),
            Err(TeamError::Forbidden)
        ));
        assert!(matches!(
            list_members(&conn, &ws, &outsider),
            Err(TeamError::Forbidden)
        ));
        assert!(Role::Viewer < Role::Member && Role::Member < Role::Owner);
    }

    #[test]
    fn invitation_key_is_stored_only_as_digest_and_accepts_once() {
        let mut conn = db();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let ws = create_workspace(&mut conn, &owner, "Team", now()).unwrap();
        let issued = invite(&mut conn, &ws, &owner, "Bob@Example.com", Role::Member);

        let stored: String = conn
            .query_row("SELECT key_sha256 FROM team_invitations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_ne!(stored, issued.key);
        let dump: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM team_invitations WHERE instr(key_sha256 || email || invitation_id, ?1) > 0",
                params![issued.key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(dump, 0);

        let bob = OidcIdentity {
            issuer: ISSUER,
            subject: "bob",
            email: verified("bob@example.com"),
        };
        let (joined, role) = accept_invitation(&mut conn, &issued.key, &bob, now()).unwrap();
        assert_eq!((joined.as_str(), role), (ws.as_str(), Role::Member));
        // Retry by the same user is idempotent.
        assert_eq!(
            accept_invitation(&mut conn, &issued.key, &bob, now())
                .unwrap()
                .1,
            Role::Member
        );
        // Anyone else is refused, even with the same email under another subject.
        let mallory = OidcIdentity {
            issuer: ISSUER,
            subject: "mallory",
            email: verified("bob@example.com"),
        };
        assert!(matches!(
            accept_invitation(&mut conn, &issued.key, &mallory, now()),
            Err(TeamError::Conflict)
        ));
        assert!(matches!(
            accept_invitation(&mut conn, "tinv_unknown", &bob, now()),
            Err(TeamError::NotFound)
        ));
    }

    #[test]
    fn invitation_needs_matching_verified_email_and_open_state() {
        let mut conn = db();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let ws = create_workspace(&mut conn, &owner, "Team", now()).unwrap();

        let issued = invite(&mut conn, &ws, &owner, "carol@example.com", Role::Viewer);
        let unverified = OidcIdentity {
            issuer: ISSUER,
            subject: "carol",
            email: VerifiedEmail::from_claims(Some("carol@example.com"), Some(false)),
        };
        assert!(matches!(
            accept_invitation(&mut conn, &issued.key, &unverified, now()),
            Err(TeamError::Forbidden)
        ));
        let wrong = OidcIdentity {
            issuer: ISSUER,
            subject: "carol",
            email: verified("carol@other.example.com"),
        };
        assert!(matches!(
            accept_invitation(&mut conn, &issued.key, &wrong, now()),
            Err(TeamError::Forbidden)
        ));
        let late = now() + Duration::days(8);
        let carol = OidcIdentity {
            issuer: ISSUER,
            subject: "carol",
            email: verified("carol@example.com"),
        };
        assert!(matches!(
            accept_invitation(&mut conn, &issued.key, &carol, late),
            Err(TeamError::Forbidden)
        ));
        // A refused attempt binds nothing.
        assert_eq!(list_members(&conn, &ws, &owner).unwrap().len(), 1);

        revoke_invitation(&mut conn, &ws, &owner, &issued.invitation_id, now()).unwrap();
        assert!(matches!(
            accept_invitation(&mut conn, &issued.key, &carol, now()),
            Err(TeamError::Forbidden)
        ));
        assert!(pending_invitations(&conn, &ws, &owner, now())
            .unwrap()
            .is_empty());

        assert!(matches!(
            create_invitation(
                &mut conn,
                &ws,
                &owner,
                "x@example.com",
                Role::Member,
                now(),
                now()
            ),
            Err(TeamError::Invalid(_))
        ));
    }

    #[test]
    fn only_owners_manage_members_and_invitations() {
        let mut conn = db();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let ws = create_workspace(&mut conn, &owner, "Team", now()).unwrap();
        let issued = invite(&mut conn, &ws, &owner, "dave@example.com", Role::Member);
        let dave = OidcIdentity {
            issuer: ISSUER,
            subject: "dave",
            email: verified("dave@example.com"),
        };
        accept_invitation(&mut conn, &issued.key, &dave, now()).unwrap();
        let dave_id = user(&mut conn, "dave", "dave@example.com");

        assert!(matches!(
            create_invitation(
                &mut conn,
                &ws,
                &dave_id,
                "e@example.com",
                Role::Owner,
                now() + Duration::days(1),
                now()
            ),
            Err(TeamError::Forbidden)
        ));
        assert!(matches!(
            set_role(&mut conn, &ws, &dave_id, &dave_id, Role::Owner),
            Err(TeamError::Forbidden)
        ));
        assert!(matches!(
            remove_member(&mut conn, &ws, &dave_id, &owner),
            Err(TeamError::Forbidden)
        ));

        // Removal takes effect at the next check.
        remove_member(&mut conn, &ws, &owner, &dave_id).unwrap();
        assert!(matches!(
            require(&conn, &ws, &dave_id, Role::Viewer),
            Err(TeamError::Forbidden)
        ));
    }

    #[test]
    fn last_owner_cannot_leave_or_be_demoted_until_ownership_moves() {
        let mut conn = db();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let ws = create_workspace(&mut conn, &owner, "Team", now()).unwrap();
        assert!(matches!(
            remove_member(&mut conn, &ws, &owner, &owner),
            Err(TeamError::Conflict)
        ));
        assert!(matches!(
            set_role(&mut conn, &ws, &owner, &owner, Role::Member),
            Err(TeamError::Conflict)
        ));

        let issued = invite(&mut conn, &ws, &owner, "erin@example.com", Role::Member);
        let erin = OidcIdentity {
            issuer: ISSUER,
            subject: "erin",
            email: verified("erin@example.com"),
        };
        accept_invitation(&mut conn, &issued.key, &erin, now()).unwrap();
        let erin_id = user(&mut conn, "erin", "erin@example.com");
        set_role(&mut conn, &ws, &owner, &erin_id, Role::Owner).unwrap();

        remove_member(&mut conn, &ws, &owner, &owner).unwrap();
        assert_eq!(role_of(&conn, &ws, &owner).unwrap(), None);
        assert!(matches!(
            remove_member(&mut conn, &ws, &erin_id, &erin_id),
            Err(TeamError::Conflict)
        ));
        assert_eq!(
            workspaces_for(&conn, &erin_id).unwrap()[0].role,
            Role::Owner
        );
    }

    #[test]
    fn accepting_never_lowers_an_existing_role() {
        let mut conn = db();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let ws = create_workspace(&mut conn, &owner, "Team", now()).unwrap();
        let first = invite(&mut conn, &ws, &owner, "fay@example.com", Role::Member);
        let fay = OidcIdentity {
            issuer: ISSUER,
            subject: "fay",
            email: verified("fay@example.com"),
        };
        accept_invitation(&mut conn, &first.key, &fay, now()).unwrap();
        let second = invite(&mut conn, &ws, &owner, "fay@example.com", Role::Viewer);
        assert_eq!(
            accept_invitation(&mut conn, &second.key, &fay, now())
                .unwrap()
                .1,
            Role::Member
        );
    }
}
