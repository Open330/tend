//! Single-use decisions held by a live provider request. The provider's transport
//! owns the lease, so a stored card can never authorize a later request.

use crate::{event::AgentId, state::Agent};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

pub const OPEN_AGENT: &str = "Open the agent to answer";
pub const WAIT: Duration = Duration::from_secs(75);
const MAX_PENDING: usize = 128;
const MAX_PER_SURFACE: usize = 4;
const MAX_DETAIL: usize = 12 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    AllowOnce,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: uuid::Uuid,
    pub session_id: String,
    pub tool: String,
    pub detail: String,
}

struct Pending {
    card: Card,
    agent: AgentId,
    deadline: Instant,
    send: oneshot::Sender<Choice>,
}

static PENDING: LazyLock<Mutex<HashMap<uuid::Uuid, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) struct Lease(uuid::Uuid);
#[cfg(test)]
impl Lease {
    pub(crate) fn id(&self) -> uuid::Uuid {
        self.0
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        PENDING.lock().unwrap().remove(&self.0);
    }
}

/// Claude exposes an individual hook invocation, without a request id. The
/// nonce addresses that invocation's live socket, never a tool or pane lookup.
pub(crate) fn register(
    agent: AgentId,
    tool: String,
    detail: String,
) -> Option<(Lease, oneshot::Receiver<Choice>)> {
    if tool.is_empty()
        || tool.len() > 128
        || tool.chars().any(char::is_control)
        || detail.len() > MAX_DETAIL
        || agent.session_id.is_empty()
        || agent.session_id.len() > 256
        || (agent.pane.is_none() && agent.surface.is_none())
    {
        return None;
    }
    let mut pending = PENDING.lock().unwrap();
    if pending.len() >= MAX_PENDING
        || pending
            .values()
            .filter(|request| same_surface(&request.agent, &agent))
            .count()
            >= MAX_PER_SURFACE
    {
        return None;
    }
    let id = uuid::Uuid::new_v4();
    let (send, receive) = oneshot::channel();
    pending.insert(
        id,
        Pending {
            card: Card {
                id,
                session_id: agent.session_id.clone(),
                tool,
                detail,
            },
            agent,
            deadline: Instant::now() + WAIT,
            send,
        },
    );
    Some((Lease(id), receive))
}

fn same_surface(a: &AgentId, b: &AgentId) -> bool {
    a.pane == b.pane && a.tmux_socket == b.tmux_socket && a.surface == b.surface
}

pub(crate) fn matches_agent(id: &AgentId, agent: &Agent) -> bool {
    id.session_id == agent.session_id
        && id.kind == agent.kind
        && id.pane == agent.pane
        && id.tmux_socket == agent.tmux_socket
        && id.surface == agent.surface
}

pub(crate) fn for_agent(agent: &Agent) -> Vec<Card> {
    let mut cards: Vec<_> = PENDING
        .lock()
        .unwrap()
        .values()
        .filter(|request| Instant::now() < request.deadline && matches_agent(&request.agent, agent))
        .map(|request| request.card.clone())
        .collect();
    cards.sort_unstable_by_key(|card| card.id);
    cards
}

/// Whether `card`'s tool or input is one of tend's external wake prompts or
/// names one of this host's external rows (`ids`,
/// [`crate::collaboration::stale_external_text`]): a card a paired device
/// never gets or decides.
pub fn names_external<S: std::hash::BuildHasher>(
    card: &Card,
    ids: &std::collections::HashSet<String, S>,
) -> bool {
    crate::collaboration::stale_external_text(&card.tool, ids)
        || crate::collaboration::stale_external_text(&card.detail, ids)
}

/// The pending card `id`, while it can still be answered.
#[cfg(feature = "dashboard")]
pub(crate) fn card(id: uuid::Uuid) -> Option<Card> {
    PENDING
        .lock()
        .unwrap()
        .get(&id)
        .filter(|request| Instant::now() < request.deadline)
        .map(|request| request.card.clone())
}

pub(crate) fn decide(id: uuid::Uuid, session: &str, choice: Choice) -> bool {
    let mut pending = PENDING.lock().unwrap();
    if !pending.get(&id).is_some_and(|request| {
        request.agent.session_id == session && Instant::now() < request.deadline
    }) {
        return false;
    }
    pending
        .remove(&id)
        .is_some_and(|request| request.send.send(choice).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_decision_only_reaches_the_live_invocation_for_its_session() {
        let agent = AgentId {
            kind: crate::AgentKind::ClaudeCode,
            session_id: "provider-approval-test".into(),
            surface: None,
            pane: Some("%4".into()),
            tmux_socket: None,
            cwd: None,
        };
        let (old, answer) = register(agent.clone(), "Bash".into(), "{}".into()).unwrap();
        assert!(!decide(old.id(), "another session", Choice::AllowOnce));
        assert!(decide(old.id(), &agent.session_id, Choice::Deny));
        assert_eq!(answer.await.unwrap(), Choice::Deny);
        let (next, unanswerable) = register(agent.clone(), "Bash".into(), "{}".into()).unwrap();
        assert!(!decide(old.id(), &agent.session_id, Choice::AllowOnce));
        let next_id = next.id();
        drop(next);
        assert!(!decide(next_id, &agent.session_id, Choice::AllowOnce));
        assert!(unanswerable.await.is_err());
    }
}
