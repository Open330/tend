//! The Your turn card for a task that did not start.
//!
//! A start that fails before its agent has a pane leaves a saved Work with
//! nobody on it. tendd opens one console item for it ([`START_FAILED_SESSION`]),
//! carrying the start attempt ([`StartAttempt`]): the Work, the request that
//! replays it, and a generation. It offers three answers, the same on every
//! surface because it is an ordinary question with options:
//!
//! - **Retry** starts it again with the same id. The replay is idempotent
//!   (`task_start::start`): a pane that survived the failed attempt is found
//!   and reused before anything is created.
//! - **Edit draft** puts the task back with the drafts, prompt kept.
//! - **Discard** closes the task.
//!
//! Every answer is taken once ([`CollaborationStore::take_start_choices`]):
//! the take is recorded on the item before anything runs, so a repeated
//! scan, a second device or a restarted daemon cannot act twice on one
//! item, and an answer to an item older than the attempt's latest
//! generation is never acted on. A taken Retry that was not seen through
//! (the daemon stopped mid-start) is run again, which is safe for the same
//! reason a Retry is.

use super::{
    CollaborationError, CollaborationReply, CollaborationRequest, HumanAction, Participant,
    RequestKind, RequestStatus, RoomId, WorkMode, CONSOLE_PANE,
};
use crate::work::WorkIdentity;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// `hello` capability: the daemon takes `start_failed` / `start_settled`.
pub const START_FAILED_CAPABILITY: &str = "start_failed_card_v1";
/// The daemon can record a fenced recovery from an authorized Fleet controller.
pub const START_RECOVERY_CAPABILITY: &str = "fleet_start_recovery_v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartRecovery {
    pub id: String,
    pub generation: u64,
    pub attempt: u64,
    pub choice: StartChoice,
    pub submission: crate::decision::Submission,
}

impl StartRecovery {
    #[must_use]
    pub fn answer(&self) -> Option<&'static str> {
        match self.choice {
            StartChoice::Retry => Some(RETRY),
            StartChoice::Discard => Some(DISCARD),
            _ => None,
        }
    }
}

/// The immutable attempt generation named by this failure card.
#[must_use]
pub fn attempt_generation(request: &CollaborationRequest) -> Option<u64> {
    attempt_of(request).map(|attempt| attempt.generation)
}
/// Who the item is from.
pub const START_FAILED_SESSION: &str = "tend:start-failed";
const START_FAILED_PANE: &str = "tend-start";

/// The three answers, as the item offers them.
pub const RETRY: &str = "Retry";
pub const EDIT_DRAFT: &str = "Edit draft";
pub const DISCARD: &str = "Discard";

/// What a failed start tells tendd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartFailureReport {
    pub identity: WorkIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Why it did not start, as the start said it.
    pub message: String,
    /// The start request that replays this exact task (its `work_id` set).
    pub request: serde_json::Value,
    /// The generation a Retry was for: the report then counts only while
    /// that attempt is still the one being retried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
}

/// The durable start attempt an item is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartAttempt {
    pub identity: WorkIdentity,
    /// 1 for the first failure; each failed Retry opens the next.
    pub generation: u64,
    pub request: serde_json::Value,
    pub message: String,
    /// Set once, when tendd took the item's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<TakenChoice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartChoice {
    Retry,
    EditDraft,
    Discard,
    /// Declined, or an answer that is none of the three: nothing runs.
    None,
}

