//! Team review requests on shared Work. A review has exactly one decision,
//! recorded once with its actor, reason and time, and never rewritten.

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use super::membership::{self, Role};
use super::{TeamError, TeamResult};

const MAX_SUMMARY: usize = 2_000;
const MAX_EVIDENCE: usize = 8_000;
const MAX_REASON: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approved,
    ChangesRequested,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "approved" => Some(Self::Approved),
            "changes_requested" => Some(Self::ChangesRequested),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkReview {
    pub id: Uuid,
    pub work_id: Uuid,
    pub requester: String,
    pub reviewer: String,
    pub summary: String,
    pub evidence: Option<String>,
    pub local_review: Option<LocalReviewSource>,
    #[serde(with = "time::serde::rfc3339")]
    pub requested_at: OffsetDateTime,
    pub decision: Option<Decision>,
    pub decided_by: Option<String>,
    pub reason: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub decided_at: Option<OffsetDateTime>,
}

/// A review request. `id` is chosen by the caller so a retry is idempotent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewReview {
    pub id: Uuid,
    pub reviewer: String,
    pub summary: String,
    pub evidence: Option<String>,
    pub local_review: Option<LocalReviewSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalReviewSource {
    pub id: String,
    pub generation: u64,
}

pub(super) fn init(conn: &Connection) -> TeamResult<()> {
    conn.execute_batch(
        "CREATE TABLE team_work_reviews (
            id TEXT PRIMARY KEY NOT NULL,
            workspace_id TEXT NOT NULL,
            work_id TEXT NOT NULL,
            requester TEXT NOT NULL REFERENCES team_users (user_id),
            reviewer TEXT NOT NULL REFERENCES team_users (user_id),
            original_reviewer TEXT NOT NULL REFERENCES team_users (user_id),
            summary TEXT NOT NULL,
            evidence TEXT,
            local_review_id TEXT,
            local_review_generation INTEGER,
            requested_at_ns INTEGER NOT NULL,
            decision TEXT CHECK (decision IN ('approved', 'changes_requested')),
            decided_by TEXT REFERENCES team_users (user_id),
            reason TEXT,
            decided_at_ns INTEGER,
            CHECK ((decision IS NULL) = (decided_by IS NULL)
               AND (decision IS NULL) = (decided_at_ns IS NULL)
               AND (decision IS NOT NULL OR reason IS NULL)),
            CHECK ((local_review_id IS NULL) = (local_review_generation IS NULL)),
            FOREIGN KEY (workspace_id, work_id) REFERENCES team_shared_works (workspace_id, id)
        );
        CREATE UNIQUE INDEX team_work_reviews_one_pending
            ON team_work_reviews (workspace_id, work_id) WHERE decision IS NULL;
        CREATE INDEX team_work_reviews_work
            ON team_work_reviews (workspace_id, work_id, requested_at_ns);
        CREATE INDEX team_work_reviews_inbox
            ON team_work_reviews (workspace_id, reviewer) WHERE decision IS NULL;
        CREATE TRIGGER team_work_reviews_decided_is_final
            BEFORE UPDATE ON team_work_reviews WHEN OLD.decision IS NOT NULL
            BEGIN SELECT RAISE(ABORT, 'team review decision is final'); END;
        CREATE TRIGGER team_work_reviews_identity_is_fixed
            BEFORE UPDATE OF id, workspace_id, work_id, requester, original_reviewer, summary,
                evidence, requested_at_ns, local_review_id, local_review_generation
            ON team_work_reviews
            BEGIN SELECT RAISE(ABORT, 'team review request is immutable'); END;
        CREATE TRIGGER team_work_reviews_no_delete
            BEFORE DELETE ON team_work_reviews
            BEGIN SELECT RAISE(ABORT, 'team reviews are append-only'); END;",
    )?;
    Ok(())
}

const COLUMNS: &str = "id, work_id, requester, reviewer, summary, evidence, requested_at_ns,
                       decision, decided_by, reason, decided_at_ns, local_review_id, local_review_generation";

