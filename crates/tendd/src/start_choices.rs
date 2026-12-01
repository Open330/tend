//! Carries out the person's answer on a "did not start" item
//! (`tend::collaboration::start_failed`): Retry replays the start, Edit draft
//! puts the task back with the drafts, Discard closes it.

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use tend::{
    collaboration::{
        start_failed::{StartChoice, StartChoiceTask},
        CollaborationStore,
    },
    config::Config,
    ipc::Client,
    work::{WorkEdit, WorkIdentity, WorkStage},
};
use tend_work::task_start::{self, TaskStartRequest};
use tokio::sync::broadcast;

/// How often answers are looked for without a mailbox change.
const RESCAN: std::time::Duration = std::time::Duration::from_secs(30);

/// One answer at a time per Work, so two answers about one task (or one
/// answer seen twice) never interleave.
#[derive(Default, Clone)]
struct WorkLocks(Arc<std::sync::Mutex<HashMap<WorkIdentity, Arc<tokio::sync::Mutex<()>>>>>);

impl WorkLocks {
    fn of(&self, identity: &WorkIdentity) -> Arc<tokio::sync::Mutex<()>> {
        self.0
            .lock()
            .unwrap()
            .entry(identity.clone())
            .or_default()
            .clone()
    }
}

pub(super) fn spawn_start_choice_task(
    cfg: &Config,
    collaboration: Arc<CollaborationStore>,
    socket: PathBuf,
    shutdown_tx: &broadcast::Sender<()>,
) -> Option<tokio::task::JoinHandle<()>> {
    if !cfg.collaboration.enabled || !collaboration.enabled() {
        return None;
    }
    let config = Arc::new(cfg.clone());
    let mut shutdown = shutdown_tx.subscribe();
    let mut mailbox = collaboration.subscribe();
    Some(tokio::spawn(async move {
        let client = Client::new(socket);
        let locks = WorkLocks::default();
        // At start, a Retry taken before a restart and not seen through
        // runs again: the replay finds an agent that did start.
        let mut unfinished = true;
        let mut rescan = tokio::time::interval(RESCAN);
        rescan.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            match collaboration.take_start_choices(unfinished).await {
                Ok(tasks) => {
                    for task in tasks {
                        let collaboration = collaboration.clone();
                        let client = client.clone();
                        let config = config.clone();
                        let lock = locks.of(&task.attempt.identity);
                        tokio::spawn(async move {
                            let _work = lock.lock().await;
                            let outcome = carry_out(&task, &collaboration, &client, &config).await;
                            tracing::info!(
                                work = task.attempt.identity.key(),
                                item = task.item_id,
                                ?outcome,
                                "carried out a start answer"
                            );
                            if let Err(error) =
                                collaboration.finish_start_choice(&task.item_id).await
                            {
                                tracing::warn!(%error, item = task.item_id, "could not record a carried-out start answer");
                            }
                        });
                    }
                }
                Err(error) => tracing::debug!(%error, "start answers unavailable"),
            }
            unfinished = false;
            tokio::select! {
                changed = mailbox.changed() => if changed.is_err() { break },
                _ = rescan.tick() => {}
                _ = shutdown.recv() => break,
            }
        }
    }))
}

/// What carrying out one answer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Started,
    NotStarted,
    Edited,
    /// The attempt is no longer current (it started some other way, or
    /// failed again since): nothing was done.
    Superseded,
    Refused,
    Failed,
}

