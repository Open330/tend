//! A task's own agent reports its result when its turn ends.
//!
//! `tend new` and Start a task launch one agent bound to a Work. The person
//! accepts that Work's result in Your turn, but a provider started with its
//! own permissions and no Tend MCP never files one (`tend_file_result`,
//! `tend work done`), so a finished task stayed In progress with nothing to
//! accept. When the provider's own hook ends a turn (Working → Idle) for a
//! session whose launch record proves it is that Work's task agent
//! ([`crate::launch_identity::LaunchIdentities::bound_work`]), tendd files
//! the turn's response on the Work as the agent's result.
//!
//! Nothing here guesses: the trigger is a hook transition, the binding is
//! the launch record's proof, and filing only puts a card in front of the
//! person. A pipeline alias reports through `tend work done` as before; an
//! agent that filed its own result during the turn is left alone; an older
//! turn result still open is withdrawn as replaced.

use crate::dashboard::work_store::SharedWorkStore;
use crate::provenance::StateSource;
use crate::review::{
    ActorKind, DispositionKind, NewReview, ReviewActor, ReviewItem, ReviewStore, ReviewTarget,
};
use crate::state::{Agent, SharedStore, Transition};
use crate::work::WorkStage;
use crate::AgentState;
use time::OffsetDateTime;

/// Idempotency-key prefix of the results filed here.
pub const KEY_PREFIX: &str = "turn-result:";
/// The review store's summary limit.
const MAX_SUMMARY_BYTES: usize = 1024;
/// How many of the Work's newest items to look at for this turn's own.
const RECENT_ITEMS: usize = 20;

/// The agent whose turn `transition` ended with a response, when a hook said
/// so.
#[must_use]
pub fn ended_turn(transition: &Transition) -> Option<&Agent> {
    let agent = transition.agent.as_ref();
    let by_hook = agent
        .state_source
        .as_ref()
        .is_some_and(|source| source.source == StateSource::Hook);
    (transition.from == AgentState::Working
        && transition.to == AgentState::Idle
        && by_hook
        && agent
            .last_response
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty()))
    .then_some(agent)
}

/// File `agent`'s ended turn as its task's result. `None` when the turn is
/// not a task agent's, or the result is already there.
pub async fn file(
    store: &SharedStore,
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    agent: &Agent,
) -> Option<ReviewItem> {
    let response = agent.last_response.as_deref()?;
    let binding = store.launch_bound_work(&agent.session_id).await?;
    if binding.alias.is_some() {
        return None;
    }
    let work = binding.work.clone();
    let record = works.lock().await.get(&work)?;
    if record.metadata.stage == WorkStage::Done {
        return None;
    }
    let recent = reviews
        .for_work(
            work.workspace_id.clone(),
            work.work_id.clone(),
            RECENT_ITEMS,
            true,
        )
        .await
        .ok()?
        .items;
    let turn_began = agent.last_prompt_at.unwrap_or(agent.started_at);
    if recent
        .iter()
        .any(|item| !is_turn_result(item) && item.requested_at >= turn_began)
    {
        // The agent reported its own result in this turn.
        return None;
    }
    let mut review = NewReview {
        target: ReviewTarget::Work {
            workspace: work.workspace_id.clone(),
            work: work.work_id.clone(),
            alias: None,
            pipeline_generation: None,
        },
        summary: summary(response),
        anchor: None,
        idempotency_key: Some(key(&agent.session_id, agent.state_entered_at)),
        requested_by: actor(),
        decision: None,
    };
    let verification = match crate::work_verify::verify(works, &work).await {
        crate::work_verify::Gate::NoChecks => None,
        crate::work_verify::Gate::Passed(outcomes) => {
            crate::work_verify::attach(&mut review.decision, &outcomes);
            Some(crate::work_verify::Verification::new(outcomes))
        }
        crate::work_verify::Gate::Failed(_) => {
            tracing::info!(
                work = work.key(),
                "turn result held: the Work's checks failed"
            );
            return None;
        }
    };
    let item = match reviews
        .create_bound(review, verification, Some(binding))
        .await
    {
        Ok(item) => item,
        Err(error) => {
            tracing::warn!(%error, work = work.key(), "could not file the turn's result");
            return None;
        }
    };
    withdraw(
        reviews,
        &recent,
        &item.id,
        "replaced by the agent's next turn",
    )
    .await;
    tracing::info!(
        item = item.id,
        work = work.key(),
        "filed the task agent's turn result"
    );
    Some(item)
}

/// An agent's own result filed on a Work replaces the turn results still
/// open there: the person accepts the one the agent reported.
pub async fn superseded_by(reviews: &ReviewStore, item: &ReviewItem) {
    if is_turn_result(item) || item.requested_by.kind != ActorKind::Agent {
        return;
    }
    let ReviewTarget::Work {
        workspace, work, ..
    } = &item.target
    else {
        return;
    };
    let Ok(page) = reviews
        .for_work(workspace.clone(), work.clone(), RECENT_ITEMS, true)
        .await
    else {
        return;
    };
    withdraw(
        reviews,
        &page.items,
        &item.id,
        "replaced by the agent's own result",
    )
    .await;
}

async fn withdraw(reviews: &ReviewStore, items: &[ReviewItem], keep: &str, why: &str) {
    for older in items
        .iter()
        .filter(|old| old.id != keep && old.is_open() && is_turn_result(old))
    {
        if let Err(error) = reviews
            .dispose(
                older.id.clone(),
                DispositionKind::Withdrawn,
                actor(),
                Some(why.into()),
            )
            .await
        {
            tracing::warn!(%error, item = older.id, "could not withdraw a turn result");
        }
    }
}