/// Reviews of one shared Work, newest first. Any member may read them.
pub fn list(
    conn: &mut Connection,
    workspace: &str,
    actor: &str,
    work: Uuid,
) -> TeamResult<Vec<WorkReview>> {
    let tx = conn.transaction()?;
    membership::require(&tx, workspace, actor, Role::Viewer)?;
    let reviews = list_in(&tx, workspace, work)?;
    tx.commit()?;
    Ok(reviews)
}

/// Same as [`list`] for a CLI token scoped to `workspace`.
pub fn list_with_token(
    conn: &mut Connection,
    workspace: &str,
    bearer: &str,
    work: Uuid,
    now: OffsetDateTime,
) -> TeamResult<Vec<WorkReview>> {
    let tx = conn.transaction()?;
    super::token::authorize(&tx, workspace, bearer, now)?;
    let reviews = list_in(&tx, workspace, work)?;
    tx.commit()?;
    Ok(reviews)
}

/// Pending reviews assigned to the actor, newest first.
pub fn inbox(conn: &mut Connection, workspace: &str, actor: &str) -> TeamResult<Vec<WorkReview>> {
    let tx = conn.transaction()?;
    membership::require(&tx, workspace, actor, Role::Viewer)?;
    let reviews = {
        let mut stmt = tx.prepare(&format!(
            "SELECT {COLUMNS} FROM team_work_reviews
             WHERE workspace_id = ?1 AND reviewer = ?2 AND decision IS NULL
             ORDER BY requested_at_ns DESC, id DESC"
        ))?;
        let rows = stmt.query_map(params![workspace, actor], read_row)?;
        rows.map(|row| row?).collect::<TeamResult<Vec<_>>>()?
    };
    tx.commit()?;
    Ok(reviews)
}

/// Ask a member to review shared Work. Repeating the same request with the
/// same id returns that id; anything else while a review is pending conflicts.
pub fn request(
    conn: &mut Connection,
    workspace: &str,
    actor: &str,
    work: Uuid,
    input: NewReview,
    now: OffsetDateTime,
) -> TeamResult<Uuid> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    membership::require(&tx, workspace, actor, Role::Member)?;
    let id = request_in(&tx, workspace, actor, work, input, now)?;
    tx.commit()?;
    Ok(id)
}

pub fn request_with_token(
    conn: &mut Connection,
    workspace: &str,
    bearer: &str,
    work: Uuid,
    source: &super::share::WorkSource,
    input: NewReview,
    now: OffsetDateTime,
) -> TeamResult<Uuid> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = super::token::authorize(&tx, workspace, bearer, now)?;
    super::share::require_source(&tx, workspace, work, source)?;
    if input.local_review.is_none() {
        return Err(TeamError::Invalid("local review reference is required"));
    }
    let id = request_in(&tx, workspace, &actor, work, input, now)?;
    tx.commit()?;
    Ok(id)
}