/// Carry out one taken answer, checked again here, under the Work's lock,
/// against the attempt as it stands now.
async fn carry_out(
    task: &StartChoiceTask,
    collaboration: &Arc<CollaborationStore>,
    client: &Client,
    config: &Config,
) -> Outcome {
    let identity = &task.attempt.identity;
    let Some(attempt) = collaboration.current_start_choice(&task.item_id).await else {
        return Outcome::Superseded;
    };
    let Ok(request) = serde_json::from_value::<TaskStartRequest>(attempt.request.clone()) else {
        return Outcome::Refused;
    };
    if request.work_id.as_deref() != Some(identity.work_id.as_str()) {
        tracing::warn!(
            work = identity.key(),
            "a start item's request does not replay its own task; nothing was started"
        );
        return Outcome::Refused;
    }
    let stage = match task.choice {
        StartChoice::Retry => {
            // Success closes the item and a failure opens the next
            // generation, both inside `task_start::start`; the replay
            // reuses an agent that did start.
            // Checked again once the start holds the checkout's lock, and
            // every report it makes is for this generation only.
            let fence = {
                let collaboration = collaboration.clone();
                let item = task.item_id.clone();
                task_start::AttemptFence {
                    generation: attempt.generation,
                    current: Arc::new(move || {
                        let collaboration = collaboration.clone();
                        let item = item.clone();
                        Box::pin(async move {
                            collaboration.current_start_choice(&item).await.is_some()
                        })
                    }),
                }
            };
            let outcome = task_start::start_fenced(request, client, config, Some(fence)).await;
            return match outcome {
                Ok(_) => Outcome::Started,
                Err(failed) if failed.superseded => Outcome::Superseded,
                Err(failed) => {
                    // Not started and no pane: the item stays in the
                    // person's turn, whether or not the start could say so
                    // itself (it could not reach tendd, or the host).
                    if failed.pane.is_none() {
                        reopen(&attempt, collaboration, &failed.message).await;
                    }
                    Outcome::NotStarted
                }
            };
        }
        StartChoice::EditDraft => WorkStage::Queued,
        StartChoice::Discard => WorkStage::Done,
        StartChoice::None => return Outcome::Superseded,
    };
    // Against any start of this task: the checkout's start lock, then the
    // attempt and the panes as they are under it.
    let selected = request.selected.clone();
    let lock = tokio::task::spawn_blocking(move || {
        let found = tend_work::task_checkout::inspect(&selected)?;
        tend_work::task_checkout::lock(&found)
    })
    .await;
    let Ok(Ok(_lock)) = lock else {
        return Outcome::Failed;
    };
    if collaboration
        .current_start_choice(&task.item_id)
        .await
        .is_none()
    {
        return Outcome::Superseded;
    }
    let work = identity.clone();
    let running = tokio::task::spawn_blocking(move || {
        tend_work::tmux_work::find_work_in(&work.work_id, Some(&work.workspace_id))
            .map(|found| found.is_some_and(|found| !found.agents.is_empty()))
    })
    .await;
    match running {
        Ok(Ok(false)) => {}
        // An agent runs for it now: it started, whatever the item says.
        Ok(Ok(true)) => return Outcome::Superseded,
        _ => return Outcome::Failed,
    }
    let edit = WorkEdit {
        stage: Some(stage),
        ..WorkEdit::default()
    };
    match client.work_edit(identity, &edit).await {
        Ok(_) => Outcome::Edited,
        Err(error) => {
            tracing::warn!(%error, work = identity.key(), "could not carry out a start answer");
            Outcome::Failed
        }
    }
}

