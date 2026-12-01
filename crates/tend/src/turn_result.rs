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
//! person. A pipeline alias reports through `tend work done` as before; a
//! turn that ends with a question is the agent waiting, not a result; the
//! final checks and the filing are one review-store transaction under the
//! Work lock, so an acceptance, the agent's own result or a later turn
//! always wins over a turn result still being verified.

use crate::dashboard::work_store::SharedWorkStore;
use crate::provenance::StateSource;
use crate::review::{
    ActorKind, NewReview, ReviewActor, ReviewItem, ReviewStore, ReviewTarget, TurnClaim,
};
use crate::state::{Agent, SharedStore, Transition};
use crate::work::WorkStage;
use crate::AgentState;
use time::OffsetDateTime;

/// Idempotency-key prefix of the results filed here.
pub const KEY_PREFIX: &str = "turn-result:";
/// The review store's summary limit.
const MAX_SUMMARY_BYTES: usize = 1024;

/// The agent whose turn `transition` ended with a response, when a hook said
/// so and the response is not a question back to the person (an agent
/// asking is waiting on an answer, not offering a result to accept).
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
        && agent.awaiting_reply().is_none()
        && agent
            .last_response
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty()))
    .then_some(agent)
}

// The local Codex wrapper first has to see the rollout held open by the
// launched process. A quick turn can finish before that proof is published.
async fn turn_binding(
    store: &SharedStore,
    agent: &Agent,
) -> Option<crate::launch_identity::LaunchBinding> {
    let delays: &[u64] = if agent.kind == crate::AgentKind::Codex {
        &[0, 150, 400, 900, 1_500]
    } else {
        &[0]
    };
    for &delay in delays {
        if delay != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        if let Some(binding) = store.launch_bound_work(&agent.session_id).await {
            return Some(binding);
        }
    }
    None
}

/// File `agent`'s ended turn as its task's result. `None` when the turn is
/// not a task agent's, is no longer its current turn, or something newer
/// already stands on the Work (see [`ReviewStore::create_turn_result`]).
pub async fn file(
    store: &SharedStore,
    reviews: &ReviewStore,
    works: &SharedWorkStore,
    agent: &Agent,
) -> Option<ReviewItem> {
    let response = agent.last_response.as_deref()?;
    let binding = turn_binding(store, agent).await?;
    if binding.alias.is_some() {
        return None;
    }
    let work = binding.work.clone();
    if works.lock().await.get(&work)?.metadata.stage == WorkStage::Done {
        return None;
    }
    let began = agent.last_prompt_at.unwrap_or(agent.started_at);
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
    // Checks can take minutes. Still this agent's current turn: no newer
    // prompt arrived meanwhile (that turn files its own result).
    let current = store
        .snapshot()
        .await
        .into_iter()
        .find(|row| row.session_id == agent.session_id)
        .is_some_and(|row| row.last_prompt_at == agent.last_prompt_at);
    if !current
        || (agent.kind == crate::AgentKind::Codex
            && store.launch_bound_work(&agent.session_id).await.as_ref() != Some(&binding))
    {
        return None;
    }
    // Held across the final stage check and the filing, so the Work is not
    // closed in between; the review transaction refuses a turn an
    // acceptance, the agent's own result or a later turn has overtaken.
    let works = works.lock().await;
    if works.get(&work)?.metadata.stage == WorkStage::Done {
        return None;
    }
    let claim = TurnClaim {
        began,
        prefix: KEY_PREFIX,
        ended: agent.state_entered_at.unix_timestamp_nanos(),
    };
    let filed = reviews
        .create_turn_result(review, verification, Some(binding), claim)
        .await;
    drop(works);
    match filed {
        Ok(Some(item)) => {
            tracing::info!(
                item = item.id,
                work = work.key(),
                "filed the task agent's turn result"
            );
            Some(item)
        }
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, work = work.key(), "could not file the turn's result");
            None
        }
    }
}

