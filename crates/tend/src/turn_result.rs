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
/// asking is waiting on an answer, not offering a result to accept), nor an
/// earlier turn's that a turn without one left in place.
#[must_use]
pub fn ended_turn(transition: &Transition) -> Option<&Agent> {
    let agent = transition.agent.as_ref();
    let by_hook = agent
        .state_source
        .as_ref()
        .is_some_and(|source| source.source == StateSource::Hook);
    let earlier = agent
        .last_response_at
        .zip(agent.last_prompt_at)
        .is_some_and(|(answer, prompt)| answer < prompt);
    (transition.from == AgentState::Working
        && transition.to == AgentState::Idle
        && by_hook
        && !earlier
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
    // Checks can take minutes. Reconfirm the Codex launch before filing.
    if agent.kind == crate::AgentKind::Codex
        && store.launch_bound_work(&agent.session_id).await.as_ref() != Some(&binding)
    {
        return None;
    }
    // Held across the final checks and the filing, so the Work is not
    // closed in between; the review transaction refuses a turn an
    // acceptance, the agent's own result or a later turn has overtaken.
    let patch = reviews.capture_patch(&review).await;
    let works = works.lock().await;
    if works.get(&work)?.metadata.stage == WorkStage::Done || !current(store, agent).await {
        return None;
    }
    let claim = TurnClaim {
        began,
        prefix: KEY_PREFIX,
        ended: agent.state_entered_at.unix_timestamp_nanos(),
    };
    let filed = reviews
        .file_turn_result(review, verification, Some(binding), claim, patch)
        .await;
    drop(works);
    let item = match filed {
        Ok(Some(item)) => item,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(%error, work = work.key(), "could not file the turn's result");
            return None;
        }
    };
    // A prompt that arrived between the check above and the commit started
    // a newer turn; [`new_turn`] may have run before this item existed.
    if !current(store, agent).await {
        withdraw(reviews, &work, Some(item.id), NEW_TURN_NOTE).await;
        return None;
    }
    tracing::info!(
        item = item.id,
        work = work.key(),
        "filed the task agent's turn result"
    );
    Some(item)
}

/// Shown when a person accepts a turn result its agent has moved past.
pub const STALE: &str =
    "this result is out of date: the agent started another turn; accept its next result";

/// Record a person's Accept of `item` with `record`, unless `item` is a
/// turn result its agent has moved past (a prompt newer than the turn's
/// end, or working again). The check and the recording run under the agent
/// registry's read lock, so a new prompt is applied either before the check
/// (the Accept is refused) or after the acceptance is recorded (the card was
/// the agent's current turn when it was accepted), never in between. Every
/// Accept path (IPC, keyed or not; dashboard) records through this.
///
/// # Errors
/// [`STALE`] when the turn result is out of date.
pub async fn accept_fenced<T, F>(
    store: &SharedStore,
    item: &ReviewItem,
    record: F,
) -> Result<T, &'static str>
where
    F: std::future::Future<Output = T>,
{
    let Some((session, ended)) = turn_of(item) else {
        return Ok(record.await);
    };
    store
        .while_reading(&session, |row| async move {
            if row.is_some_and(|row| moved_past(&row, ended)) {
                Err(STALE)
            } else {
                Ok(record.await)
            }
        })
        .await
}

/// Whether accepting `item` now would accept a turn its agent has moved past.
pub async fn stale(store: &SharedStore, item: &ReviewItem) -> bool {
    let Some((session, ended)) = turn_of(item) else {
        return false;
    };
    store
        .while_reading(&session, |row| async move {
            row.is_some_and(|row| moved_past(&row, ended))
        })
        .await
}

fn turn_of(item: &ReviewItem) -> Option<(String, i128)> {
    let (session, ended) = item
        .idempotency_key
        .as_deref()?
        .strip_prefix(KEY_PREFIX)?
        .rsplit_once(':')?;
    Some((session.to_owned(), ended.parse().ok()?))
}

fn moved_past(row: &Agent, ended: i128) -> bool {
    row.state == AgentState::Working
        || row
            .last_prompt_at
            .is_some_and(|prompt| prompt.unix_timestamp_nanos() > ended)
}

/// The agent is still on the turn `agent` ended: no newer prompt since.
async fn current(store: &SharedStore, agent: &Agent) -> bool {
    store
        .snapshot()
        .await
        .into_iter()
        .find(|row| row.session_id == agent.session_id)
        .is_some_and(|row| row.last_prompt_at == agent.last_prompt_at)
}