/// Put the attempt back in the person's turn with why the Retry did not
/// start, while it is still the attempt being retried.
async fn reopen(
    attempt: &tend::collaboration::start_failed::StartAttempt,
    collaboration: &CollaborationStore,
    message: &str,
) {
    let report = tend::collaboration::start_failed::StartFailureReport {
        identity: attempt.identity.clone(),
        title: None,
        message: message.to_owned(),
        request: attempt.request.clone(),
        attempt: Some(attempt.generation),
    };
    if let Err(error) = collaboration.report_start_failure(report).await {
        tracing::warn!(%error, work = attempt.identity.key(), "could not reopen a start item");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::collaboration::{
        start_failed::{StartFailureReport, RETRY},
        CollaborationOptions, Participant, RequestStatus, RoomId, CONSOLE_PANE,
    };

    /// Retry while the task's host cannot be reached: nothing launches, and
    /// the item is back in the person's turn, once.
    #[tokio::test]
    async fn a_retry_that_cannot_reach_its_host_launches_nothing_and_the_card_stays() {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let selected = tempfile::tempdir().unwrap();
        let identity = WorkIdentity::new("web", "TASK-OFFLINE-1A2B3C4D");
        let request = TaskStartRequest {
            prompt: "fix it".into(),
            selected: selected.path().to_path_buf(),
            work_id: Some(identity.work_id.clone()),
            ..TaskStartRequest::default()
        };
        let item = collaboration
            .report_start_failure(StartFailureReport {
                identity: identity.clone(),
                title: None,
                message: "tmux is gone".into(),
                request: serde_json::to_value(&request).unwrap(),
                attempt: None,
            })
            .await
            .unwrap();
        let console = Participant::console(RoomId {
            host: CONSOLE_PANE.into(),
            socket: None,
            window_id: CONSOLE_PANE.into(),
        });
        collaboration
            .reply(
                &console,
                &item.id,
                RequestStatus::Completed,
                RETRY.into(),
                vec![],
            )
            .await
            .unwrap();
        let tasks = collaboration.take_start_choices(false).await.unwrap();
        assert_eq!(tasks.len(), 1);
        // No tendd answers here: the host is offline.
        let client = Client::new(selected.path().join("no-daemon.sock"));
        let outcome = carry_out(&tasks[0], &collaboration, &client, &Config::default()).await;
        assert_eq!(outcome, Outcome::NotStarted);
        collaboration
            .finish_start_choice(&tasks[0].item_id)
            .await
            .unwrap();

        let open = collaboration
            .query_for(
                &console,
                tend::collaboration::RequestMailbox::All,
                tend::collaboration::MailboxScope::All,
                &tend::collaboration::CollaborationQuery::default(),
            )
            .await
            .unwrap()
            .requests
            .into_iter()
            .filter(tend::collaboration::CollaborationRequest::needs_human_response)
            .collect::<Vec<_>>();
        assert_eq!(open.len(), 1, "the card stays: {open:?}");
        assert_ne!(open[0].id, item.id);
        let attempt = collaboration.start_attempt(&open[0].id).await.unwrap();
        assert_eq!(attempt.generation, 2);
        assert_eq!(attempt.identity, identity);
        // Nothing more to carry out, now or after a restart.
        assert!(collaboration
            .take_start_choices(true)
            .await
            .unwrap()
            .is_empty());
    }

    async fn taken(
        answer: &str,
        selected: &std::path::Path,
    ) -> (Arc<CollaborationStore>, StartChoiceTask) {
        let collaboration = CollaborationStore::in_memory(CollaborationOptions::default());
        let identity = WorkIdentity::new("web", "TASK-REPLACED-1A2B3C4D");
        let request = TaskStartRequest {
            prompt: "fix it".into(),
            selected: selected.to_path_buf(),
            work_id: Some(identity.work_id.clone()),
            ..TaskStartRequest::default()
        };
        let item = collaboration
            .report_start_failure(StartFailureReport {
                identity,
                title: None,
                message: "no pane".into(),
                request: serde_json::to_value(&request).unwrap(),
                attempt: None,
            })
            .await
            .unwrap();
        let console = Participant::console(RoomId {
            host: CONSOLE_PANE.into(),
            socket: None,
            window_id: CONSOLE_PANE.into(),
        });
        collaboration
            .reply(
                &console,
                &item.id,
                RequestStatus::Completed,
                answer.into(),
                vec![],
            )
            .await
            .unwrap();
        let mut tasks = collaboration.take_start_choices(false).await.unwrap();
        assert_eq!(tasks.len(), 1);
        (collaboration, tasks.remove(0))
    }

    /// The task started some other way after the answer was taken (from the
    /// backlog, the CLI): the old answer does nothing at all.
    #[tokio::test]
    async fn an_answer_taken_before_a_replacement_start_does_nothing() {
        let selected = tempfile::tempdir().unwrap();
        // No tendd here: anything that tried to act would fail, not supersede.
        let client = Client::new(selected.path().join("no-daemon.sock"));
        for answer in ["Discard", "Edit draft", RETRY] {
            let (collaboration, task) = taken(answer, selected.path()).await;
            assert_eq!(
                collaboration
                    .settle_start(&task.attempt.identity, None)
                    .await
                    .unwrap(),
                1
            );
            let outcome = carry_out(&task, &collaboration, &client, &Config::default()).await;
            assert_eq!(outcome, Outcome::Superseded, "{answer}");
        }
    }

    /// A newer failure replaced the attempt the answer was about.
    #[tokio::test]
    async fn an_answer_about_an_older_generation_does_nothing() {
        let selected = tempfile::tempdir().unwrap();
        let client = Client::new(selected.path().join("no-daemon.sock"));
        let (collaboration, task) = taken("Discard", selected.path()).await;
        collaboration
            .report_start_failure(StartFailureReport {
                identity: task.attempt.identity.clone(),
                title: None,
                message: "failed again".into(),
                request: task.attempt.request.clone(),
                attempt: None,
            })
            .await
            .unwrap();
        let outcome = carry_out(&task, &collaboration, &client, &Config::default()).await;
        assert_eq!(outcome, Outcome::Superseded);
    }

    /// The order that matters: the old Retry passes its first check, then
    /// waits behind another start of the checkout; that start runs the
    /// task's agent meanwhile. Under the lock the Retry finds its attempt
    /// gone, starts nothing and reports nothing.
    #[tokio::test]
    async fn a_retry_waiting_behind_a_newer_start_admits_and_reports_nothing() {
        let selected = tempfile::tempdir().unwrap();
        let client = Client::new(selected.path().join("no-daemon.sock"));
        let (collaboration, task) = taken(RETRY, selected.path()).await;
        assert!(collaboration
            .current_start_choice(&task.item_id)
            .await
            .is_some());
        // The newer start holds the checkout.
        let held = {
            let found = tend_work::task_checkout::inspect(selected.path()).unwrap();
            tend_work::task_checkout::lock(&found).unwrap()
        };
        let retry = {
            let collaboration = collaboration.clone();
            let task = task.clone();
            let client = client.clone();
            tokio::spawn(async move {
                carry_out(&task, &collaboration, &client, &Config::default()).await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!retry.is_finished(), "the Retry waits for the checkout");
        // It ran the agent, and said so.
        collaboration
            .settle_start(&task.attempt.identity, None)
            .await
            .unwrap();
        drop(held);
        assert_eq!(retry.await.unwrap(), Outcome::Superseded);
        // Nothing reopened.
        assert!(collaboration
            .take_start_choices(true)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            collaboration
                .report_start_failure(StartFailureReport {
                    identity: task.attempt.identity.clone(),
                    title: None,
                    message: "a late report from the old Retry".into(),
                    request: task.attempt.request.clone(),
                    attempt: Some(task.attempt.generation),
                })
                .await
                .unwrap()
                .id,
            task.item_id,
            "a late failure of a settled attempt changes nothing"
        );
    }
}