/// An agent's own result filed on a Work replaces the turn results still
/// open there: the person accepts the one the agent reported.
pub async fn superseded_by(reviews: &ReviewStore, item: &ReviewItem) {
    if is_turn_result(item) || item.requested_by.kind != ActorKind::Agent {
        return;
    }
    if !matches!(item.target, ReviewTarget::Work { .. }) {
        return;
    }
    if let Err(error) = reviews
        .withdraw_turn_results(
            item.clone(),
            KEY_PREFIX,
            actor(),
            "replaced by the agent's own result".into(),
        )
        .await
    {
        tracing::warn!(%error, item = item.id, "could not withdraw turn results");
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
    use crate::review::DispositionKind;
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

    fn result_on_work(key: Option<String>, kind: ActorKind) -> NewReview {
        NewReview {
            target: ReviewTarget::Work {
                workspace: "greet".into(),
                work: "TASK-1".into(),
                alias: None,
                pipeline_generation: None,
            },
            summary: "greeting.txt says hello".into(),
            anchor: None,
            idempotency_key: key,
            requested_by: ReviewActor { kind, label: None },
            decision: None,
        }
    }

    /// One turn's result, as [`file`] files it after verification.
    async fn file_turn(
        reviews: &ReviewStore,
        began: OffsetDateTime,
        ended: OffsetDateTime,
    ) -> Option<ReviewItem> {
        reviews
            .create_turn_result(
                result_on_work(Some(key("s", ended)), ActorKind::Agent),
                None,
                None,
                TurnClaim {
                    began,
                    prefix: KEY_PREFIX,
                    ended: ended.unix_timestamp_nanos(),
                },
            )
            .await
            .unwrap()
    }

    async fn open(reviews: &ReviewStore, id: &str) -> bool {
        reviews.get(id.to_owned()).await.unwrap().is_open()
    }

    #[tokio::test]
    async fn turns_verified_out_of_order_leave_the_later_turn_open() {
        let t = OffsetDateTime::now_utc();
        let (one, two) = (t, t + time::Duration::seconds(10));
        // The later turn's verification finishes first: the earlier one is
        // stale when it lands.
        let reviews = ReviewStore::in_memory();
        let later = file_turn(&reviews, two, two).await.expect("later turn");
        assert!(file_turn(&reviews, one, one).await.is_none());
        assert!(open(&reviews, &later.id).await);
        // In order: the later turn replaces the earlier one.
        let reviews = ReviewStore::in_memory();
        let earlier = file_turn(&reviews, one, one).await.expect("earlier turn");
        let later = file_turn(&reviews, two, two).await.expect("later turn");
        assert!(!open(&reviews, &earlier.id).await);
        assert!(open(&reviews, &later.id).await);
        // The same turn twice files once.
        assert!(file_turn(&reviews, two, two).await.is_none());
    }

    #[tokio::test]
    async fn the_agents_own_result_during_verification_wins() {
        let began = OffsetDateTime::now_utc() - time::Duration::seconds(5);
        let reviews = ReviewStore::in_memory();
        let own = reviews
            .create(result_on_work(None, ActorKind::Agent))
            .await
            .unwrap();
        assert!(file_turn(&reviews, began, OffsetDateTime::now_utc())
            .await
            .is_none());
        assert!(open(&reviews, &own.id).await);
    }

    #[tokio::test]
    async fn an_accept_during_verification_files_nothing() {
        let t = OffsetDateTime::now_utc();
        let reviews = ReviewStore::in_memory();
        let first = file_turn(
            &reviews,
            t - time::Duration::seconds(60),
            t - time::Duration::seconds(50),
        )
        .await
        .unwrap();
        // The next turn begins; while its checks run the person accepts the
        // first result, which closes the task.
        let began = OffsetDateTime::now_utc();
        reviews
            .dispose(
                first.id.clone(),
                DispositionKind::Accepted,
                ReviewActor {
                    kind: ActorKind::User,
                    label: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(file_turn(
            &reviews,
            began - time::Duration::seconds(1),
            OffsetDateTime::now_utc()
        )
        .await
        .is_none());
    }

    #[tokio::test]
    async fn a_turn_that_asks_the_person_is_not_a_result() {
        let store = Store::shared();
        let mut transitions = store.subscribe();
        turn(
            &store,
            Some("Which file name should I use: greeting.txt or hello.txt?"),
        )
        .await;
        assert!(ended(&mut transitions).is_none());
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
