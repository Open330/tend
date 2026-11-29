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
use crate::review::{
    ClosePhase, PendingClose, ReviewItem, ReviewStore, ReviewTarget, WorkCloseState,
};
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
    for pending in pending {
        let id = pending.item.id.clone();
        match settle_one(reviews, works, runs, pending).await {
            Ok(Some(item)) => finished.push(item),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(item = %id, %error, "closing an accepted task failed; will retry");
            }
        }
    }
    // Closures still pending past "writing Done" (a failed step, or a file
    // loaded at start that still holds a tentative Done): readers see the
    // journaled stage until the closure finishes.
    if let Ok(still) = reviews.pending_work_closes().await {
        let mut store = works.lock().await;
        for pending in still {
            let (ClosePhase::WritingDone | ClosePhase::PuttingBack, Some(previous)) =
                (pending.phase, pending.previous)
            else {
                continue;
            };
            if let ReviewTarget::Work {
                workspace, work, ..
            } = &pending.item.target
            {
                mask(
                    &mut store,
                    &WorkIdentity::new(workspace.clone(), work.clone()),
                    previous,
                );
            }
        }
    }
    finished
}

/// One closure, from wherever the last attempt stopped. The Run store is
/// held throughout, so no new generation registers between the run fence
/// and the outcome; the Work store too, so no other Work edit interleaves.
/// The order is: the Work's stage written down on the closure, Done
/// written, the outcome recorded with the current-result fence in its
/// transaction, and on a failed fence the stage put back, each step
/// durable before the next. Any crash resumes here.
#[allow(clippy::too_many_lines)] // the steps of one journaled closure, in order
async fn settle_one(
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    runs: Option<&PipelineRunStore>,
    pending: PendingClose,
) -> Result<Option<ReviewItem>, String> {
    let PendingClose {
        item,
        phase,
        previous,
    } = pending;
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
    let held = match runs {
        Some(runs) => Some(runs.hold().await),
        None => None,
    };
    let current_run = held.as_ref().and_then(|held| held.generation(&identity));
    let mut store = works.lock().await;
    let error = |error: crate::review::ReviewError| error.to_string();
    if phase == ClosePhase::PuttingBack {
        put_back(reviews, &mut store, &item, &identity, previous).await?;
        return reviews.get(item.id.clone()).await.map(Some).map_err(error);
    }
    let Some(record) = store.get(&identity) else {
        // The stage lives on the record: without one there is nothing to
        // mark done (or to put back).
        return reviews
            .finish_work_close(
                item.id.clone(),
                WorkCloseState::LeftOpen,
                Some(NO_WORK.to_owned()),
            )
            .await
            .map(Some)
            .map_err(error);
    };
    let previous = match (phase, previous) {
        (ClosePhase::WritingDone, Some(previous)) => previous,
        _ => record.metadata.stage,
    };
    if phase == ClosePhase::Intent {
        reviews
            .mark_writing_done(item.id.clone(), previous)
            .await
            .map_err(error)?;
    }
    if let Some(reason) = run_fence(current_run, *pipeline_generation) {
        let left = reviews
            .finish_work_close(
                item.id.clone(),
                WorkCloseState::LeftOpen,
                Some(reason.to_owned()),
            )
            .await
            .map_err(error)?;
        put_back(reviews, &mut store, &left, &identity, Some(previous)).await?;
        return Ok(Some(left));
    }
    if record.metadata.stage != WorkStage::Done {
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
            Err(reason) => {
                let left = reviews
                    .finish_work_close(item.id.clone(), WorkCloseState::LeftOpen, Some(reason))
                    .await
                    .map_err(error)?;
                put_back(reviews, &mut store, &left, &identity, Some(previous)).await?;
                return Ok(Some(left));
            }
        }
    }
    #[cfg(test)]
    pause(&item.id, 1).await;
    // The outcome, with the current-result fence in its transaction: a
    // result filed before this point leaves the task open; one filed after
    // it came after the task was done.
    #[cfg(test)]
    let forced = fail_finalize(&item.id);
    #[cfg(not(test))]
    let forced = false;
    let finalized = if forced {
        Err(crate::review::ReviewError::Storage(
            "finalize failed (test)".into(),
        ))
    } else {
        reviews.finish_work_done_fenced(item.id.clone()).await
    };
    let (finished, done) = match finalized {
        Ok(outcome) => outcome,
        Err(failed) => {
            // No outcome recorded: Done is tentative. Take it back before the
            // lock is released, so nothing reads it; the journal stays at
            // "writing Done" and the next settle decides again. If the file
            // cannot be written either, memory still goes back: reads show
            // the committed stage, and the journal fixes the file.
            if previous != WorkStage::Done {
                let rolled_back = store
                    .edit(
                        identity.clone(),
                        WorkEdit {
                            stage: Some(previous),
                            ..WorkEdit::default()
                        },
                    )
                    .await;
                if let Err(rollback) = rolled_back {
                    tracing::warn!(item = %item.id, %rollback, "could not write back the stage; kept in memory");
                    mask(&mut store, &identity, previous);
                }
            }
            return Err(error(failed));
        }
    };
    #[cfg(test)]
    pause(&item.id, 2).await;
    if !done {
        put_back(reviews, &mut store, &finished, &identity, Some(previous)).await?;
    }
    Ok(Some(finished))
}

