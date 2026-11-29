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
pub const NOT_OF_RUN: &str = "the result names no run, and the task has a pipeline run";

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
    let leave_open = |reason: String| async move {
        reviews
            .finish_work_close(item.id.clone(), WorkCloseState::LeftOpen, Some(reason))
            .await
            .map(Some)
            .map_err(|error| error.to_string())
    };
    // Held to the end: no other Work edit lands between the checks, the
    // Done and the outcome.
    let mut store = works.lock().await;
    let Some(before) = store.get(&identity) else {
        // The stage lives on the record: without one there is nothing to
        // mark done.
        return leave_open(NO_WORK.to_owned()).await;
    };
    if let Some(reason) = run_fence(runs, &identity, *pipeline_generation).await {
        return leave_open(reason.to_owned()).await;
    }
    let previous = before.metadata.stage;
    if previous != WorkStage::Done {
        let edited = store
            .edit(
                identity.clone(),
                WorkEdit {
                    stage: Some(WorkStage::Done),
                    ..WorkEdit::default()
                },
            )
            .await;
        match edited {
            Ok(_) => {}
            // The file could not be written: stay pending, retry.
            Err(error) if error.starts_with("saving the Work record") => return Err(error),
            // The record refuses the edit: that will not change.
            Err(error) => return leave_open(error).await,
        }
    }
    #[cfg(test)]
    pause_after_done(&item.id).await;
    // The fences, checked again now that Done is written: a run that
    // started, or a result filed, before this point makes the Accept stale,
    // and Done is taken back. The result fence is in the same transaction
    // that records `done`, so nothing filed before it can slip past; what
    // comes after it came after the task was done.
    let stale_run = run_fence(runs, &identity, *pipeline_generation).await;
    let (finished, held) = if let Some(reason) = stale_run {
        let item = reviews
            .finish_work_close(
                item.id.clone(),
                WorkCloseState::LeftOpen,
                Some(reason.to_owned()),
            )
            .await
            .map_err(|error| error.to_string())?;
        (item, false)
    } else {
        reviews
            .finish_work_done_fenced(item.id.clone())
            .await
            .map_err(|error| error.to_string())?
    };
    if !held && previous != WorkStage::Done {
        if let Err(error) = store
            .edit(
                identity,
                WorkEdit {
                    stage: Some(previous),
                    ..WorkEdit::default()
                },
            )
            .await
        {
            tracing::warn!(item = %item.id, %error, "could not take back a stale Done");
        }
    }
    Ok(Some(finished))
}

/// Tests stop a settle right after Done is written, to advance the result or
/// the run under it.
#[cfg(test)]
type Pause = (
    String,
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<tokio::sync::Notify>,
);

#[cfg(test)]
static PAUSE: std::sync::Mutex<Option<Pause>> = std::sync::Mutex::new(None);

#[cfg(test)]
async fn pause_after_done(id: &str) {
    let pause = {
        let mut slot = PAUSE.lock().unwrap();
        if slot.as_ref().is_some_and(|(paused, ..)| paused == id) {
            slot.take()
        } else {
            None
        }
    };
    if let Some((_, reached, resume)) = pause {
        reached.notify_one();
        resume.notified().await;
    }
}

/// Why the result is not of the Work's current run, if it is not: a
/// pipeline Work's result must name the run's generation.
async fn run_fence(
    runs: Option<&PipelineRunStore>,
    identity: &WorkIdentity,
    generation: Option<u64>,
) -> Option<&'static str> {
    let run = runs?.get(identity).await?;
    match generation {
        Some(generation) if generation == run.generation => None,
        Some(_) => Some(NEWER_RUN),
        None => Some(NOT_OF_RUN),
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

    fn registration(identity: &WorkIdentity) -> crate::pipeline_run::PipelineRunRegistration {
        crate::pipeline_run::PipelineRunRegistration {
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
            invalidate: vec!["impl".into()],
        }
    }

    #[tokio::test]
    async fn a_result_without_a_run_generation_never_closes_a_pipeline_task() {
        let (reviews, works, runs, identity) = fixture().await;
        runs.register(registration(&identity)).await.unwrap();
        let item = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        let accepted = reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        let close = settled(&reviews, &works, Some(&runs), accepted)
            .await
            .work_close
            .unwrap();
        assert_eq!(close.state, WorkCloseState::LeftOpen);
        assert_eq!(close.reason.as_deref(), Some(NOT_OF_RUN));
        assert_eq!(stage(&works, &identity).await, WorkStage::Review);
    }

    /// A result filed, or a run started, while the Accept is being applied
    /// (after Done is written, before the outcome) takes the Done back.
    #[tokio::test]
    async fn what_advances_during_the_accept_takes_the_done_back() {
        for advance_run in [false, true] {
            let (reviews, works, runs, identity) = fixture().await;
            let run = runs.register(registration(&identity)).await.unwrap();
            let item = reviews
                .create(result(work_target(Some("impl"), Some(run.generation))))
                .await
                .unwrap();
            let accepted = reviews
                .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
                .await
                .unwrap();
            let reached = Arc::new(tokio::sync::Notify::new());
            let resume = Arc::new(tokio::sync::Notify::new());
            *PAUSE.lock().unwrap() = Some((item.id.clone(), reached.clone(), resume.clone()));
            let task = {
                let (reviews, works, runs) = (reviews.clone(), works.clone(), runs.clone());
                tokio::spawn(async move { settled(&reviews, &works, Some(&runs), accepted).await })
            };
            reached.notified().await;
            if advance_run {
                runs.register(registration(&identity)).await.unwrap();
            } else {
                reviews
                    .create(result(work_target(Some("impl"), Some(run.generation))))
                    .await
                    .unwrap();
            }
            resume.notify_one();
            let close = task.await.unwrap().work_close.unwrap();
            assert_eq!(
                close.state,
                WorkCloseState::LeftOpen,
                "run advanced: {advance_run}"
            );
            assert_eq!(
                close.reason.as_deref(),
                Some(if advance_run {
                    NEWER_RUN
                } else {
                    crate::review::NEWER_RESULT
                })
            );
            assert_eq!(
                stage(&works, &identity).await,
                WorkStage::Review,
                "Done taken back"
            );
        }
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
