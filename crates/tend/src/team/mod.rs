//! Storage and data boundaries for the opt-in team service.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior};

#[cfg(feature = "dashboard")]
pub mod http;
pub mod membership;
pub mod review;
pub mod share;
pub mod token;

const APPLICATION_ID: i32 = 0x5445_4e44;
const SCHEMA_VERSION: i32 = 2;

pub type TeamResult<T> = Result<T, TeamError>;

#[derive(Debug, thiserror::Error)]
pub enum TeamError {
    #[error("team storage: {0}")]
    Storage(#[from] rusqlite::Error),
    #[error("team permission denied")]
    Forbidden,
    #[error("team record not found")]
    NotFound,
    #[error("team record conflicts with an existing record")]
    Conflict,
    #[error("invalid team data: {0}")]
    Invalid(&'static str),
}

/// Open the dedicated team database. Initialize the schema atomically and
/// refuse to use a local Tend database or a newer team schema by mistake.
pub fn open(path: &Path) -> TeamResult<Connection> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "foreign_keys", true)?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection) -> TeamResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let app_id: i32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match (app_id, version) {
        (APPLICATION_ID, SCHEMA_VERSION) => {}
        (APPLICATION_ID, 1) => {
            review::init(&tx)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        (0, 0) => {
            let has_tables: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
                [],
                |row| row.get(0),
            )?;
            if has_tables {
                return Err(TeamError::Invalid("database contains a different schema"));
            }
            membership::init(&tx)?;
            share::init(&tx)?;
            token::init(&tx)?;
            review::init(&tx)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        _ => return Err(TeamError::Invalid("unsupported team database")),
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::WorkStage;
    use membership::{OidcIdentity, Role, VerifiedEmail};
    use share::{ShareableWorkFields, SourceCollision, WorkPreview, WorkSource};
    use time::{macros::datetime, Duration, OffsetDateTime};
    use uuid::Uuid;

    const NOW: OffsetDateTime = datetime!(2026-11-23 00:00 UTC);

    fn user(conn: &mut Connection, subject: &str, email: &str) -> String {
        membership::sign_in(
            conn,
            &OidcIdentity {
                issuer: "https://identity.example",
                subject,
                email: VerifiedEmail::from_claims(Some(email), Some(true)),
            },
            NOW,
        )
        .unwrap()
    }

    fn preview() -> WorkPreview {
        WorkPreview {
            source: WorkSource {
                instance_id: Uuid::new_v4(),
                workspace_id: "local".into(),
                work_id: "ENG-1".into(),
                created_at: NOW,
            },
            fields: ShareableWorkFields {
                title: Some("Review the implementation".into()),
                goal: None,
                local_stage: WorkStage::Queued,
                run_state: None,
            },
        }
    }

    #[test]
    fn opens_the_same_team_database_twice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team.sqlite3");
        open(&path).unwrap();
        open(&path).unwrap();
    }

    #[test]
    fn opens_a_v1_backup_with_the_existing_work_and_adds_v2_reviews() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v1.sqlite3");
        let backup = dir.path().join("restored.sqlite3");
        let mut v1 = Connection::open(&path).unwrap();
        membership::init(&v1).unwrap();
        share::init(&v1).unwrap();
        token::init(&v1).unwrap();
        v1.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        v1.pragma_update(None, "user_version", 1).unwrap();
        let owner = user(&mut v1, "owner", "owner@example.com");
        let ws = membership::create_workspace(&mut v1, &owner, "Team", NOW).unwrap();
        let id = share::publish(
            &mut v1,
            &ws,
            &owner,
            preview(),
            SourceCollision::Reject,
            NOW,
        )
        .unwrap();
        v1.execute("UPDATE team_shared_works SET body = json_remove(body, '$.revision', '$.assignee', '$.updated_by', '$.updated_at', '$.run_posted_by', '$.run_posted_at')", []).unwrap();
        v1.execute("VACUUM INTO ?1", [backup.to_str().unwrap()])
            .unwrap();
        let mut restored = open(&backup).unwrap();
        assert_eq!(
            share::get(&mut restored, &ws, &owner, id).unwrap().revision,
            0
        );
        assert!(review::list(&mut restored, &ws, &owner, id)
            .unwrap()
            .is_empty());
        assert_eq!(
            restored
                .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn restores_review_decisions_and_their_local_reference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team.sqlite3");
        let backup = dir.path().join("backup.sqlite3");
        let mut conn = open(&path).unwrap();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let ws = membership::create_workspace(&mut conn, &owner, "Team", NOW).unwrap();
        let reviewer = user(&mut conn, "reviewer", "reviewer@example.com");
        conn.execute("INSERT INTO team_memberships (workspace_id, user_id, role, created_at_ns) VALUES (?1, ?2, 'member', 0)", rusqlite::params![ws, reviewer]).unwrap();
        let work = share::publish(
            &mut conn,
            &ws,
            &owner,
            preview(),
            SourceCollision::Reject,
            NOW,
        )
        .unwrap();
        let reference = review::LocalReviewSource {
            id: "rv_original".into(),
            generation: 2,
        };
        let id = review::request(
            &mut conn,
            &ws,
            &owner,
            work,
            review::NewReview {
                id: Uuid::new_v4(),
                reviewer: reviewer.clone(),
                summary: "Ready".into(),
                evidence: None,
                local_review: Some(reference.clone()),
            },
            NOW,
        )
        .unwrap();
        review::decide(
            &mut conn,
            &ws,
            &reviewer,
            id,
            review::Decision::Approved,
            "Verified",
            NOW,
        )
        .unwrap();
        conn.execute("VACUUM INTO ?1", [backup.to_str().unwrap()])
            .unwrap();
        drop(conn);
        let mut restored = open(&backup).unwrap();
        let history = review::list(&mut restored, &ws, &owner, work).unwrap();
        assert_eq!(history[0].id, id);
        assert_eq!(history[0].decision, Some(review::Decision::Approved));
        assert_eq!(history[0].decided_by.as_deref(), Some(reviewer.as_str()));
        assert_eq!(history[0].reason.as_deref(), Some("Verified"));
        assert_eq!(history[0].local_review, Some(reference));
    }

    #[test]
    fn does_not_migrate_a_database_owned_by_local_tend() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reviews.sqlite3");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE review_items (id TEXT PRIMARY KEY)")
            .unwrap();
        assert!(matches!(open(&path), Err(TeamError::Invalid(_))));
        assert_eq!(
            conn.pragma_query_value(None, "application_id", |row| row.get::<_, i32>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn publish_is_idempotent_and_recreated_work_needs_an_explicit_choice() {
        let mut conn = open(Path::new(":memory:")).unwrap();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let workspace = membership::create_workspace(&mut conn, &owner, "Team", NOW).unwrap();
        let other = membership::create_workspace(&mut conn, &owner, "Other", NOW).unwrap();
        let input = preview();
        let publish = |conn: &mut Connection, work, collision| {
            share::publish(conn, &workspace, &owner, work, collision, NOW)
        };
        let original = publish(&mut conn, input.clone(), SourceCollision::Reject).unwrap();
        assert_eq!(
            publish(&mut conn, input.clone(), SourceCollision::Reject).unwrap(),
            original
        );

        let mut recreated = input;
        recreated.source.created_at += Duration::seconds(1);
        assert!(matches!(
            publish(&mut conn, recreated.clone(), SourceCollision::Reject),
            Err(TeamError::Conflict)
        ));
        assert!(matches!(
            publish(
                &mut conn,
                recreated.clone(),
                SourceCollision::AttachTo(Uuid::new_v4())
            ),
            Err(TeamError::Conflict)
        ));
        assert_eq!(
            publish(
                &mut conn,
                recreated.clone(),
                SourceCollision::AttachTo(original)
            )
            .unwrap(),
            original
        );

        recreated.source.created_at += Duration::seconds(1);
        assert_ne!(
            publish(&mut conn, recreated, SourceCollision::CreateNew).unwrap(),
            original
        );
        assert_eq!(share::list(&mut conn, &workspace, &owner).unwrap().len(), 2);
        assert!(matches!(
            share::get(&mut conn, &other, &owner, original),
            Err(TeamError::NotFound)
        ));
        let outsider = user(&mut conn, "outsider", "outsider@example.com");
        assert!(matches!(
            share::list(&mut conn, &workspace, &outsider),
            Err(TeamError::Forbidden)
        ));
    }

    #[test]
    fn cli_token_rejects_wrong_workspace_expiry_and_removed_members() {
        let mut conn = open(Path::new(":memory:")).unwrap();
        let owner = user(&mut conn, "owner", "owner@example.com");
        let workspace = membership::create_workspace(&mut conn, &owner, "Team", NOW).unwrap();
        let other = membership::create_workspace(&mut conn, &owner, "Other", NOW).unwrap();
        let member = user(&mut conn, "member", "member@example.com");
        conn.execute(
            "INSERT INTO team_memberships (workspace_id, user_id, role, created_at_ns)
             VALUES (?1, ?2, ?3, 0)",
            rusqlite::params![workspace, member, Role::Member.as_str()],
        )
        .unwrap();
        let issued = token::issue(&mut conn, &workspace, &member, NOW).unwrap();
        let input = preview();
        let publish = |conn: &mut Connection, target, at| {
            share::publish_with_token(
                conn,
                target,
                &issued.bearer,
                input.clone(),
                SourceCollision::Reject,
                at,
            )
        };
        assert!(matches!(
            publish(&mut conn, &other, NOW),
            Err(TeamError::Forbidden)
        ));
        assert!(matches!(
            publish(&mut conn, &workspace, issued.expires_at),
            Err(TeamError::Forbidden)
        ));
        let id = publish(&mut conn, &workspace, NOW).unwrap();
        assert_eq!(
            share::get(&mut conn, &workspace, &owner, id)
                .unwrap()
                .published_by,
            member
        );

        membership::remove_member(&mut conn, &workspace, &owner, &member).unwrap();
        assert!(matches!(
            publish(&mut conn, &workspace, NOW),
            Err(TeamError::Forbidden)
        ));
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM team_cli_tokens", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let own = token::issue(&mut conn, &workspace, &owner, NOW).unwrap();
        token::revoke(&mut conn, &workspace, &owner, own.id).unwrap();
        assert!(matches!(
            share::publish_with_token(
                &mut conn,
                &workspace,
                &own.bearer,
                input,
                SourceCollision::Reject,
                NOW
            ),
            Err(TeamError::Forbidden)
        ));
    }

    #[test]
    fn share_input_rejects_fields_outside_the_publication_contract() {
        let mut wire = serde_json::to_value(preview()).unwrap();
        wire["prompt"] = serde_json::json!("private agent prompt");
        assert!(serde_json::from_value::<WorkPreview>(wire).is_err());
    }
}