fn request_in(
    tx: &Transaction<'_>,
    workspace: &str,
    actor: &str,
    work: Uuid,
    input: NewReview,
    now: OffsetDateTime,
) -> TeamResult<Uuid> {
    let summary = clean_text(&input.summary, MAX_SUMMARY, "review summary")?;
    let evidence = match input.evidence.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) => Some(clean_text(text, MAX_EVIDENCE, "review evidence")?),
    };
    if input.id.is_nil() {
        return Err(TeamError::Invalid("review ID is required"));
    }
    if input.local_review.as_ref().is_some_and(|source| {
        source.id.is_empty()
            || source.id.len() > 128
            || !source
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || source.generation == 0
            || i64::try_from(source.generation).is_err()
    }) {
        return Err(TeamError::Invalid("invalid local review reference"));
    }

    if let Some(existing) = get_by_id(tx, &input.id)? {
        let same = existing.workspace == workspace
            && existing.review.work_id == work
            && existing.review.requester == actor
            && existing.original_reviewer == input.reviewer
            && existing.review.summary == summary
            && existing.review.evidence == evidence
            && existing.review.local_review == input.local_review;
        return if same {
            Ok(input.id)
        } else {
            Err(TeamError::Conflict)
        };
    }

    let work_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM team_shared_works WHERE workspace_id = ?1 AND id = ?2)",
        params![workspace, work.to_string()],
        |row| row.get(0),
    )?;
    if !work_exists {
        return Err(TeamError::NotFound);
    }
    check_reviewer(tx, workspace, actor, &input.reviewer)?;
    let pending: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM team_work_reviews
         WHERE workspace_id = ?1 AND work_id = ?2 AND decision IS NULL)",
        params![workspace, work.to_string()],
        |row| row.get(0),
    )?;
    if pending {
        return Err(TeamError::Conflict);
    }
    tx.execute(
        "INSERT INTO team_work_reviews
         (id, workspace_id, work_id, requester, reviewer, original_reviewer, summary, evidence, requested_at_ns,
          local_review_id, local_review_generation)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            input.id.to_string(),
            workspace,
            work.to_string(),
            actor,
            input.reviewer,
            summary,
            evidence,
            to_ns(now)?,
            input.local_review.as_ref().map(|source| source.id.as_str()),
            input.local_review.as_ref().map(|source| source.generation),
        ],
    )?;
    Ok(input.id)
}

