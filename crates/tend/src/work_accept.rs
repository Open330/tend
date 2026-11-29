//! Accepting a task's result closes the task (`work_accept_done_v1`,
//! docs/proposals/APPROACHABLE.md: "Accept result decides that exact review
//! id, sets the Work `done`").
//!
//! The acceptance lives in the review store (SQLite) and the Work's stage in
//! the Work store (JSON), so no single transaction covers both. As with
//! [`crate::work_complete`], the intent is written down first: the review
//! store records the acceptance and a pending closure in one transaction,
//! and only when the item is the Work's newest result. [`settle`] then marks
//! the Work done and records the outcome on the item. A crash in between
//! leaves the pending closure, which the next [`settle`] (every accept, and
//! tendd's start) finishes. Nothing is closed twice: a finished closure is
//! never applied again, so a person who reopens the Work keeps it open.
//!
//! The closure is checked again when it is applied: a result filed on the
//! Work since, or a newer pipeline run than the one the result came from,
//! leaves the Work open, with the reason on the item.

use crate::dashboard::work_store::SharedWorkStore;
use crate::pipeline_run::PipelineRunStore;
use crate::review::{ReviewItem, ReviewStore, ReviewTarget, WorkCloseState};
use crate::work::{WorkEdit, WorkIdentity, WorkStage};

/// Advertised by a daemon whose `review_dispose` closes the Work when a
/// person accepts its newest result.
pub const CAPABILITY: &str = "work_accept_done_v1";

/// Why a closure leaves the Work open.
pub const NEWER_RUN: &str = "a newer run of this task started";
pub const NO_WORK: &str = "this host has no record of the task";

/// One settle at a time, so two accepts never both apply one closure.
static SETTLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Apply every pending closure. Returns the items whose closure finished
/// (done or left open). A Work that could not be saved stays pending and is
/// tried again at the next settle.
pub async fn settle(
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    runs: Option<&PipelineRunStore>,
) -> Vec<ReviewItem> {
    let _settling = SETTLING.lock().await;
    let pending = match reviews.pending_work_closes().await {
        Ok(pending) => pending,
        Err(error) => {
            tracing::warn!(%error, "reading pending Work closures failed");
            return Vec::new();
        }
    };
    let mut finished = Vec::new();
    for item in pending {
        match settle_one(reviews, works, runs, &item).await {
            Ok(Some(item)) => finished.push(item),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(item = %item.id, %error, "closing an accepted task failed; will retry");
            }
        }
    }
    finished
}

async fn settle_one(
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    runs: Option<&PipelineRunStore>,
    item: &ReviewItem,
) -> Result<Option<ReviewItem>, String> {
    let ReviewTarget::Work {
        workspace,
        work,
        pipeline_generation,
        ..
    } = &item.target
    else {
        return Ok(None);
    };
    let identity = WorkIdentity::new(workspace.clone(), work.clone());
    let (state, reason) =
        match decide(reviews, works, runs, item, &identity, *pipeline_generation).await? {
            Decision::LeaveOpen(reason) => (WorkCloseState::LeftOpen, Some(reason.to_owned())),
            Decision::AlreadyDone => (WorkCloseState::Done, None),
            Decision::Close => {
                let edited = works
                    .lock()
                    .await
                    .edit(
                        identity,
                        WorkEdit {
                            stage: Some(WorkStage::Done),
                            ..WorkEdit::default()
                        },
                    )
                    .await;
                match edited {
                    Ok(_) => (WorkCloseState::Done, None),
                    // The file could not be written: stay pending, retry.
                    Err(error) if error.starts_with("saving the Work record") => return Err(error),
                    // The record refuses the edit: that will not change.
                    Err(error) => (WorkCloseState::LeftOpen, Some(error)),
                }
            }
        };
    reviews
        .finish_work_close(item.id.clone(), state, reason)
        .await
        .map(Some)
        .map_err(|error| error.to_string())
}