impl StartChoice {
    /// The choice an answer names: an option's text or its number.
    #[must_use]
    pub fn from_answer(answer: &str) -> Self {
        let answer = answer.trim().trim_end_matches('.').to_ascii_lowercase();
        match answer.as_str() {
            "1" | "retry" => Self::Retry,
            "2" | "edit draft" | "edit" => Self::EditDraft,
            "3" | "discard" => Self::Discard,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakenChoice {
    pub choice: StartChoice,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The choice has been carried out (or found to need nothing).
    #[serde(default)]
    pub done: bool,
}

/// One answer for the executor to carry out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartChoiceTask {
    pub item_id: String,
    pub attempt: StartAttempt,
    pub choice: StartChoice,
}

pub(super) fn attempt_of(request: &CollaborationRequest) -> Option<&StartAttempt> {
    if request.from.agent_session_id != START_FAILED_SESSION || !request.to.console {
        return None;
    }
    request.system_ask.as_ref()?.start.as_deref()
}

/// Whether `request` is a "did not start" item: its answers are control
/// actions, which need operate authority on the task's own host.
#[must_use]
pub fn is_start_item(request: &CollaborationRequest) -> bool {
    attempt_of(request).is_some()
}

/// Why an answer to a "did not start" item is refused from somewhere that
/// cannot operate the task's host.
pub const NEEDS_OPERATE: &str = "Retry, Edit draft and Discard change the task: answer it with operate access on the task's own host (Tend for Mac or the terminal there, or its dashboard from a device allowed to operate)";

fn attempt_mut(request: &mut CollaborationRequest) -> Option<&mut StartAttempt> {
    if request.from.agent_session_id != START_FAILED_SESSION || !request.to.console {
        return None;
    }
    request.system_ask.as_mut()?.start.as_deref_mut()
}

fn console_room() -> RoomId {
    RoomId {
        host: CONSOLE_PANE.into(),
        socket: None,
        window_id: CONSOLE_PANE.into(),
    }
}

fn body(attempt: &StartAttempt, title: Option<&str>) -> String {
    let name = title.filter(|title| !title.trim().is_empty()).map_or_else(
        || attempt.identity.work_id.clone(),
        |title| format!("{title} ({})", attempt.identity.work_id),
    );
    format!(
        "The task {name} did not start: {}\nRetry starts it again as the same task (an agent that did start is reused, never doubled). Edit draft puts it back with your drafts. Discard closes it.",
        attempt.message.trim()
    )
}

fn card(
    attempt: StartAttempt,
    title: Option<&str>,
    id: String,
    now: OffsetDateTime,
) -> Result<CollaborationRequest, CollaborationError> {
    let mut from = Participant::console(console_room());
    from.console = false;
    from.agent_kind = crate::AgentKind::Task;
    from.agent_session_id = START_FAILED_SESSION.into();
    from.pane = START_FAILED_PANE.into();
    from.alias = Some("Tend start".into());
    let to = Participant::console(console_room());
    // Every other field takes its declared default.
    let mut request: CollaborationRequest = serde_json::from_value(serde_json::json!({
        "id": id,
        "from": from,
        "to": to,
        "kind": RequestKind::Question,
        "body": "",
        "expects_reply": true,
        "work_mode": WorkMode::ReadOnly,
        "status": RequestStatus::Queued,
        "created_at": now.format(&time::format_description::well_known::Rfc3339)
            .map_err(|error| CollaborationError::InvalidDecision(error.to_string()))?,
    }))
    .map_err(|error| CollaborationError::InvalidDecision(format!("start card: {error}")))?;
    request.body = body(&attempt, title);
    request.human_action = Some(HumanAction::Choice);
    request.workspace_id = Some(attempt.identity.workspace_id.clone());
    request.work_id = Some(attempt.identity.work_id.clone());
    request.decision = Some(crate::decision::Decision {
        needed: Some("Start it again, edit it, or discard it?".into()),
        options: vec![RETRY.into(), EDIT_DRAFT.into(), DISCARD.into()],
        recommendation: None,
        evidence: Vec::new(),
        deadline: None,
    });
    // Nobody is woken for the answer: tendd reads it off this item.
    request.reply_wake = Some(super::ReplyWake::Released {
        reason: super::ReplyWakeRelease::Withdrawn,
        at: now,
    });
    request.system_ask = Some(super::system_asks::SystemAskState {
        subject_session: START_FAILED_SESSION.into(),
        start: Some(Box::new(attempt)),
        ..super::system_asks::SystemAskState::default()
    });
    Ok(request)
}

pub(super) fn same_work(request: &CollaborationRequest, identity: &WorkIdentity) -> bool {
    attempt_of(request).is_some_and(|attempt| attempt.identity == *identity)
}

fn cancelled(mut request: CollaborationRequest, now: OffsetDateTime) -> CollaborationRequest {
    request.status = RequestStatus::Cancelled;
    request.reply = Some(CollaborationReply {
        status: RequestStatus::Cancelled,
        body: "The task started; nothing to decide.".into(),
        report: None,
        operator_approval: None,
        artifacts: Vec::new(),
        at: now,
        submission: None,
    });
    request
}

impl super::CollaborationStore {
    /// Open (or refresh) the item for a start that did not start. One open
    /// item per Work: a second failure while it is open updates its reason;
    /// a failure after its answer was taken (a Retry that failed again)
    /// opens the next generation and finishes the taken one.
    pub async fn report_start_failure(
        &self,
        report: StartFailureReport,
    ) -> Result<CollaborationRequest, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let now = OffsetDateTime::now_utc();
        let mut items: Vec<CollaborationRequest> = self
            .requests
            .read()
            .await
            .values()
            .filter(|request| same_work(request, &report.identity))
            .cloned()
            .collect();
        items.sort_by_key(|item| attempt_of(item).map_or(0, |attempt| attempt.generation));
        let latest = items.last().cloned();
        // A Retry's failure, reported late: only while its attempt is the
        // newest and still being retried. A start that ran its agent since,
        // or a newer failure, has moved the item on.
        if let Some(generation) = report.attempt {
            let retrying = latest.as_ref().and_then(attempt_of).is_some_and(|attempt| {
                attempt.generation == generation
                    && attempt.taken.as_ref().is_some_and(|taken| !taken.done)
            });
            if !retrying {
                if let Some(latest) = latest {
                    return Ok(latest);
                }
            }
        }
        let mut rows = Vec::new();
        let open = latest
            .as_ref()
            .filter(|item| item.needs_human_response() && item.reply.is_none());
        let item = if let Some(open) = open {
            let mut open = open.clone();
            if let Some(attempt) = attempt_mut(&mut open) {
                let replay_changed = attempt.request != report.request;
                attempt.message.clone_from(&report.message);
                attempt.request.clone_from(&report.request);
                let updated_body = body(attempt, report.title.as_deref());
                if replay_changed || open.body != updated_body {
                    open.body = updated_body;
                    open.append_update(
                        open.from.clone(),
                        "The saved start details changed. Review them before deciding.".into(),
                        now,
                    );
                }
            }
            open
        } else {
            let generation = latest
                .as_ref()
                .and_then(attempt_of)
                .map_or(1, |attempt| attempt.generation + 1);
            if let Some(mut taken) = latest.filter(|item| {
                attempt_of(item)
                    .and_then(|attempt| attempt.taken.as_ref())
                    .is_some_and(|taken| !taken.done)
            }) {
                if let Some(choice) =
                    attempt_mut(&mut taken).and_then(|attempt| attempt.taken.as_mut())
                {
                    choice.done = true;
                }
                rows.push(taken);
            }
            card(
                StartAttempt {
                    identity: report.identity.clone(),
                    generation,
                    request: report.request.clone(),
                    message: report.message.clone(),
                    taken: None,
                },
                report.title.as_deref(),
                super::next_request_id(now),
                now,
            )?
        };
        rows.push(item.clone());
        self.commit_request_rows(&rows).await?;
        self.publish_change();
        tracing::info!(
            request_id = item.id,
            work = report.identity.key(),
            "a task did not start; opened its Your turn item",
        );
        Ok(item)
    }

    /// The Work started: close its open item and finish a taken Retry.
    /// From a Retry (`attempt`), only that generation's items: an item a
    /// later failure opened is left for the person. Returns how many items
    /// changed.
    pub async fn settle_start(
        &self,
        identity: &WorkIdentity,
        attempt: Option<u64>,
    ) -> Result<usize, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let now = OffsetDateTime::now_utc();
        let rows: Vec<CollaborationRequest> = self
            .requests
            .read()
            .await
            .values()
            .filter(|request| same_work(request, identity))
            .filter(|request| {
                attempt.is_none_or(|generation| {
                    attempt_of(request).is_some_and(|a| a.generation == generation)
                })
            })
            .filter_map(|request| {
                if request.needs_human_response() && request.reply.is_none() {
                    return Some(cancelled(request.clone(), now));
                }
                let mut request = request.clone();
                let taken = attempt_mut(&mut request)?.taken.as_mut()?;
                if taken.done {
                    return None;
                }
                taken.done = true;
                Some(request)
            })
            .collect();
        if rows.is_empty() {
            return Ok(0);
        }
        self.commit_request_rows(&rows).await?;
        self.publish_change();
        Ok(rows.len())
    }

