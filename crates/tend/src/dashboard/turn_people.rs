//! Person routing for Your turn. The originating host identifies its console recipient.
//! Starts and explicit self-assignments use the authenticated account and the exact Work.
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};

use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::{
    devices::{ApprovedBy, DeviceAuth},
    operator,
    server::AppState,
};
use crate::{
    decision_queue::{PendingItem, PendingQueue},
    review::ReviewTarget,
    work::WorkIdentity,
};

fn account(issuer: &str, subject: &str) -> Option<String> {
    if issuer.is_empty() || subject.is_empty() {
        return None;
    }
    let bytes = serde_json::to_vec(&("tend-person-v1", issuer, subject)).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn paired(by: &ApprovedBy) -> Option<String> {
    if by.credential != "session" {
        return None;
    }
    account(by.issuer.as_deref()?, by.subject.as_deref()?)
}

pub(super) fn viewer(
    state: &AppState,
    headers: &HeaderMap,
    device: Option<&DeviceAuth>,
) -> Option<String> {
    if let Some(device) = device {
        return paired(&device.approved_by);
    }
    if !matches!(
        operator::authenticate(state.config.token.as_deref(), &state.operator, headers),
        Some(operator::OperatorAuth::Session)
    ) {
        return None;
    }
    let (issuer, subject, _) = state.operator.account(headers)?;
    account(&issuer, &subject)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct People {
    started_by: Option<String>,
    assigned_to: Option<String>,
}

// A remote start belongs to the node the controller launched it on. The empty
// node is this daemon's own namespace. JSON tuple keys preserve both Work IDs.
type Bindings = BTreeMap<String, BTreeMap<String, People>>;

#[derive(Clone, Default, Debug)]
pub(crate) struct Store {
    path: Option<PathBuf>,
    bindings: Arc<Mutex<Bindings>>,
}

impl Store {
    pub(crate) fn open(path: Option<PathBuf>) -> Result<Self, String> {
        let bindings = match path.as_ref().map(std::fs::read) {
            Some(Ok(bytes)) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => Bindings::new(),
        };
        Ok(Self {
            path,
            bindings: Arc::new(Mutex::new(bindings)),
        })
    }

    pub(super) async fn record(
        &self,
        node: &str,
        work: &WorkIdentity,
        person: &str,
        start: bool,
    ) -> Result<(), String> {
        let mut bindings = self.bindings.lock().await;
        let mut updated = bindings.clone();
        let people = updated
            .entry(node.to_owned())
            .or_default()
            .entry(serde_json::to_string(work).expect("Work identity serializes"))
            .or_default();
        if start {
            people.started_by.get_or_insert_with(|| person.to_owned());
        } else {
            people.assigned_to = Some(person.to_owned());
        }
        if let Some(path) = &self.path {
            crate::automation::atomic_write(
                path,
                &serde_json::to_string(&updated).map_err(|e| e.to_string())?,
            )?;
        }
        *bindings = updated;
        Ok(())
    }
}

/// Who a host's decisions are for: its console owner (every question's
/// recipient, this host only) and the people bound to each Work.
pub(crate) struct Audience {
    console: Option<String>,
    works: Option<BTreeMap<String, People>>,
    sessions: HashMap<String, WorkIdentity>,
}

impl Audience {
    /// The people one queued decision is for (`kind` is `human_request`,
    /// `review` or `agent_waiting`), from its declared Work or its session's.
    pub(crate) fn people(
        &self,
        kind: &str,
        explicit: Option<WorkIdentity>,
        session: Option<&String>,
    ) -> Vec<String> {
        let work = explicit.as_ref().or_else(|| self.sessions.get(session?));
        let people = work.and_then(|w| self.works.as_ref()?.get(&serde_json::to_string(w).ok()?));
        let recipient = self.console.as_ref().filter(|_| kind == "human_request");
        let mut list: Vec<String> = Vec::new();
        for person in recipient
            .into_iter()
            .chain(people.and_then(|p| p.started_by.as_ref()))
            .chain(people.and_then(|p| p.assigned_to.as_ref()))
        {
            if !list.contains(person) {
                list.push(person.clone());
            }
        }
        list
    }
}

/// The [`Audience`] of this host (`remote: None`) or a Fleet host; `None`
/// when it names nobody (an older host, or no bindings and no console owner).
pub(crate) async fn audience(
    state: &AppState,
    remote: Option<&crate::fleet::FleetHostSnapshot>,
) -> Option<Audience> {
    let node = match remote {
        Some(host) => host.node_id.as_ref()?.as_str(),
        None => "",
    };
    let console = remote
        .is_none()
        .then(|| {
            state
                .config
                .login
                .as_ref()
                .and_then(|login| account(&login.issuer_url, login.owner_subject.as_deref()?))
        })
        .flatten();
    let works = state
        .home_sources
        .people
        .bindings
        .lock()
        .await
        .get(node)
        .cloned();
    if works.is_none() && console.is_none() {
        return None;
    }
    let sessions = if works.is_none() {
        HashMap::new()
    } else {
        work_sessions(state, remote).await
    };
    Some(Audience {
        console,
        works,
        sessions,
    })
}

/// Carry audiences for queued decisions and live Work sessions. A queue from
/// an older host has none. Session targets need a verified socket and pane.
pub(crate) async fn enrich(
    state: &AppState,
    queue: &mut PendingQueue,
    remote: Option<&crate::fleet::FleetHostSnapshot>,
) {
    let Some(audience) = audience(state, remote).await else {
        return;
    };
    // Work cards can need attention before their agent has a queue entry.
    for (session, work) in &audience.sessions {
        let Some(people) = audience
            .works
            .as_ref()
            .and_then(|w| w.get(&serde_json::to_string(work).expect("Work identity serializes")))
        else {
            continue;
        };
        let list = queue
            .turn_people
            .entry(format!("unit:{session}"))
            .or_default();
        for who in people.started_by.iter().chain(&people.assigned_to) {
            if !list.contains(who) {
                list.push(who.clone());
            }
        }
    }
    for item in &queue.items {
        let (kind, id, explicit, session) = match item {
            PendingItem::HumanRequest(ask) => (
                "human_request",
                &ask.request_id,
                ask.workspace_id
                    .as_ref()
                    .zip(ask.work_id.as_ref())
                    .map(|(ws, w)| WorkIdentity::new(ws, w)),
                (ask.workspace_id.is_none() && ask.work_id.is_none())
                    .then_some(&ask.from_session_id),
            ),
            PendingItem::Review(review) => {
                let (work, session) = match &review.target {
                    ReviewTarget::Work {
                        workspace, work, ..
                    } => (Some(WorkIdentity::new(workspace, work)), None),
                    ReviewTarget::Session { session_id, .. } => (None, Some(session_id)),
                    ReviewTarget::Request { .. } => (None, None),
                };
                ("review", &review.id, work, session)
            }
            PendingItem::AgentWaiting(wait) => (
                "agent_waiting",
                &wait.session_id,
                None,
                Some(&wait.session_id),
            ),
        };
        let people = audience.people(kind, explicit, session);
        if people.is_empty() {
            continue;
        }
        let list = queue.turn_people.entry(format!("{kind}:{id}")).or_default();
        for person in people {
            if !list.contains(&person) {
                list.push(person);
            }
        }
    }
}

async fn work_sessions(
    state: &AppState,
    remote: Option<&crate::fleet::FleetHostSnapshot>,
) -> HashMap<String, WorkIdentity> {
    if let Some(host) = remote {
        host.remote
            .as_ref()
            .map(|snapshot| {
                let panes = snapshot
                    .panes
                    .iter()
                    .filter_map(|p| {
                        Some((
                            (
                                crate::backend::pane_endpoint_identity(
                                    Some(&p.pane_id),
                                    p.socket.as_deref()?,
                                ),
                                p.pane_id.clone(),
                            ),
                            WorkIdentity::new(p.workspace_id.as_ref()?, p.work_id.as_ref()?),
                        ))
                    })
                    .collect();
                session_works(
                    snapshot
                        .agents
                        .iter()
                        .filter_map(crate::state::Agent::live_pane_binding),
                    &panes,
                )
            })
            .unwrap_or_default()
    } else {
        let scan = state.refresh_pane_scan().await;
        let panes = scan
            .panes
            .iter()
            .filter_map(|p| {
                Some((
                    (crate::work::pane_socket_identity(p), p.pane_id.clone()),
                    crate::work::work_identity_for_pane(p)?,
                ))
            })
            .collect();
        // Read the registry after the scan, so its rows are never the older side.
        let bindings = state.store.live_pane_bindings().await;
        session_works(
            bindings
                .iter()
                .map(|(session, pane, socket)| (session.as_str(), pane.as_str(), socket.as_str())),
            &panes,
        )
    }
}

/// The Work of each live `(session, pane, tmux socket)` binding. A session
/// bound to panes of different Works names none.
fn session_works<'a>(
    bindings: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    panes: &HashMap<(String, String), WorkIdentity>,
) -> HashMap<String, WorkIdentity> {
    let mut sessions = HashMap::new();
    for (session, pane, socket) in bindings {
        let endpoint = crate::backend::pane_endpoint_identity(Some(pane), socket);
        let Some(work) = panes.get(&(endpoint, pane.to_owned())) else {
            continue;
        };
        sessions
            .entry(session.to_owned())
            .and_modify(|known| {
                if *known != Some(work) {
                    *known = None;
                }
            })
            .or_insert(Some(work));
    }
    sessions
        .into_iter()
        .filter_map(|(session, work)| Some((session, work?.clone())))
        .collect()
}

pub(super) async fn record_start(
    state: &AppState,
    remote: bool,
    node: Option<&crate::fleet::NodeId>,
    report: &serde_json::Value,
    person: Option<&str>,
) {
    let node = if remote {
        node.map(crate::fleet::NodeId::as_str)
    } else {
        Some("")
    };
    if let (Some(node), Some(person), Some(ws), Some(id)) = (
        node,
        person,
        report["workspace"].as_str(),
        report["work"].as_str(),
    ) {
        if let Err(error) = state
            .home_sources
            .people
            .record(node, &WorkIdentity::new(ws, id), person, true)
            .await
        {
            tracing::warn!(%error, "could not save Work starter");
        }
    }
}

pub(super) async fn assign_self(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(work): Json<WorkIdentity>,
) -> Result<StatusCode, StatusCode> {
    let person = viewer(&state, &headers, None).ok_or(StatusCode::FORBIDDEN)?;
    let saved = state.work_store.lock().await.get(&work).is_some();
    if !saved
        && !state
            .refresh_pane_scan()
            .await
            .panes
            .iter()
            .any(|pane| crate::work::work_identity_for_pane(pane).as_ref() == Some(&work))
    {
        return Err(StatusCode::NOT_FOUND);
    }
    state
        .home_sources
        .people
        .record("", &work, &person, false)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    state.home_sources.forget_boards().await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{event::AgentState, state::Agent};
    use serde_json::json;

    type Panes = HashMap<(String, String), WorkIdentity>;

    fn row(session: &str, pane: &str, socket: &str, state: AgentState) -> Agent {
        let mut agent = crate::work::tests::agent(pane, state);
        agent.session_id = session.into();
        agent.tmux_socket = Some(socket.into());
        agent
    }

    fn panes(entries: &[(&str, &str, &str)]) -> Panes {
        entries
            .iter()
            .map(|(socket, pane, work)| {
                (
                    ((*socket).to_owned(), (*pane).to_owned()),
                    WorkIdentity::new("ws", *work),
                )
            })
            .collect()
    }

    fn works(entries: &[(&str, &str)]) -> HashMap<String, WorkIdentity> {
        entries
            .iter()
            .map(|(session, work)| ((*session).to_owned(), WorkIdentity::new("ws", *work)))
            .collect()
    }

    /// The matching over full rows that the slim bindings replaced.
    fn full_row_works(agents: &[Agent], panes: &Panes) -> HashMap<String, WorkIdentity> {
        let mut sessions: HashMap<String, Option<WorkIdentity>> = HashMap::new();
        for agent in agents {
            if agent.state == AgentState::Stopped {
                continue;
            }
            let (Some(pane), Some(socket)) = (&agent.pane, &agent.tmux_socket) else {
                continue;
            };
            let endpoint = crate::backend::pane_endpoint_identity(Some(pane), socket);
            let Some(work) = panes.get(&(endpoint, pane.clone())) else {
                continue;
            };
            sessions
                .entry(agent.session_id.clone())
                .and_modify(|known| {
                    if known.as_ref() != Some(work) {
                        *known = None;
                    }
                })
                .or_insert_with(|| Some(work.clone()));
        }
        sessions
            .into_iter()
            .filter_map(|(session, work)| Some((session, work?)))
            .collect()
    }

    #[tokio::test]
    async fn slim_local_bindings_match_the_full_snapshot() {
        let panes = panes(&[
            ("default", "%1", "one"),
            ("other", "%1", "two"),
            ("/run/a/rmux", "rmux:%1", "three"),
        ]);
        let mut rows = vec![
            row("starting", "%1", "default", AgentState::Starting),
            row("working", "%1", "default", AgentState::Working),
            row("idle", "%1", "default", AgentState::Idle),
            row("input", "%1", "default", AgentState::WaitingInput),
            row("choice", "%1", "default", AgentState::WaitingChoice),
            row("error", "%1", "default", AgentState::Error),
            row("stopped", "%1", "default", AgentState::Stopped),
            // tmux matches by socket name, rmux only by its exact path.
            row("full-path", "%1", "/tmp/tmux-1/other", AgentState::Working),
            row("rmux", "rmux:%1", "/run/a/rmux", AgentState::Idle),
            row("rmux-elsewhere", "rmux:%1", "/run/b/rmux", AgentState::Idle),
            row("wrong-socket", "%1", "third", AgentState::Working),
            row("wrong-pane", "%9", "default", AgentState::Working),
            row("no-pane", "%1", "default", AgentState::Working),
            row("no-socket", "%1", "default", AgentState::Working),
        ];
        for agent in &mut rows {
            match agent.session_id.as_str() {
                "no-pane" => agent.pane = None,
                "no-socket" => agent.tmux_socket = None,
                _ => {}
            }
        }
        let store = crate::state::Store::default();
        store.hydrate(rows).await;

        let bindings = store.live_pane_bindings().await;
        for left_out in ["stopped", "no-pane", "no-socket"] {
            assert!(bindings.iter().all(|(session, ..)| session != left_out));
        }
        let slim = session_works(
            bindings
                .iter()
                .map(|(session, pane, socket)| (session.as_str(), pane.as_str(), socket.as_str())),
            &panes,
        );
        assert_eq!(
            slim,
            works(&[
                ("starting", "one"),
                ("working", "one"),
                ("idle", "one"),
                ("input", "one"),
                ("choice", "one"),
                ("error", "one"),
                ("full-path", "two"),
                ("rmux", "three"),
            ])
        );
        assert_eq!(slim, full_row_works(&store.snapshot().await, &panes));
    }

    #[test]
    fn conflicting_bindings_name_no_work_in_any_order() {
        let panes = panes(&[
            ("default", "%1", "one"),
            ("default", "%2", "one"),
            ("default", "%3", "two"),
        ]);
        let mut rows = vec![
            row("agreeing", "%1", "default", AgentState::Working),
            row("agreeing", "%2", "default", AgentState::Idle),
            row("conflict", "%1", "default", AgentState::Working),
            row("conflict", "%3", "default", AgentState::Working),
            row("conflict", "%1", "default", AgentState::Idle),
            // Neither a stopped row nor an unmanaged pane is a conflict.
            row("moved", "%1", "default", AgentState::Stopped),
            row("moved", "%3", "default", AgentState::Working),
            row("moved", "%9", "default", AgentState::Working),
        ];
        for _ in 0..2 {
            let slim = session_works(rows.iter().filter_map(Agent::live_pane_binding), &panes);
            assert_eq!(slim, works(&[("agreeing", "one"), ("moved", "two")]));
            assert_eq!(slim, full_row_works(&rows, &panes));
            rows.reverse();
        }
    }

    #[test]
    fn pairing_uses_exact_issuer_and_subject_even_when_display_names_overlap() {
        let device = |credential, issuer, subject| {
            serde_json::from_value::<ApprovedBy>(json!({
            "credential": credential, "issuer": issuer, "subject": subject, "email": "team@example.org"
        })).unwrap()
        };
        let alice = paired(&device("session", "https://idp", "abc")).unwrap();
        assert_eq!(Some(alice.clone()), account("https://idp", "abc"));
        for by in [
            device("session", "https://idp", "ABC"),
            device("session", "https://other", "abc"),
        ] {
            assert_ne!(paired(&by), Some(alice.clone()));
        }
        assert!(paired(&device("token", "https://idp", "abc")).is_none());
        assert!(account("https://idp", "").is_none());
    }

    #[tokio::test]
    async fn retry_and_assignment_preserve_the_first_starter_and_exact_remote_work() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("people.json");
        let store = Store::open(Some(path.clone())).unwrap();
        let work = WorkIdentity::new("ws", "same");
        let key = serde_json::to_string(&work).unwrap();
        store
            .record("node-A", &work, "starter", true)
            .await
            .unwrap();
        store.record("node-A", &work, "retry", true).await.unwrap();
        store
            .record("node-A", &work, "assignee", false)
            .await
            .unwrap();
        store.record("node-B", &work, "other", true).await.unwrap();
        let reopened = Store::open(Some(path)).unwrap();
        let saved = reopened.bindings.lock().await;
        assert_eq!(saved["node-A"][&key].started_by.as_deref(), Some("starter"));
        assert_eq!(
            saved["node-A"][&key].assigned_to.as_deref(),
            Some("assignee")
        );
        assert_eq!(saved["node-B"][&key].started_by.as_deref(), Some("other"));
        assert!(saved["node-B"][&key].assigned_to.is_none());
    }
}