enum Decision {
    Close,
    AlreadyDone,
    LeaveOpen(&'static str),
}

async fn decide(
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    runs: Option<&PipelineRunStore>,
    item: &ReviewItem,
    identity: &WorkIdentity,
    generation: Option<u64>,
) -> Result<Decision, String> {
    let newest = reviews
        .is_newest_on_work(
            item.id.clone(),
            identity.workspace_id.clone(),
            identity.work_id.clone(),
        )
        .await
        .map_err(|error| error.to_string())?;
    if !newest {
        return Ok(Decision::LeaveOpen(crate::review::NEWER_RESULT));
    }
    let run = match runs {
        Some(runs) => runs.get(identity).await,
        None => None,
    };
    if let (Some(generation), Some(run)) = (generation, &run) {
        if run.generation != generation {
            return Ok(Decision::LeaveOpen(NEWER_RUN));
        }
    }
    let record = works.lock().await.get(identity);
    match record {
        Some(record) if record.metadata.stage == WorkStage::Done => Ok(Decision::AlreadyDone),
        Some(_) => Ok(Decision::Close),
        // The stage lives on the record: without one there is nothing to
        // mark done.
        None => Ok(Decision::LeaveOpen(NO_WORK)),
    }
}

/// `item` as the store holds it after settling: an accept's answer carries
/// what it did to the Work.
pub async fn settled(
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    runs: Option<&PipelineRunStore>,
    item: ReviewItem,
) -> ReviewItem {
    if item
        .work_close
        .as_ref()
        .is_none_or(|close| close.state != WorkCloseState::Pending)
    {
        return item;
    }
    let finished = settle(reviews, works, runs).await;
    if let Some(found) = finished.into_iter().find(|done| done.id == item.id) {
        return found;
    }
    reviews.get(item.id.clone()).await.unwrap_or(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::work_store::WorkStore;
    use crate::review::{
        ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget, WorkCloseState,
    };
    use std::sync::Arc;

    fn work_target(alias: Option<&str>, generation: Option<u64>) -> ReviewTarget {
        ReviewTarget::Work {
            workspace: "app".into(),
            work: "TASK-1".into(),
            alias: alias.map(Into::into),
            pipeline_generation: generation,
        }
    }

    fn result(target: ReviewTarget) -> NewReview {
        NewReview {
            target,
            summary: "done".into(),
            anchor: None,
            idempotency_key: None,
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: Some("impl".into()),
            },
            decision: None,
        }
    }

    fn person() -> ReviewActor {
        ReviewActor {
            kind: ActorKind::User,
            label: Some("web:alice".into()),
        }
    }

    async fn fixture() -> (
        ReviewStore,
        SharedWorkStore,
        Arc<PipelineRunStore>,
        WorkIdentity,
    ) {
        let works: SharedWorkStore = Arc::new(tokio::sync::Mutex::new(WorkStore::memory()));
        let identity = WorkIdentity::new("app", "TASK-1");
        works
            .lock()
            .await
            .edit(
                identity.clone(),
                WorkEdit {
                    title: Some("Fix the login".into()),
                    stage: Some(WorkStage::Review),
                    ..WorkEdit::default()
                },
            )
            .await
            .unwrap();
        (
            ReviewStore::in_memory(),
            works,
            PipelineRunStore::in_memory(),
            identity,
        )
    }

    async fn stage(works: &SharedWorkStore, identity: &WorkIdentity) -> WorkStage {
        works.lock().await.get(identity).unwrap().metadata.stage
    }

    #[tokio::test]
    async fn accepting_the_newest_result_closes_the_task_once() {
        let (reviews, works, runs, identity) = fixture().await;
        let item = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        let accepted = reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        assert_eq!(
            accepted.work_close.as_ref().unwrap().state,
            WorkCloseState::Pending,
            "the intent is recorded with the acceptance"
        );
        let item = settled(&reviews, &works, Some(&runs), accepted).await;
        assert_eq!(item.work_close.unwrap().state, WorkCloseState::Done);
        assert_eq!(stage(&works, &identity).await, WorkStage::Done);
        // The person reopens it: nothing closes it again.
        works
            .lock()
            .await
            .edit(
                identity.clone(),
                WorkEdit {
                    stage: Some(WorkStage::InProgress),
                    ..WorkEdit::default()
                },
            )
            .await
            .unwrap();
        assert!(settle(&reviews, &works, Some(&runs)).await.is_empty());
        let replay = reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        let _ = settled(&reviews, &works, Some(&runs), replay).await;
        assert_eq!(stage(&works, &identity).await, WorkStage::InProgress);
    }

    #[tokio::test]
    async fn an_older_result_never_closes_newer_work() {
        let (reviews, works, runs, identity) = fixture().await;
        let old = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        let _new = reviews
            .create(result(work_target(Some("impl"), None)))
            .await
            .unwrap();
        let accepted = reviews
            .dispose(old.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        let close = accepted.work_close.clone().unwrap();
        assert_eq!(close.state, WorkCloseState::LeftOpen);
        assert_eq!(close.reason.as_deref(), Some(crate::review::NEWER_RESULT));
        let accepted = settled(&reviews, &works, Some(&runs), accepted).await;
        assert!(
            accepted.disposition.is_some(),
            "the acceptance itself stands"
        );
        assert_eq!(stage(&works, &identity).await, WorkStage::Review);
    }

    #[tokio::test]
    async fn a_result_filed_between_accept_and_settle_keeps_the_task_open() {
        let (reviews, works, runs, identity) = fixture().await;
        let item = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        let accepted = reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        // tendd stopped before settling; a new result arrives first.
        let _newer = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        let finished = settle(&reviews, &works, Some(&runs)).await;
        assert_eq!(finished.len(), 1);
        assert_eq!(
            finished[0].work_close.as_ref().unwrap().state,
            WorkCloseState::LeftOpen
        );
        assert_eq!(stage(&works, &identity).await, WorkStage::Review);
        assert_eq!(accepted.id, finished[0].id);
    }

    #[tokio::test]
    async fn a_result_from_an_older_run_keeps_the_task_open() {
        let (reviews, works, runs, identity) = fixture().await;
        let run = runs
            .register(crate::pipeline_run::PipelineRunRegistration {
                identity: identity.clone(),
                pipeline: "solo".to_string(),
                desired: vec![crate::pipeline::DesiredAgent {
                    alias: "impl".to_string(),
                    program: "codex".to_string(),
                    role: None,
                    task: None,
                    prompt: Some("do it".to_string()),
                    options: Vec::new(),
                    direction: None,
                    after: Vec::new(),
                    purpose: crate::collaboration::LaunchPurpose::Primary,
                }],
                cwd: std::path::PathBuf::from("/tmp/work"),
                window_id: None,
                observed: Vec::new(),
                invalidate: Vec::new(),
            })
            .await
            .unwrap();
        let item = reviews
            .create(result(work_target(Some("impl"), Some(run.generation + 1))))
            .await
            .unwrap();
        let accepted = reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        let accepted = settled(&reviews, &works, Some(&runs), accepted).await;
        let close = accepted.work_close.unwrap();
        assert_eq!(close.state, WorkCloseState::LeftOpen);
        assert_eq!(close.reason.as_deref(), Some(NEWER_RUN));
        assert_eq!(stage(&works, &identity).await, WorkStage::Review);
    }

    #[tokio::test]
    async fn only_a_person_accepting_closes_the_task() {
        let (reviews, works, runs, identity) = fixture().await;
        let item = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        let agent = ReviewActor {
            kind: ActorKind::Agent,
            label: None,
        };
        let accepted = reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, agent, None)
            .await
            .unwrap();
        assert!(accepted.work_close.is_none());
        let other = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        let returned = reviews
            .dispose(other.id.clone(), DispositionKind::Returned, person(), None)
            .await
            .unwrap();
        assert!(returned.work_close.is_none());
        assert!(settle(&reviews, &works, Some(&runs)).await.is_empty());
        assert_eq!(stage(&works, &identity).await, WorkStage::Review);
    }
}