/// Show `previous` for `identity` in memory only: a Done this closure wrote
/// and could not take back durably is never what readers see. The journaled
/// stage, not whatever the file holds (which may be the tentative Done).
fn mask(
    store: &mut crate::dashboard::work_store::WorkStore,
    identity: &WorkIdentity,
    previous: WorkStage,
) {
    if let Some(mut record) = store.get(identity) {
        if record.metadata.stage == WorkStage::Done && previous != WorkStage::Done {
            record.metadata.stage = previous;
            store.restore_in_memory(record);
        }
    }
}

/// Put the Work's stage back to what it was before this closure wrote Done,
/// then finish the closure. Only from Done: a stage the person changed
/// since stays theirs.
async fn put_back(
    reviews: &ReviewStore,
    store: &mut crate::dashboard::work_store::WorkStore,
    item: &ReviewItem,
    identity: &WorkIdentity,
    previous: Option<WorkStage>,
) -> Result<(), String> {
    // Written to the file every time, whatever memory shows: memory may
    // hold a masked stage while the file still says Done. Only from Done or
    // a masked Done; a stage the person changed since stays theirs (an
    // edit while the closure is pending writes the file, so it is never
    // mistaken for a mask).
    let record = store.get(identity);
    let restore = previous
        .filter(|stage| *stage != WorkStage::Done)
        .and_then(|previous| {
            record
                .filter(|record| {
                    record.metadata.stage == WorkStage::Done || record.metadata.stage == previous
                })
                .map(|mut record| {
                    record.metadata.stage = previous;
                    (record, previous)
                })
        });
    if let Some((record, previous)) = restore {
        if let Err(failed) = store.save_record(record).await {
            // Not durable: readers see the stage back anyway, and the
            // journal stays pending until the file says so too.
            mask(store, identity, previous);
            return Err(failed);
        }
    }
    reviews
        .mark_put_back(item.id.clone())
        .await
        .map_err(|error| error.to_string())
}

/// Tests stop a settle at a step (1: Done written; 2: outcome recorded),
/// to advance the result under it or to stop it there as a crash would.
#[cfg(test)]
type Pause = (
    String,
    u8,
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<tokio::sync::Notify>,
);

#[cfg(test)]
static PAUSE: std::sync::Mutex<Vec<Pause>> = std::sync::Mutex::new(Vec::new());

/// Tests make recording the outcome fail for these items.
#[cfg(test)]
static FAIL_FINALIZE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn fail_finalize(id: &str) -> bool {
    FAIL_FINALIZE
        .lock()
        .unwrap()
        .iter()
        .any(|failing| failing == id)
}

#[cfg(test)]
async fn pause(id: &str, step: u8) {
    let pause = {
        let mut pauses = PAUSE.lock().unwrap();
        pauses
            .iter()
            .position(|(paused, at, ..)| paused == id && *at == step)
            .map(|index| pauses.remove(index))
    };
    if let Some((_, _, reached, resume)) = pause {
        reached.notify_one();
        resume.notified().await;
    }
}