fn actor() -> ReviewActor {
    ReviewActor {
        kind: ActorKind::Agent,
        label: Some("task agent (turn ended)".into()),
    }
}

fn is_turn_result(item: &ReviewItem) -> bool {
    item.idempotency_key
        .as_deref()
        .is_some_and(|key| key.starts_with(KEY_PREFIX))
}

fn key(session: &str, ended: OffsetDateTime) -> String {
    format!("{KEY_PREFIX}{session}:{}", ended.unix_timestamp_nanos())
}

/// The response as a summary the store accepts: no control characters
/// besides newlines and tabs, at most [`MAX_SUMMARY_BYTES`].
fn summary(response: &str) -> String {
    let clean: String = response
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let clean = clean.trim().to_owned();
    if clean.len() <= MAX_SUMMARY_BYTES {
        return clean;
    }
    let mut end = MAX_SUMMARY_BYTES - '…'.len_utf8();
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &clean[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentEvent, AgentId, AgentKind, Store};

    fn id() -> AgentId {
        AgentId {
            kind: AgentKind::ClaudeCode,
            session_id: "c2d8ad39-2210-40c0-b748-37d23103c115".into(),
            surface: None,
            pane: Some("%4".into()),
            tmux_socket: Some("/nonexistent/turn-result/default".into()),
            cwd: None,
        }
    }

    async fn turn(store: &SharedStore, response: Option<&str>) {
        let at = OffsetDateTime::now_utc();
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id(),
                prompt: "Write a greeting in greeting.txt".into(),
                at,
            })
            .await;
        store
            .apply(&AgentEvent::TurnStopped {
                id: id(),
                response: response.map(Into::into),
                recap: None,
                ai_title: None,
                idle_confirmed: false,
                at,
            })
            .await;
    }

    fn ended(transitions: &mut tokio::sync::broadcast::Receiver<Transition>) -> Option<Agent> {
        let mut found = None;
        while let Ok(transition) = transitions.try_recv() {
            if let Some(agent) = ended_turn(&transition) {
                found = Some(agent.clone());
            }
        }
        found
    }

    #[tokio::test]
    async fn a_hooked_turn_with_a_response_ends_a_turn() {
        let store = Store::shared();
        let mut transitions = store.subscribe();
        turn(&store, Some("I created greeting.txt.")).await;
        let agent = ended(&mut transitions).expect("the turn ended");
        assert_eq!(
            agent.last_response.as_deref(),
            Some("I created greeting.txt.")
        );
    }

    #[tokio::test]
    async fn a_turn_without_a_response_files_nothing() {
        let store = Store::shared();
        let mut transitions = store.subscribe();
        turn(&store, None).await;
        assert!(ended(&mut transitions).is_none());
    }

    #[tokio::test]
    async fn a_session_no_launch_record_binds_gets_no_result() {
        // Adopted agents, and sessions Tend did not name, have no Work to
        // file on: their turns stay the person's business.
        let store = Store::shared();
        let mut transitions = store.subscribe();
        turn(&store, Some("done")).await;
        let agent = ended(&mut transitions).expect("the turn ended");
        let reviews = ReviewStore::in_memory();
        let works = std::sync::Arc::new(tokio::sync::Mutex::new(
            crate::dashboard::work_store::WorkStore::memory(),
        ));
        assert!(file(&store, &reviews, &works, &agent).await.is_none());
        assert!(reviews
            .list(crate::review::ReviewQuery {
                open_only: false,
                oldest_first: false,
                limit: 10,
                offset: 0,
            })
            .await
            .unwrap()
            .items
            .is_empty());
    }

    #[test]
    fn a_summary_fits_the_store() {
        assert_eq!(
            summary("  Wrote greeting.txt\u{7}\n\u{0} "),
            "Wrote greeting.txt"
        );
        let long = "가".repeat(600);
        let short = summary(&long);
        assert!(short.len() <= MAX_SUMMARY_BYTES);
        assert!(short.ends_with('…'));
    }

    #[tokio::test]
    async fn an_agents_own_result_withdraws_the_open_turn_result() {
        let reviews = ReviewStore::in_memory();
        let on_work = |key: Option<&str>, kind| NewReview {
            target: ReviewTarget::Work {
                workspace: "greet".into(),
                work: "TASK-1".into(),
                alias: None,
                pipeline_generation: None,
            },
            summary: "greeting.txt says hello".into(),
            anchor: None,
            idempotency_key: key.map(Into::into),
            requested_by: ReviewActor { kind, label: None },
            decision: None,
        };
        let turn = reviews
            .create(on_work(Some("turn-result:s:1"), ActorKind::Agent))
            .await
            .unwrap();
        // A person's own record replaces nothing.
        let person = reviews
            .create(on_work(None, ActorKind::User))
            .await
            .unwrap();
        superseded_by(&reviews, &person).await;
        assert!(reviews.get(turn.id.clone()).await.unwrap().is_open());
        let own = reviews
            .create(on_work(None, ActorKind::Agent))
            .await
            .unwrap();
        superseded_by(&reviews, &own).await;
        let turn = reviews.get(turn.id).await.unwrap();
        assert_eq!(
            turn.disposition.map(|d| d.kind),
            Some(DispositionKind::Withdrawn)
        );
        assert!(reviews.get(own.id).await.unwrap().is_open());
    }

    #[test]
    fn keys_are_per_turn_and_recognisable() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let a = key("s", at);
        let b = key("s", at + time::Duration::seconds(1));
        assert_ne!(a, b);
        assert!(a.starts_with(KEY_PREFIX));
    }
}