/// The turn result a person could accept stays the agent's resting state:
/// when the task's agent starts another turn (Idle → Working), its open turn
/// results are withdrawn; the new turn files its own when it ends.
pub async fn new_turn(store: &SharedStore, reviews: &ReviewStore, agent: &Agent) {
    let Some(binding) = store.launch_bound_work(&agent.session_id).await else {
        return;
    };
    if binding.alias.is_none() {
        withdraw(reviews, &binding.work, None, NEW_TURN_NOTE).await;
    }
}

/// [`ReviewStore::create_superseding`]'s note on what an agent's own result
/// replaced.
pub const OWN_RESULT_NOTE: &str = "replaced by the agent's own result";
const NEW_TURN_NOTE: &str = "the agent started another turn";

async fn withdraw(
    reviews: &ReviewStore,
    work: &crate::work::WorkIdentity,
    only: Option<String>,
    note: &str,
) {
    if let Err(error) = reviews
        .withdraw_turn_results(work.clone(), KEY_PREFIX, only, actor(), note.into())
        .await
    {
        tracing::warn!(%error, work = work.key(), "could not withdraw turn results");
    }
}

/// The agent whose turn `transition` started (Idle → Working).
#[must_use]
pub fn started_turn(transition: &Transition) -> Option<&Agent> {
    (transition.from == AgentState::Idle && transition.to == AgentState::Working)
        .then_some(transition.agent.as_ref())
}

fn actor() -> ReviewActor {
    ReviewActor {
        kind: ActorKind::Agent,
        label: Some("task agent (turn ended)".into()),
    }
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
    // Never inside an external id (a reader other than the operator reads
    // the stored summary redacted).
    let end = crate::collaboration::redact::shape_safe_end(&clean, end);
    format!("{}…", &clean[..end])
}