/// Why the result is not of the Work's current run, if it is not: a
/// pipeline Work's result must name the run's generation.
fn run_fence(current: Option<u64>, generation: Option<u64>) -> Option<&'static str> {
    let current = current?;
    match generation {
        Some(generation) if generation == current => None,
        Some(_) => Some(NEWER_RUN),
        None => Some(NOT_OF_RUN),
    }
}

/// `item` as the store holds it after settling: an accept's answer carries
/// what it did to the Work.
///
/// The settle runs on its own task: a caller that goes away (a dropped
/// connection, a timed-out request) never stops a closure between its
/// steps; it finishes, and the caller just does not hear about it.
pub async fn settled(
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    runs: Option<std::sync::Arc<PipelineRunStore>>,
    item: ReviewItem,
) -> ReviewItem {
    if item
        .work_close
        .as_ref()
        .is_none_or(|close| close.state != WorkCloseState::Pending)
    {
        return item;
    }
    let task = {
        let (reviews, works) = (reviews.clone(), works.clone());
        tokio::spawn(async move { settle(&reviews, &works, runs.as_deref()).await })
    };
    let finished = task.await.unwrap_or_default();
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
        let item = settled(&reviews, &works, Some(runs.clone()), accepted).await;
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
        let _ = settled(&reviews, &works, Some(runs.clone()), replay).await;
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
        let accepted = settled(&reviews, &works, Some(runs.clone()), accepted).await;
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
        let accepted = settled(&reviews, &works, Some(runs.clone()), accepted).await;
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
        let close = settled(&reviews, &works, Some(runs.clone()), accepted)
            .await
            .work_close
            .unwrap();
        assert_eq!(close.state, WorkCloseState::LeftOpen);
        assert_eq!(close.reason.as_deref(), Some(NOT_OF_RUN));
        assert_eq!(stage(&works, &identity).await, WorkStage::Review);
    }

    /// Accept a pipeline task's newest result and start settling it, stopped
    /// at `step` (1: Done written; 2: outcome recorded).
    async fn paused_at(
        step: u8,
    ) -> (
        ReviewStore,
        SharedWorkStore,
        Arc<PipelineRunStore>,
        WorkIdentity,
        NewReview,
        Arc<tokio::sync::Notify>,
        tokio::task::JoinHandle<ReviewItem>,
    ) {
        let (reviews, works, runs, identity) = fixture().await;
        let run = runs.register(registration(&identity)).await.unwrap();
        let filed = result(work_target(Some("impl"), Some(run.generation)));
        let item = reviews.create(filed.clone()).await.unwrap();
        let accepted = reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        let reached = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        PAUSE
            .lock()
            .unwrap()
            .push((item.id.clone(), step, reached.clone(), resume.clone()));
        let task = {
            let (reviews, works, runs) = (reviews.clone(), works.clone(), runs.clone());
            tokio::spawn(async move {
                // `settle` on this task, so aborting it stops the closure as a
                // crash would (`settled` would finish it on its own task).
                let _ = accepted;
                settle(&reviews, &works, Some(&runs))
                    .await
                    .into_iter()
                    .next()
                    .expect("one closure")
            })
        };
        reached.notified().await;
        (reviews, works, runs, identity, filed, resume, task)
    }

    /// A result filed after Done is written, before the outcome: the task
    /// stays open and Done is taken back.
    #[tokio::test]
    async fn a_result_filed_during_the_accept_takes_the_done_back() {
        let (reviews, works, _runs, identity, filed, resume, task) = paused_at(1).await;
        reviews.create(filed).await.unwrap();
        resume.notify_one();
        let close = task.await.unwrap().work_close.unwrap();
        assert_eq!(close.state, WorkCloseState::LeftOpen);
        assert_eq!(close.reason.as_deref(), Some(crate::review::NEWER_RESULT));
        assert_eq!(
            stage(&works, &identity).await,
            WorkStage::Review,
            "Done taken back"
        );
    }

    /// A new run cannot register while an Accept is being applied: it waits,
    /// and comes after the task was done.
    #[tokio::test]
    async fn a_new_run_waits_for_the_accept() {
        let (_reviews, works, runs, identity, _filed, resume, task) = paused_at(1).await;
        let registering = {
            let (runs, identity) = (runs.clone(), identity.clone());
            tokio::spawn(async move { runs.register(registration(&identity)).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !registering.is_finished(),
            "registration waits for the hold"
        );
        resume.notify_one();
        assert_eq!(
            task.await.unwrap().work_close.unwrap().state,
            WorkCloseState::Done
        );
        registering.await.unwrap().unwrap();
        assert_eq!(stage(&works, &identity).await, WorkStage::Done);
    }

    /// tendd stops after Done is written (step 1) or after the outcome is
    /// recorded (step 2) with a newer result filed: the next settle (a
    /// restart) leaves the task open and puts its stage back.
    #[tokio::test]
    async fn a_crash_mid_accept_is_finished_by_the_next_settle() {
        for step in [1, 2] {
            let (reviews, works, runs, identity, filed, _resume, task) = paused_at(step).await;
            if step == 1 {
                reviews.create(filed.clone()).await.unwrap();
            }
            task.abort();
            let _ = task.await;
            if step == 2 {
                // Recorded done, then a newer result: the closure finished.
                assert!(settle(&reviews, &works, Some(&runs)).await.is_empty());
                assert_eq!(stage(&works, &identity).await, WorkStage::Done);
                continue;
            }
            assert_eq!(
                stage(&works, &identity).await,
                WorkStage::Done,
                "Done was written"
            );
            let finished = settle(&reviews, &works, Some(&runs)).await;
            assert_eq!(finished.len(), 1);
            assert_eq!(
                finished[0].work_close.as_ref().unwrap().state,
                WorkCloseState::LeftOpen
            );
            assert_eq!(
                stage(&works, &identity).await,
                WorkStage::Review,
                "put back on restart"
            );
            assert!(
                settle(&reviews, &works, Some(&runs)).await.is_empty(),
                "finished once"
            );
        }
    }

    /// The outcome is left open but the Work was not put back yet (a crash
    /// right after the outcome): the next settle puts it back.
    #[tokio::test]
    async fn a_left_open_outcome_is_put_back_after_a_crash() {
        let (reviews, works, runs, identity, filed, resume, task) = paused_at(1).await;
        reviews.create(filed).await.unwrap();
        // Let the outcome be recorded, then stop before the put-back.
        let reached = Arc::new(tokio::sync::Notify::new());
        let resume_two = Arc::new(tokio::sync::Notify::new());
        let id = reviews.pending_work_closes().await.unwrap()[0]
            .item
            .id
            .clone();
        PAUSE
            .lock()
            .unwrap()
            .push((id, 2, reached.clone(), resume_two));
        resume.notify_one();
        reached.notified().await;
        task.abort();
        let _ = task.await;
        assert_eq!(
            stage(&works, &identity).await,
            WorkStage::Done,
            "not put back yet"
        );
        let pending = reviews.pending_work_closes().await.unwrap();
        assert_eq!(pending[0].phase, crate::review::ClosePhase::PuttingBack);
        let _ = settle(&reviews, &works, Some(&runs)).await;
        assert_eq!(stage(&works, &identity).await, WorkStage::Review);
        assert!(reviews.pending_work_closes().await.unwrap().is_empty());
    }

    /// The Work file cannot be written: the closure stays pending, nothing
    /// in memory runs ahead of the file, and the next settle closes it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_save_leaves_the_closure_pending_and_the_stage_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("works");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("work.json");
        let works: SharedWorkStore =
            Arc::new(tokio::sync::Mutex::new(WorkStore::load(Some(path.clone()))));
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
        let reviews = ReviewStore::open(&dir.path().join("reviews.sqlite3")).unwrap();
        let item = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(
            settle(&reviews, &works, None).await.is_empty(),
            "nothing finished"
        );
        assert_eq!(
            stage(&works, &identity).await,
            WorkStage::Review,
            "memory not ahead"
        );
        assert_eq!(reviews.pending_work_closes().await.unwrap().len(), 1);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        let finished = settle(&reviews, &works, None).await;
        assert_eq!(
            finished[0].work_close.as_ref().unwrap().state,
            WorkCloseState::Done
        );
        let reloaded = WorkStore::load(Some(path));
        assert_eq!(
            reloaded.get(&identity).unwrap().metadata.stage,
            WorkStage::Done,
            "on disk"
        );
    }

    /// Recording the outcome fails, and so does writing the stage back:
    /// reads still never show the tentative Done, the closure stays pending,
    /// and once both work again the next settle finishes it, on disk too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_finalize_and_rollback_never_show_a_tentative_done() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("works");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("work.json");
        let works: SharedWorkStore =
            Arc::new(tokio::sync::Mutex::new(WorkStore::load(Some(path.clone()))));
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
        let reviews = ReviewStore::open(&dir.path().join("reviews.sqlite3")).unwrap();
        let item = reviews
            .create(result(work_target(None, None)))
            .await
            .unwrap();
        reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        FAIL_FINALIZE.lock().unwrap().push(item.id.clone());
        // Done is written, then the folder goes read-only before the outcome.
        let reached = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        PAUSE
            .lock()
            .unwrap()
            .push((item.id.clone(), 1, reached.clone(), resume.clone()));
        let task = {
            let (reviews, works) = (reviews.clone(), works.clone());
            tokio::spawn(async move { settle(&reviews, &works, None).await })
        };
        reached.notified().await;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        resume.notify_one();
        assert!(task.await.unwrap().is_empty(), "nothing finished");
        assert_eq!(
            stage(&works, &identity).await,
            WorkStage::Review,
            "no tentative Done"
        );
        assert_eq!(reviews.pending_work_closes().await.unwrap().len(), 1);
        // The file still says Done; the journal knows it.
        assert_eq!(
            WorkStore::load(Some(path.clone()))
                .get(&identity)
                .unwrap()
                .metadata
                .stage,
            WorkStage::Done
        );
        FAIL_FINALIZE.lock().unwrap().retain(|id| *id != item.id);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        let finished = settle(&reviews, &works, None).await;
        assert_eq!(
            finished[0].work_close.as_ref().unwrap().state,
            WorkCloseState::Done
        );
        assert_eq!(stage(&works, &identity).await, WorkStage::Done);
        assert_eq!(
            WorkStore::load(Some(path))
                .get(&identity)
                .unwrap()
                .metadata
                .stage,
            WorkStage::Done
        );
    }

    /// A newer result leaves the task open, and putting the stage back fails
    /// (the folder went read-only): readers still see the stage before
    /// Done, the closure stays pending, and after a restart (the store
    /// reopened from a file that says Done) the next settle puts it back.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_put_back_is_masked_and_finished_after_a_restart() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("works");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("work.json");
        let works: SharedWorkStore =
            Arc::new(tokio::sync::Mutex::new(WorkStore::load(Some(path.clone()))));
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
        let reviews_path = dir.path().join("reviews.sqlite3");
        let reviews = ReviewStore::open(&reviews_path).unwrap();
        let filed = result(work_target(None, None));
        let item = reviews.create(filed.clone()).await.unwrap();
        reviews
            .dispose(item.id.clone(), DispositionKind::Accepted, person(), None)
            .await
            .unwrap();
        let reached = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        PAUSE
            .lock()
            .unwrap()
            .push((item.id.clone(), 1, reached.clone(), resume.clone()));
        let task = {
            let (reviews, works) = (reviews.clone(), works.clone());
            tokio::spawn(async move { settle(&reviews, &works, None).await })
        };
        reached.notified().await;
        reviews.create(filed).await.unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        resume.notify_one();
        let _ = task.await.unwrap();
        assert_eq!(stage(&works, &identity).await, WorkStage::Review, "masked");
        let pending = reviews.pending_work_closes().await.unwrap();
        assert_eq!(pending[0].phase, crate::review::ClosePhase::PuttingBack);
        // Retry in the same daemon (memory shows the mask): the file must
        // be written, then a restart must not bring Done back.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = settle(&reviews, &works, None).await;
        assert!(reviews.pending_work_closes().await.unwrap().is_empty());
        assert_eq!(
            WorkStore::load(Some(path.clone()))
                .get(&identity)
                .unwrap()
                .metadata
                .stage,
            WorkStage::Review,
            "durable on the same store"
        );
        // Reopened (a restart): Review, and nothing pending to change it.
        let reopened = WorkStore::load(Some(path));
        assert_eq!(
            reopened.get(&identity).unwrap().metadata.stage,
            WorkStage::Review
        );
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