/// Record the assigned reviewer's decision. Repeating the same decision and
/// reason is a no-op; a different one conflicts, because decisions are final.
pub fn decide(
    conn: &mut Connection,
    workspace: &str,
    actor: &str,
    id: Uuid,
    decision: Decision,
    reason: &str,
    now: OffsetDateTime,
) -> TeamResult<()> {
    let reason = match reason.trim() {
        "" => None,
        text => Some(clean_text(text, MAX_REASON, "review reason")?),
    };
    if decision == Decision::ChangesRequested && reason.is_none() {
        return Err(TeamError::Invalid("requesting changes needs a reason"));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    membership::require(&tx, workspace, actor, Role::Member)?;
    let review = get_in(&tx, workspace, &id)?;
    if review.reviewer != actor {
        return Err(TeamError::Forbidden);
    }
    if let Some(existing) = review.decision {
        return if existing == decision && review.reason == reason {
            Ok(())
        } else {
            Err(TeamError::Conflict)
        };
    }
    tx.execute(
        "UPDATE team_work_reviews
         SET decision = ?1, decided_by = ?2, reason = ?3, decided_at_ns = ?4
         WHERE workspace_id = ?5 AND id = ?6 AND decision IS NULL",
        params![
            decision.as_str(),
            actor,
            reason,
            to_ns(now)?,
            workspace,
            id.to_string()
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Move a pending review to another member. Owners only.
pub fn reassign(
    conn: &mut Connection,
    workspace: &str,
    actor: &str,
    id: Uuid,
    reviewer: &str,
) -> TeamResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    membership::require(&tx, workspace, actor, Role::Owner)?;
    let review = get_in(&tx, workspace, &id)?;
    if review.decision.is_some() {
        return Err(TeamError::Conflict);
    }
    if review.reviewer == reviewer {
        return Ok(());
    }
    check_reviewer(&tx, workspace, &review.requester, reviewer)?;
    tx.execute(
        "UPDATE team_work_reviews SET reviewer = ?1
         WHERE workspace_id = ?2 AND id = ?3 AND decision IS NULL",
        params![reviewer, workspace, id.to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

/// The reviewer must be a Member or Owner of the workspace other than the
/// requester; a Viewer cannot decide and self-review proves nothing.
fn check_reviewer(
    tx: &Transaction<'_>,
    workspace: &str,
    requester: &str,
    reviewer: &str,
) -> TeamResult<()> {
    if reviewer == requester {
        return Err(TeamError::Invalid(
            "reviewer must differ from the requester",
        ));
    }
    match membership::role_of(tx, workspace, reviewer)? {
        Some(role) if role >= Role::Member => Ok(()),
        _ => Err(TeamError::Invalid("reviewer must be a workspace member")),
    }
}

fn list_in(tx: &Transaction<'_>, workspace: &str, work: Uuid) -> TeamResult<Vec<WorkReview>> {
    let work_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM team_shared_works WHERE workspace_id = ?1 AND id = ?2)",
        params![workspace, work.to_string()],
        |row| row.get(0),
    )?;
    if !work_exists {
        return Err(TeamError::NotFound);
    }
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM team_work_reviews
         WHERE workspace_id = ?1 AND work_id = ?2
         ORDER BY requested_at_ns DESC, id DESC"
    ))?;
    let rows = stmt.query_map(params![workspace, work.to_string()], read_row)?;
    rows.map(|row| row?).collect()
}

fn get_in(tx: &Transaction<'_>, workspace: &str, id: &Uuid) -> TeamResult<WorkReview> {
    match get_by_id(tx, id)? {
        Some(found) if found.workspace == workspace => Ok(found.review),
        _ => Err(TeamError::NotFound),
    }
}

struct Located {
    workspace: String,
    original_reviewer: String,
    review: WorkReview,
}

fn get_by_id(tx: &Transaction<'_>, id: &Uuid) -> TeamResult<Option<Located>> {
    tx.query_row(
        &format!("SELECT {COLUMNS}, workspace_id, original_reviewer FROM team_work_reviews WHERE id = ?1"),
        [id.to_string()],
        |row| Ok((read_row(row)?, row.get::<_, String>(13)?, row.get::<_, String>(14)?)),
    )
    .optional()?
    .map(|(review, workspace, original_reviewer)| {
        Ok(Located {
            workspace,
            original_reviewer,
            review: review?,
        })
    })
    .transpose()
}

/// Row decoding returns a nested result so invalid stored values surface as
/// team storage errors instead of panics.
fn read_row(row: &Row<'_>) -> rusqlite::Result<TeamResult<WorkReview>> {
    let id: String = row.get(0)?;
    let work_id: String = row.get(1)?;
    let requested_at_ns: i64 = row.get(6)?;
    let decision: Option<String> = row.get(7)?;
    let decided_at_ns: Option<i64> = row.get(10)?;
    let requester = row.get(2)?;
    let reviewer = row.get(3)?;
    let summary = row.get(4)?;
    let evidence = row.get(5)?;
    let decided_by = row.get(8)?;
    let reason = row.get(9)?;
    let local_id: Option<String> = row.get(11)?;
    let generation: Option<u64> = row.get(12)?;
    Ok((|| {
        Ok(WorkReview {
            id: parse_uuid(&id)?,
            work_id: parse_uuid(&work_id)?,
            requester,
            reviewer,
            summary,
            evidence,
            local_review: local_id
                .zip(generation)
                .map(|(id, generation)| LocalReviewSource { id, generation }),
            requested_at: from_ns(requested_at_ns)?,
            decision: decision
                .map(|value| Decision::parse(&value).ok_or(TeamError::Invalid("stored decision")))
                .transpose()?,
            decided_by,
            reason,
            decided_at: decided_at_ns.map(from_ns).transpose()?,
        })
    })())
}

fn clean_text(text: &str, max: usize, what: &'static str) -> TeamResult<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > max {
        return Err(TeamError::Invalid(what));
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(TeamError::Invalid(what));
    }
    Ok(text.to_owned())
}

fn to_ns(at: OffsetDateTime) -> TeamResult<i64> {
    i64::try_from(at.unix_timestamp_nanos()).map_err(|_| TeamError::Invalid("timestamp range"))
}

fn from_ns(ns: i64) -> TeamResult<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ns))
        .map_err(|_| TeamError::Invalid("stored timestamp"))
}

