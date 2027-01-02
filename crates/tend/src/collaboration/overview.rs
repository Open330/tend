//! Bounded, body-free relationship data for operator overlays.
use super::{
    addresses, request_visible, CollaborationError, CollaborationStore, MailboxScope, Participant,
    RequestKind, RequestMailbox, RequestStatus,
};
use serde::{Deserialize, Serialize};

/// Multiplexer location, kept with endpoints even when the peer is outside
/// the visible window or no longer running. Older snapshots omit it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationLocation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    pub window_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationEndpoint {
    pub agent_session_id: String,
    pub pane: String,
    pub socket: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<CollaborationLocation>,
}
impl From<&Participant> for CollaborationEndpoint {
    fn from(value: &Participant) -> Self {
        Self {
            agent_session_id: value.agent_session_id.clone(),
            pane: value.pane.clone(),
            socket: value.socket.clone(),
            label: value.label(),
            location: Some(CollaborationLocation {
                session_id: value.tmux_session_id.clone(),
                session_name: value.tmux_session_name.clone(),
                window_id: value.room.window_id.clone(),
                window_name: value.window_name.clone(),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollaborationLink {
    pub request_id: String,
    pub from: CollaborationEndpoint,
    pub to: CollaborationEndpoint,
    pub kind: RequestKind,
    pub status: RequestStatus,
    pub reply_received: bool,
}

/// How many links one overview carries at most.
pub const OVERVIEW_LINK_LIMIT: usize = 64;

/// How many of each agent's waiting requests go before all other links, so
/// that a busy room cannot push them past the limit.
const WAITING_LINKS_FIRST: usize = 8;

/// How many requests an agent of this room has not picked up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationWaiting {
    pub agent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<String>,
    pub count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CollaborationOverview {
    pub participants: Vec<Participant>,
    pub links: Vec<CollaborationLink>,
    /// Agents with none are left out. Older daemons do not send it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<CollaborationWaiting>,
}

impl CollaborationStore {
    pub async fn overview_for(
        &self,
        caller: &Participant,
        participants: &[Participant],
    ) -> Result<CollaborationOverview, CollaborationError> {
        if !caller.console {
            return Err(CollaborationError::ScopeDenied);
        }
        let requests = self.requests.read().await;
        let mut visible: Vec<_> = requests
            .values()
            .filter(|request| {
                request_visible(request, caller, RequestMailbox::All, MailboxScope::Room)
            })
            .collect();
        // Active work first; terminal replies are observations, never success judgments.
        visible.sort_by_key(|request| {
            (
                request.status.is_terminal(),
                std::cmp::Reverse(
                    request
                        .reply
                        .as_ref()
                        .map_or(request.created_at, |reply| reply.at),
                ),
                std::cmp::Reverse(&request.id),
            )
        });
        let room: Vec<_> = participants
            .iter()
            .filter(|p| p.room == caller.room)
            .collect();
        // Counted here, over every request: the links are only some of them,
        // and only the store knows who a request to a launching agent is for.
        let mut waiting: Vec<CollaborationWaiting> = Vec::new();
        let (mut first, mut rest) = (Vec::new(), Vec::new());
        for request in visible {
            let recipient = (request.status == RequestStatus::Queued)
                .then(|| room.iter().find(|p| addresses(&request.to, p)))
                .flatten();
            let Some(recipient) = recipient else {
                rest.push((request, &request.to));
                continue;
            };
            let known = waiting.iter().position(|w| {
                w.agent_session_id == recipient.agent_session_id && w.socket == recipient.socket
            });
            let entry = known.unwrap_or_else(|| {
                waiting.push(CollaborationWaiting {
                    agent_session_id: recipient.agent_session_id.clone(),
                    socket: recipient.socket.clone(),
                    count: 0,
                });
                waiting.len() - 1
            });
            waiting[entry].count += 1;
            if waiting[entry].count <= WAITING_LINKS_FIRST {
                first.push((waiting[entry].count, request, *recipient));
            } else {
                rest.push((request, *recipient));
            }
        }
        // One of each agent's, then a second of each: many agents with long
        // queues must not use up the links before the last one's turn.
        first.sort_by_key(|(nth, ..)| *nth);
        let links = first
            .into_iter()
            .map(|(_, request, to)| (request, to))
            .chain(rest)
            .take(OVERVIEW_LINK_LIMIT)
            .map(|(request, to)| CollaborationLink {
                request_id: request.id.clone(),
                from: (&request.from).into(),
                to: to.into(),
                kind: request.kind,
                status: request.status,
                reply_received: request.reply.is_some(),
            })
            .collect();
        Ok(CollaborationOverview {
            participants: room.into_iter().cloned().collect(),
            links,
            waiting,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::{pending_session_id, CollaborationOptions, NewRequest};

    fn participant(session: &str, pane: &str) -> Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind": "codex", "agent_session_id": session, "pane": pane,
            "socket": "default", "state": "idle", "launch_purpose": "worker",
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"}
        }))
        .unwrap()
    }

    async fn send(store: &CollaborationStore, from: &Participant, to: &Participant) -> String {
        let request = NewRequest {
            body: "x".into(),
            ..NewRequest::default()
        };
        let sent = store.create(from.clone(), to.clone(), request).await;
        sent.unwrap().id
    }

    #[tokio::test]
    async fn an_old_waiting_request_survives_a_busy_room() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let me = participant("me", "%1");
        let mut room = vec![me.clone()];
        let received = send(&store, &participant("peer", "%2"), &me).await;
        for n in 0..8 {
            let worker = participant(&format!("worker-{n}"), &format!("%{}", 10 + n));
            for _ in 0..9 {
                send(&store, &me, &worker).await;
            }
            room.push(worker);
        }
        let mut console = me.clone();
        console.console = true;
        let overview = store.overview_for(&console, &room).await.unwrap();
        assert_eq!(overview.links.len(), OVERVIEW_LINK_LIMIT);
        assert!(overview.links.iter().any(|l| l.request_id == received));
        let count = |session: &str| {
            let mut all = overview.waiting.iter();
            all.find(|w| w.agent_session_id == session).map(|w| w.count)
        };
        assert_eq!(count("me"), Some(1));
        assert_eq!(count("worker-0"), Some(9), "links past the limit count");
    }

    #[tokio::test]
    async fn a_request_sent_before_the_agent_registered_is_its_own() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let peer = participant("peer", "%2");
        let launching = participant(&pending_session_id("%1", Some("default")), "%1");
        send(&store, &peer, &launching).await;
        let me = participant("me", "%1");
        let mut console = peer.clone();
        console.console = true;
        let overview = store
            .overview_for(&console, &[peer.clone(), me.clone()])
            .await
            .unwrap();
        assert_eq!(overview.links[0].to, CollaborationEndpoint::from(&me));
        assert_eq!(overview.waiting[0].agent_session_id, "me");
        // Another window's agent in a pane of the same id is someone else.
        let mut stranger = me;
        stranger.room.window_id = "@9".into();
        let overview = store.overview_for(&console, &[stranger]).await.unwrap();
        assert!(overview.waiting.is_empty());
    }
}