    /// Take every answered item's answer once, and return what still needs
    /// carrying out: the answers taken now, and taken ones not yet done
    /// (`include_unfinished`, at start). An answer to an item a newer
    /// generation of its attempt has replaced is taken as nothing.
    pub async fn take_start_choices(
        &self,
        include_unfinished: bool,
    ) -> Result<Vec<StartChoiceTask>, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let now = OffsetDateTime::now_utc();
        let requests = self.requests.read().await;
        let newest = |identity: &WorkIdentity| {
            requests
                .values()
                .filter(|request| same_work(request, identity))
                .filter_map(attempt_of)
                .map(|attempt| attempt.generation)
                .max()
                .unwrap_or(0)
        };
        let mut rows = Vec::new();
        let mut tasks = Vec::new();
        for request in requests.values() {
            let Some(attempt) = attempt_of(request) else {
                continue;
            };
            match (&attempt.taken, &request.reply) {
                (None, Some(reply)) => {
                    let choice = if attempt.generation < newest(&attempt.identity)
                        || reply.status != RequestStatus::Completed
                    {
                        StartChoice::None
                    } else {
                        StartChoice::from_answer(&reply.body)
                    };
                    let mut row = request.clone();
                    if let Some(attempt) = attempt_mut(&mut row) {
                        attempt.taken = Some(TakenChoice {
                            choice,
                            at: now,
                            done: choice == StartChoice::None,
                        });
                    }
                    if choice != StartChoice::None {
                        tasks.push(StartChoiceTask {
                            item_id: row.id.clone(),
                            attempt: attempt_of(&row).cloned().expect("start item"),
                            choice,
                        });
                    }
                    rows.push(row);
                }
                (Some(taken), _) if include_unfinished && !taken.done => {
                    tasks.push(StartChoiceTask {
                        item_id: request.id.clone(),
                        attempt: attempt.clone(),
                        choice: taken.choice,
                    });
                }
                _ => {}
            }
        }
        drop(requests);
        if !rows.is_empty() {
            self.commit_request_rows(&rows).await?;
            self.publish_change();
        }
        tasks.sort_by(|a, b| a.item_id.cmp(&b.item_id));
        Ok(tasks)
    }

    /// The taken answer on `item_id` has been carried out.
    pub async fn finish_start_choice(&self, item_id: &str) -> Result<(), CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let mut staged = self.stage_request_rows(&[item_id]).await;
        let Some(row) = staged.get_mut(item_id) else {
            return Ok(());
        };
        let Some(taken) = attempt_mut(row).and_then(|attempt| attempt.taken.as_mut()) else {
            return Ok(());
        };
        if taken.done {
            return Ok(());
        }
        taken.done = true;
        let row = row.clone();
        self.commit_request_rows(&[row]).await?;
        self.publish_change();
        Ok(())
    }

    /// The attempt `item_id`'s taken answer is about, only while that answer
    /// may still be carried out: taken and not finished, and its generation
    /// still the Work's newest. A start that ran its agent since (which
    /// settles the item) or a newer failure makes it `None`.
    pub async fn current_start_choice(&self, item_id: &str) -> Option<StartAttempt> {
        let requests = self.requests.read().await;
        let attempt = requests.get(item_id).and_then(attempt_of)?;
        if attempt.taken.as_ref().is_none_or(|taken| taken.done) {
            return None;
        }
        let newest = requests
            .values()
            .filter(|request| same_work(request, &attempt.identity))
            .filter_map(attempt_of)
            .map(|attempt| attempt.generation)
            .max()?;
        (newest == attempt.generation).then(|| attempt.clone())
    }

    /// Whether `request_id` is a "did not start" item ([`is_start_item`]).
    pub async fn is_start_item(&self, request_id: &str) -> bool {
        self.requests
            .read()
            .await
            .get(request_id)
            .is_some_and(is_start_item)
    }

    /// The start attempt an item is about, if it is a start item.
    pub async fn start_attempt(&self, item_id: &str) -> Option<StartAttempt> {
        self.requests
            .read()
            .await
            .get(item_id)
            .and_then(attempt_of)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{CollaborationOptions, CollaborationStore};
    use std::sync::Arc;

    fn work() -> WorkIdentity {
        WorkIdentity::new("web", "TASK-FIX-LOGIN-1A2B3C4D")
    }

    fn report(message: &str) -> StartFailureReport {
        StartFailureReport {
            identity: work(),
            title: Some("Fix login".into()),
            message: message.into(),
            request: serde_json::json!({"prompt": "Fix login", "selected": "/tmp/web",
                "work_id": "TASK-FIX-LOGIN-1A2B3C4D"}),
            attempt: None,
        }
    }

    fn console() -> Participant {
        Participant::console(console_room())
    }

    async fn answer(store: &Arc<CollaborationStore>, id: &str, body: &str) {
        store
            .reply(
                &console(),
                id,
                RequestStatus::Completed,
                body.into(),
                vec![],
            )
            .await
            .unwrap();
    }

    async fn open_items(store: &CollaborationStore) -> Vec<CollaborationRequest> {
        store
            .requests
            .read()
            .await
            .values()
            .filter(|request| attempt_of(request).is_some() && request.needs_human_response())
            .cloned()
            .collect()
    }

    #[tokio::test]
    async fn a_failed_start_is_one_question_with_three_answers_for_the_person() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let item = store
            .report_start_failure(report("tmux is gone"))
            .await
            .unwrap();
        assert!(item.needs_human_response(), "in the person's turn");
        assert!(item.body.contains("Fix login") && item.body.contains("tmux is gone"));
        assert_eq!(
            item.decision.as_ref().unwrap().options,
            vec![RETRY, EDIT_DRAFT, DISCARD]
        );
        assert_eq!(item.work_id.as_deref(), Some("TASK-FIX-LOGIN-1A2B3C4D"));
        // Not a recovery or reply-wake ask: no sweep closes it for a parent.
        assert!(super::super::system_asks::system_ask_kind(&item).is_none());

        // The same start failing again refreshes the one open item.
        let again = store
            .report_start_failure(report("still gone"))
            .await
            .unwrap();
        assert_eq!(again.id, item.id);
        assert!(again.body.contains("still gone"));
        assert_eq!(open_items(&store).await.len(), 1);
    }

    #[tokio::test]
    async fn refreshing_the_replay_fences_an_old_retry_without_creating_a_new_attempt() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let failure = report("no pane");
        let item = store.report_start_failure(failure.clone()).await.unwrap();

        let mut changed = failure;
        changed.request["prompt"] = serde_json::json!("Use the revised instructions");
        let updated = store.report_start_failure(changed.clone()).await.unwrap();
        let unchanged = store.report_start_failure(changed).await.unwrap();
        assert_eq!(updated.id, item.id);
        assert_eq!(attempt_generation(&updated), attempt_generation(&item));
        assert_eq!(updated.generation(), item.generation() + 1);
        assert_eq!(unchanged.generation(), updated.generation());

        let mut action = StartRecovery {
            id: item.id.clone(),
            generation: item.generation(),
            attempt: attempt_generation(&updated).unwrap(),
            choice: StartChoice::Retry,
            submission: crate::decision::Submission {
                key: uuid::Uuid::new_v4().to_string(),
                actor: "web:token".into(),
                by: None,
            },
        };
        assert!(store.recover_start(action.clone()).await.is_err());
        assert!(store.take_start_choices(false).await.unwrap().is_empty());

        action.generation = updated.generation();
        store.recover_start(action).await.unwrap();
        let taken = store.take_start_choices(false).await.unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(
            taken[0].attempt.request["prompt"],
            "Use the revised instructions"
        );
    }

    #[tokio::test]
    async fn retry_is_taken_once_and_a_failed_retry_opens_the_next_generation() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let item = store.report_start_failure(report("no pane")).await.unwrap();
        answer(&store, &item.id, RETRY).await;

        let taken = store.take_start_choices(false).await.unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].choice, StartChoice::Retry);
        assert_eq!(taken[0].attempt.generation, 1);
        // A second scan, a second device, the same answer: nothing more runs.
        assert!(store.take_start_choices(false).await.unwrap().is_empty());

        // The Retry failed before a pane existed: the card is back, next generation.
        let next = store
            .report_start_failure(report("no pane again"))
            .await
            .unwrap();
        assert_ne!(next.id, item.id);
        assert_eq!(attempt_of(&next).unwrap().generation, 2);
        let first = store.start_attempt(&item.id).await.unwrap();
        assert!(first.taken.unwrap().done, "the failed Retry is finished");
        assert!(store.take_start_choices(true).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unfinished_retry_runs_again_only_after_a_restart() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let item = store.report_start_failure(report("no pane")).await.unwrap();
        answer(&store, &item.id, "1").await;
        assert_eq!(store.take_start_choices(false).await.unwrap().len(), 1);
        // The daemon stopped mid-start: at the next start it is run again
        // (the replay reuses a surviving pane), never during this run.
        assert!(store.take_start_choices(false).await.unwrap().is_empty());
        let again = store.take_start_choices(true).await.unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].choice, StartChoice::Retry);
        store.finish_start_choice(&item.id).await.unwrap();
        assert!(store.take_start_choices(true).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_started_task_closes_its_item_and_an_old_items_answer_does_nothing() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = store.report_start_failure(report("no pane")).await.unwrap();
        answer(&store, &first.id, RETRY).await;
        store.take_start_choices(false).await.unwrap();
        let second = store.report_start_failure(report("again")).await.unwrap();

        // Answering an item a newer generation replaced is fenced off.
        let mut stale = store.requests.read().await[&first.id].clone();
        if let Some(attempt) = attempt_mut(&mut stale) {
            attempt.taken = None;
        }
        store.put_rows_for_test(&[stale]).await;
        assert!(store.take_start_choices(false).await.unwrap().is_empty());

        // The task started some other way (the backlog, the CLI).
        assert_eq!(store.settle_start(&work(), None).await.unwrap(), 1);
        assert!(open_items(&store).await.is_empty());
        let closed = store.requests.read().await[&second.id].clone();
        assert_eq!(closed.status, RequestStatus::Cancelled);
        assert_eq!(store.settle_start(&work(), None).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn edit_discard_and_unknown_answers() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let item = store.report_start_failure(report("no pane")).await.unwrap();
        answer(&store, &item.id, "Edit draft").await;
        let taken = store.take_start_choices(false).await.unwrap();
        assert_eq!(taken[0].choice, StartChoice::EditDraft);

        let other = WorkIdentity::new("web", "TASK-OTHER-1");
        let item = store
            .report_start_failure(StartFailureReport {
                identity: other.clone(),
                ..report("x")
            })
            .await
            .unwrap();
        answer(&store, &item.id, "maybe later").await;
        assert!(
            store.take_start_choices(false).await.unwrap().is_empty(),
            "an answer that is none of the three runs nothing"
        );
        assert_eq!(StartChoice::from_answer(" discard. "), StartChoice::Discard);
        assert_eq!(StartChoice::from_answer("3"), StartChoice::Discard);
    }

    #[tokio::test]
    async fn late_reports_change_only_the_attempt_they_are_for() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let first = store.report_start_failure(report("no pane")).await.unwrap();
        answer(&store, &first.id, RETRY).await;
        store.take_start_choices(false).await.unwrap();
        // Generation 1's Retry is in flight; a newer failure opens generation 2.
        let second = store
            .report_start_failure(StartFailureReport {
                attempt: Some(1),
                ..report("failed again")
            })
            .await
            .unwrap();
        assert_eq!(attempt_of(&second).unwrap().generation, 2);
        // A late failure for generation 1 is not generation 2's.
        let late = store
            .report_start_failure(StartFailureReport {
                attempt: Some(1),
                ..report("late")
            })
            .await
            .unwrap();
        assert_eq!(late.id, second.id);
        assert!(!late.body.contains("late"), "generation 2 is unchanged");
        // A late success for generation 1 leaves generation 2's card open.
        assert_eq!(store.settle_start(&work(), Some(1)).await.unwrap(), 0);
        assert_eq!(open_items(&store).await.len(), 1);
        // Generation 2's own success closes it.
        assert_eq!(store.settle_start(&work(), Some(2)).await.unwrap(), 1);
        assert!(open_items(&store).await.is_empty());
    }
}
