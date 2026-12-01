//! Carries out the person's answer on a "did not start" item
//! (`tend::collaboration::start_failed`): Retry replays the start, Edit draft
//! puts the task back with the drafts, Discard closes it.

use std::{path::PathBuf, sync::Arc};

use tend::{
    collaboration::{
        start_failed::{StartChoice, StartChoiceTask},
        CollaborationStore,
    },
    config::Config,
    ipc::Client,
    work::{WorkEdit, WorkStage},
};
use tend_work::task_start::{self, TaskStartRequest};
use tokio::sync::broadcast;

/// How often answers are looked for without a mailbox change.
const RESCAN: std::time::Duration = std::time::Duration::from_secs(30);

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
                        tokio::spawn(async move {
                            carry_out(&task, &collaboration, &client, &config).await;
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

async fn carry_out(
    task: &StartChoiceTask,
    collaboration: &CollaborationStore,
    client: &Client,
    config: &Config,
) {
    let identity = &task.attempt.identity;
    let stage = match task.choice {
        StartChoice::Retry => {
            match serde_json::from_value::<TaskStartRequest>(task.attempt.request.clone()) {
                // Success closes the item and a failure opens the next
                // generation, both inside `task_start::start`.
                Ok(request) if request.work_id.as_deref() == Some(identity.work_id.as_str()) => {
                    let outcome = task_start::start(request, client, config).await;
                    tracing::info!(
                        work = identity.key(),
                        started = outcome.is_ok(),
                        "retried a task that did not start"
                    );
                    // Not started and no pane: the item stays in the
                    // person's turn, whether or not the start could say so
                    // itself (it could not reach tendd, or the host).
                    if let Err(failed) = outcome.as_ref().map(|_| ()) {
                        if failed.pane.is_none() {
                            reopen(task, collaboration, &failed.message).await;
                        }
                    }
                }
                _ => tracing::warn!(
                    work = identity.key(),
                    "a start item's request does not replay its own task; nothing was started"
                ),
            }
            return;
        }
        StartChoice::EditDraft => WorkStage::Queued,
        StartChoice::Discard => WorkStage::Done,
        StartChoice::None => return,
    };
    let edit = WorkEdit {
        stage: Some(stage),
        ..WorkEdit::default()
    };
    if let Err(error) = client.work_edit(identity, &edit).await {
        tracing::warn!(%error, work = identity.key(), "could not carry out a start answer");
    }
}

/// Put the attempt back in the person's turn with why the Retry did not start.
async fn reopen(task: &StartChoiceTask, collaboration: &CollaborationStore, message: &str) {
    let report = tend::collaboration::start_failed::StartFailureReport {
        identity: task.attempt.identity.clone(),
        title: None,
        message: message.to_owned(),
        request: task.attempt.request.clone(),
    };
    if let Err(error) = collaboration.report_start_failure(report).await {
        tracing::warn!(%error, work = task.attempt.identity.key(), "could not reopen a start item");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::collaboration::{
        start_failed::{StartFailureReport, RETRY},
        CollaborationOptions, Participant, RequestStatus, RoomId, CONSOLE_PANE,
    };
    use tend::work::WorkIdentity;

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
        carry_out(&tasks[0], &collaboration, &client, &Config::default()).await;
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
}