fn parse_uuid(value: &str) -> TeamResult<Uuid> {
    Uuid::parse_str(value).map_err(|_| TeamError::Invalid("stored id"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::membership::{OidcIdentity, VerifiedEmail};
    use crate::team::share::{self, ShareableWorkFields, SourceCollision, WorkPreview, WorkSource};
    use crate::work::WorkStage;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-11-26 00:00 UTC);

    struct Fixture {
        conn: Connection,
        ws: String,
        owner: String,
        member: String,
        viewer: String,
        work: Uuid,
    }

    fn user(conn: &mut Connection, subject: &str) -> String {
        membership::sign_in(
            conn,
            &OidcIdentity {
                issuer: "https://identity.example",
                subject,
                email: VerifiedEmail::from_claims(
                    Some(&format!("{subject}@example.com")),
                    Some(true),
                ),
            },
            NOW,
        )
        .unwrap()
    }

    fn add(conn: &Connection, ws: &str, user: &str, role: Role) {
        conn.execute(
            "INSERT INTO team_memberships (workspace_id, user_id, role, created_at_ns)
             VALUES (?1, ?2, ?3, 0)",
            params![ws, user, role.as_str()],
        )
        .unwrap();
    }

    fn publish(conn: &mut Connection, ws: &str, actor: &str, key: &str) -> Uuid {
        let preview = WorkPreview {
            source: WorkSource {
                instance_id: Uuid::new_v4(),
                workspace_id: "local".into(),
                work_id: key.into(),
                created_at: NOW,
            },
            fields: ShareableWorkFields {
                title: Some("Work".into()),
                goal: None,
                local_stage: WorkStage::Queued,
                run_state: None,
            },
        };
        share::publish(conn, ws, actor, preview, SourceCollision::Reject, NOW).unwrap()
    }

    fn fixture() -> Fixture {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        membership::init(&conn).unwrap();
        share::init(&conn).unwrap();
        crate::team::token::init(&conn).unwrap();
        init(&conn).unwrap();
        let owner = user(&mut conn, "owner");
        let member = user(&mut conn, "member");
        let viewer = user(&mut conn, "viewer");
        let ws = membership::create_workspace(&mut conn, &owner, "Team", NOW).unwrap();
        add(&conn, &ws, &member, Role::Member);
        add(&conn, &ws, &viewer, Role::Viewer);
        let work = publish(&mut conn, &ws, &member, "ENG-1");
        Fixture {
            conn,
            ws,
            owner,
            member,
            viewer,
            work,
        }
    }

    fn new(reviewer: &str) -> NewReview {
        NewReview {
            id: Uuid::new_v4(),
            reviewer: reviewer.into(),
            summary: "Please review".into(),
            evidence: Some("tests pass".into()),
            local_review: None,
        }
    }

    #[test]
    fn request_is_idempotent_and_allows_one_pending_review() {
        let mut f = fixture();
        let input = new(&f.owner);
        let id = request(&mut f.conn, &f.ws, &f.member, f.work, input.clone(), NOW).unwrap();
        assert_eq!(
            request(&mut f.conn, &f.ws, &f.member, f.work, input.clone(), NOW).unwrap(),
            id
        );
        let mut changed = input.clone();
        changed.summary = "Different".into();
        assert!(matches!(
            request(&mut f.conn, &f.ws, &f.member, f.work, changed, NOW),
            Err(TeamError::Conflict)
        ));
        assert!(matches!(
            request(&mut f.conn, &f.ws, &f.member, f.work, new(&f.owner), NOW),
            Err(TeamError::Conflict)
        ));
        let inbox_items = inbox(&mut f.conn, &f.ws, &f.owner).unwrap();
        assert_eq!(inbox_items.len(), 1);
        assert_eq!(inbox_items[0].requester, f.member);
        assert!(inbox(&mut f.conn, &f.ws, &f.member).unwrap().is_empty());
    }

    #[test]
    fn request_checks_roles_reviewer_and_work() {
        let mut f = fixture();
        assert!(matches!(
            request(&mut f.conn, &f.ws, &f.viewer, f.work, new(&f.owner), NOW),
            Err(TeamError::Forbidden)
        ));
        for reviewer in [&f.member, &f.viewer, &"nobody".to_string()] {
            assert!(matches!(
                request(&mut f.conn, &f.ws, &f.member, f.work, new(reviewer), NOW),
                Err(TeamError::Invalid(_))
            ));
        }
        assert!(matches!(
            request(
                &mut f.conn,
                &f.ws,
                &f.member,
                Uuid::new_v4(),
                new(&f.owner),
                NOW
            ),
            Err(TeamError::NotFound)
        ));
        let mut blank = new(&f.owner);
        blank.summary = "  ".into();
        assert!(matches!(
            request(&mut f.conn, &f.ws, &f.member, f.work, blank, NOW),
            Err(TeamError::Invalid(_))
        ));
        let outsider = user(&mut f.conn, "outsider");
        assert!(matches!(
            list(&mut f.conn, &f.ws, &outsider, f.work),
            Err(TeamError::Forbidden)
        ));
    }

    #[test]
    fn decision_is_single_final_and_limited_to_the_reviewer() {
        let mut f = fixture();
        let id = request(&mut f.conn, &f.ws, &f.member, f.work, new(&f.owner), NOW).unwrap();
        for actor in [&f.member, &f.viewer] {
            assert!(matches!(
                decide(&mut f.conn, &f.ws, actor, id, Decision::Approved, "", NOW),
                Err(TeamError::Forbidden)
            ));
        }
        assert!(matches!(
            decide(
                &mut f.conn,
                &f.ws,
                &f.owner,
                id,
                Decision::ChangesRequested,
                " ",
                NOW
            ),
            Err(TeamError::Invalid(_))
        ));
        let later = NOW + time::Duration::minutes(5);
        decide(
            &mut f.conn,
            &f.ws,
            &f.owner,
            id,
            Decision::Approved,
            "ok",
            later,
        )
        .unwrap();
        decide(
            &mut f.conn,
            &f.ws,
            &f.owner,
            id,
            Decision::Approved,
            " ok ",
            NOW,
        )
        .unwrap();
        assert!(matches!(
            decide(
                &mut f.conn,
                &f.ws,
                &f.owner,
                id,
                Decision::Approved,
                "other",
                NOW
            ),
            Err(TeamError::Conflict)
        ));
        assert!(matches!(
            decide(
                &mut f.conn,
                &f.ws,
                &f.owner,
                id,
                Decision::ChangesRequested,
                "ok",
                NOW
            ),
            Err(TeamError::Conflict)
        ));
        let reviews = list(&mut f.conn, &f.ws, &f.viewer, f.work).unwrap();
        assert_eq!(reviews.len(), 1);
        let review = &reviews[0];
        assert_eq!(review.decision, Some(Decision::Approved));
        assert_eq!(review.decided_by.as_deref(), Some(f.owner.as_str()));
        assert_eq!(review.reason.as_deref(), Some("ok"));
        assert_eq!(review.decided_at, Some(later));
        assert!(inbox(&mut f.conn, &f.ws, &f.owner).unwrap().is_empty());

        // The database itself refuses to rewrite or delete a decided review.
        assert!(f
            .conn
            .execute("UPDATE team_work_reviews SET reason = 'x'", [])
            .is_err());
        assert!(f.conn.execute("DELETE FROM team_work_reviews", []).is_err());

        // A new review may follow a decided one; the list is newest first.
        let second = request(&mut f.conn, &f.ws, &f.member, f.work, new(&f.owner), later).unwrap();
        let reviews = list(&mut f.conn, &f.ws, &f.member, f.work).unwrap();
        assert_eq!(
            reviews.iter().map(|r| r.id).collect::<Vec<_>>(),
            [second, id]
        );
    }

    #[test]
    fn reassign_is_owner_only_and_pending_only() {
        let mut f = fixture();
        let second = user(&mut f.conn, "second");
        add(&f.conn, &f.ws, &second, Role::Member);
        let original = new(&f.owner);
        let id = request(&mut f.conn, &f.ws, &f.member, f.work, original.clone(), NOW).unwrap();
        assert!(matches!(
            reassign(&mut f.conn, &f.ws, &f.member, id, &second),
            Err(TeamError::Forbidden)
        ));
        assert!(matches!(
            reassign(&mut f.conn, &f.ws, &f.owner, id, &f.member),
            Err(TeamError::Invalid(_))
        ));
        assert!(matches!(
            reassign(&mut f.conn, &f.ws, &f.owner, Uuid::new_v4(), &second),
            Err(TeamError::NotFound)
        ));
        reassign(&mut f.conn, &f.ws, &f.owner, id, &second).unwrap();
        assert_eq!(
            request(&mut f.conn, &f.ws, &f.member, f.work, original, NOW).unwrap(),
            id
        );
        assert_eq!(inbox(&mut f.conn, &f.ws, &second).unwrap()[0].id, id);
        assert!(matches!(
            decide(
                &mut f.conn,
                &f.ws,
                &f.owner,
                id,
                Decision::Approved,
                "",
                NOW
            ),
            Err(TeamError::Forbidden)
        ));
        decide(
            &mut f.conn,
            &f.ws,
            &second,
            id,
            Decision::ChangesRequested,
            "fix",
            NOW,
        )
        .unwrap();
        assert!(matches!(
            reassign(&mut f.conn, &f.ws, &f.owner, id, &f.owner),
            Err(TeamError::Conflict)
        ));
    }

    #[test]
    fn reviews_stay_inside_their_workspace() {
        let mut f = fixture();
        let other = membership::create_workspace(&mut f.conn, &f.owner, "Other", NOW).unwrap();
        add(&f.conn, &other, &f.member, Role::Member);
        let other_work = publish(&mut f.conn, &other, &f.member, "ENG-2");
        let id = request(&mut f.conn, &f.ws, &f.member, f.work, new(&f.owner), NOW).unwrap();
        assert!(matches!(
            list(&mut f.conn, &other, &f.member, f.work),
            Err(TeamError::NotFound)
        ));
        assert!(matches!(
            decide(
                &mut f.conn,
                &other,
                &f.owner,
                id,
                Decision::Approved,
                "",
                NOW
            ),
            Err(TeamError::NotFound)
        ));
        let mut reused = new(&f.owner);
        reused.id = id;
        assert!(matches!(
            request(&mut f.conn, &other, &f.member, other_work, reused, NOW),
            Err(TeamError::Conflict)
        ));
    }

    #[test]
    fn token_reads_reviews_only_for_its_workspace() {
        let mut f = fixture();
        let other = membership::create_workspace(&mut f.conn, &f.owner, "Other", NOW).unwrap();
        let issued = crate::team::token::issue(&mut f.conn, &f.ws, &f.member, NOW).unwrap();
        request(&mut f.conn, &f.ws, &f.member, f.work, new(&f.owner), NOW).unwrap();
        assert_eq!(
            list_with_token(&mut f.conn, &f.ws, &issued.bearer, f.work, NOW)
                .unwrap()
                .len(),
            1
        );
        assert!(matches!(
            list_with_token(&mut f.conn, &other, &issued.bearer, f.work, NOW),
            Err(TeamError::Forbidden)
        ));
        assert!(matches!(
            list_with_token(
                &mut f.conn,
                &f.ws,
                &issued.bearer,
                f.work,
                issued.expires_at
            ),
            Err(TeamError::Forbidden)
        ));
    }

    #[test]
    fn decision_serializes_in_snake_case() {
        assert_eq!(
            serde_json::to_string(&Decision::ChangesRequested).unwrap(),
            "\"changes_requested\""
        );
    }
}