#[cfg(test)]
mod tests {
    /// A stored summary's cut never ends inside an external id glued to the
    /// letters before it (no rule reads its head as one).
    #[test]
    fn a_summary_never_ends_inside_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let id = &identity["external:".len()..identity.rfind(':').unwrap()];
        let response = format!("{}{id} done", "a".repeat(super::MAX_SUMMARY_BYTES - 3 - 20));
        let summary = super::summary(&response);
        assert!(summary.len() <= super::MAX_SUMMARY_BYTES);
        assert!(!summary.contains("external_"), "{summary}");
    }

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
                last_input: None,
                background: None,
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

    /// The turn before can report its answer late; the turn that then ends
    /// without one does not hand it in as its own.
    #[tokio::test]
    async fn an_earlier_turns_answer_is_not_this_turns_result() {
        let store = Store::shared();
        let mut transitions = store.subscribe();
        let base = OffsetDateTime::now_utc();
        let at = |seconds| base + time::Duration::seconds(seconds);
        for (prompt, seconds) in [("one", 0), ("two", 20)] {
            store
                .apply(&AgentEvent::PromptSubmitted {
                    id: id(),
                    prompt: prompt.into(),
                    at: at(seconds),
                })
                .await;
        }
        for (response, seconds) in [(Some("One is done."), 10), (None, 30)] {
            store
                .apply(&AgentEvent::TurnStopped {
                    id: id(),
                    response: response.map(Into::into),
                    recap: None,
                    ai_title: None,
                    last_input: None,
                    background: None,
                    idle_confirmed: false,
                    at: at(seconds),
                })
                .await;
        }
        assert!(ended(&mut transitions).is_none());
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

    async fn own(reviews: &ReviewStore, key: &str) -> ReviewItem {
        reviews
            .create_superseding(
                result_on_work(Some(key.into()), ActorKind::Agent),
                None,
                None,
                KEY_PREFIX,
                OWN_RESULT_NOTE.into(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_agents_own_result_withdraws_only_older_turn_results() {
        let t = OffsetDateTime::now_utc();
        let reviews = ReviewStore::in_memory();
        let earlier = file_turn(
            &reviews,
            t - time::Duration::seconds(30),
            t - time::Duration::seconds(20),
        )
        .await
        .unwrap();
        // A person's own record replaces nothing.
        let person = reviews
            .create_superseding(
                result_on_work(None, ActorKind::User),
                None,
                None,
                KEY_PREFIX,
                OWN_RESULT_NOTE.into(),
            )
            .await
            .unwrap();
        assert!(person.is_open());
        assert!(open(&reviews, &earlier.id).await);
        // Explicit result T1 replaces the earlier turn result.
        let t1 = own(&reviews, "explicit-1").await;
        assert!(!open(&reviews, &earlier.id).await);
        // Auto result T2 (a later turn), then a replay of T1: T2 stays.
        let later = OffsetDateTime::now_utc() + time::Duration::seconds(1);
        let t2 = file_turn(&reviews, later, later).await;
        // T2 began after T1 was filed, so the transaction files it.
        let t2 = t2.expect("a later turn after the explicit result");
        let replay = own(&reviews, "explicit-1").await;
        assert_eq!(replay.id, t1.id);
        assert!(open(&reviews, &t2.id).await);
    }

    #[tokio::test]
    async fn a_new_prompt_withdraws_the_open_turn_result() {
        // What `new_turn` and `file`'s recheck do on the store: a turn
        // result filed for a turn that is no longer current is withdrawn,
        // so it cannot be accepted while the agent works on.
        let t = OffsetDateTime::now_utc();
        let reviews = ReviewStore::in_memory();
        let stale = file_turn(&reviews, t, t).await.unwrap();
        let work = crate::work::WorkIdentity::new("greet", "TASK-1");
        withdraw(&reviews, &work, Some(stale.id.clone()), NEW_TURN_NOTE).await;
        let item = reviews.get(stale.id).await.unwrap();
        assert_eq!(
            item.disposition.map(|d| d.kind),
            Some(DispositionKind::Withdrawn)
        );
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

    #[tokio::test]
    async fn a_result_the_agent_moved_past_is_stale_until_withdrawn_or_not() {
        // The turn ends and its result is filed; the withdrawal of the next
        // prompt is paused (never run here). Accept must still see it stale.
        let store = Store::shared();
        let mut transitions = store.subscribe();
        turn(&store, Some("I created greeting.txt.")).await;
        let agent = ended(&mut transitions).expect("the turn ended");
        let reviews = ReviewStore::in_memory();
        let mut new = result_on_work(
            Some(key(&agent.session_id, agent.state_entered_at)),
            ActorKind::Agent,
        );
        new.target = ReviewTarget::Work {
            workspace: "greet".into(),
            work: "TASK-1".into(),
            alias: None,
            pipeline_generation: None,
        };
        let item = reviews.create(new).await.unwrap();
        assert!(
            !stale(&store, &item).await,
            "the current turn's result is acceptable"
        );
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id(),
                prompt: "now commit it".into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        assert!(stale(&store, &item).await, "a newer prompt makes it stale");
        // An explicit result is never judged by turn.
        let own = reviews
            .create(result_on_work(None, ActorKind::Agent))
            .await
            .unwrap();
        assert!(!stale(&store, &own).await);
    }

    #[tokio::test]
    async fn a_prompt_cannot_land_between_the_check_and_the_recorded_accept() {
        let store = Store::shared();
        let mut transitions = store.subscribe();
        turn(&store, Some("I created greeting.txt.")).await;
        let agent = ended(&mut transitions).expect("the turn ended");
        let reviews = ReviewStore::in_memory();
        let item = reviews
            .create(result_on_work(
                Some(key(&agent.session_id, agent.state_entered_at)),
                ActorKind::Agent,
            ))
            .await
            .unwrap();
        let person = ReviewActor {
            kind: ActorKind::User,
            label: None,
        };
        // Paused after the check: a newer prompt is sent meanwhile. It
        // waits until the acceptance is recorded, so the card accepted is
        // the turn that was current.
        let prompt = {
            let store = store.clone();
            async move {
                store
                    .apply(&AgentEvent::PromptSubmitted {
                        id: id(),
                        prompt: "now commit it".into(),
                        at: OffsetDateTime::now_utc(),
                    })
                    .await;
            }
        };
        let accepted = accept_fenced(&store, &item, async {
            let pending = tokio::spawn(prompt);
            // Handshake, not a sleep: wait until the prompt is queued on
            // the registry lock this Accept holds.
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !store.registry_writer_queued() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the prompt reached the registry lock");
            assert!(!pending.is_finished(), "the prompt waits for the Accept");
            let recorded = reviews
                .dispose_closing(
                    item.id.clone(),
                    DispositionKind::Accepted,
                    person.clone(),
                    None,
                    false,
                    true,
                )
                .await
                .unwrap();
            (recorded, pending)
        })
        .await
        .expect("current when checked");
        let (recorded, pending) = accepted;
        pending.await.unwrap();
        assert_eq!(
            recorded.0.disposition.map(|d| d.kind),
            Some(DispositionKind::Accepted)
        );
        // The other order: the prompt first, and the Accept is refused.
        turn(&store, Some("Committed.")).await;
        let agent = ended(&mut transitions).expect("the next turn ended");
        let next = reviews
            .create(result_on_work(
                Some(key(&agent.session_id, agent.state_entered_at)),
                ActorKind::Agent,
            ))
            .await
            .unwrap();
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id(),
                prompt: "and push it".into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let refused = accept_fenced(&store, &next, async {
            reviews
                .dispose_closing(
                    next.id.clone(),
                    DispositionKind::Accepted,
                    person,
                    None,
                    false,
                    true,
                )
                .await
        })
        .await;
        assert_eq!(refused.err(), Some(STALE));
        assert!(reviews.get(next.id).await.unwrap().is_open());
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
