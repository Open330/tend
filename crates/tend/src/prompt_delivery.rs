//! Prompt delivery into agent panes, and evidence of submission, which is
//! distinct from successful keystroke injection.
use crate::collaboration::CollaborationStore;
use crate::{Agent, AgentKind, PromptOrigin, PromptRecord, SharedBackend, Store};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, OwnedMutexGuard};

pub struct SubmissionObserver {
    receiver: broadcast::Receiver<PromptRecord>,
    session: Option<String>,
    pane: Option<String>,
    /// The endpoint the target's row records, already matched to the server
    /// typed into.
    endpoint: Option<String>,
    text: String,
    since: time::OffsetDateTime,
}

impl SubmissionObserver {
    /// Subscribe before injecting, so fast application hooks cannot be lost.
    /// Ambiguous sessions and empty Enter-only operations have no proof target.
    pub fn new(store: &Store, agents: &[Agent], socket: Option<&str>, text: &str) -> Self {
        let candidates: Vec<_> = agents
            .iter()
            .filter(|a| same_endpoint(a.pane.as_deref(), a.tmux_socket.as_deref(), socket))
            .collect();
        Self {
            receiver: store.subscribe_prompts(),
            session: (candidates.len() == 1 && !text.is_empty())
                .then(|| candidates[0].session_id.clone()),
            pane: candidates.first().and_then(|a| a.pane.clone()),
            endpoint: candidates.first().and_then(|a| a.tmux_socket.clone()),
            text: text.to_owned(),
            since: time::OffsetDateTime::now_utc(),
        }
    }

    fn matches(&self, record: &PromptRecord) -> bool {
        self.session.as_deref() == Some(record.id.session_id.as_str())
            && (record.id.tmux_socket == self.endpoint
                || same_endpoint(
                    self.pane.as_deref(),
                    record.id.tmux_socket.as_deref(),
                    self.endpoint.as_deref(),
                ))
            && reports_prompt(record.id.kind, &record.prompt, &self.text)
            && record.at >= self.since
    }

    /// Missing evidence is unknown, not failed submission. Never inject more
    /// keys based on a timeout: hook delivery can be slow or unavailable.
    pub async fn confirm(self) -> Option<bool> {
        self.observe(None).await.map(|_| true)
    }

    async fn observe(mut self, peer_session: Option<&str>) -> Option<time::OffsetDateTime> {
        let session = self.session.as_deref()?;
        if peer_session.is_some_and(|expected| expected != session) {
            return None;
        }
        tokio::time::timeout(Duration::from_millis(750), async {
            loop {
                match self.receiver.recv().await {
                    Ok(record)
                        if self.matches(&record)
                            && (peer_session.is_none() || record.origin == PromptOrigin::Peer) =>
                    {
                        return Some(record.at);
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }
}

/// Whether a recorded endpoint and the one typed into name the same server.
/// tmux rows hold a short name (`default`) while a caller may pass the full
/// `-S` path: those match only when that name is this very path here, since
/// another directory can hold a socket of the same name.
pub(crate) fn same_endpoint(
    pane: Option<&str>,
    recorded: Option<&str>,
    socket: Option<&str>,
) -> bool {
    match (recorded, socket) {
        (Some(recorded), Some(socket)) => {
            crate::backend::pane_endpoints_match(pane, recorded, socket)
                && crate::tmux::same_socket(recorded, socket)
        }
        (None, None) => true,
        _ => false,
    }
}

/// Whether the prompt a provider's hook reported is exactly the text Tend
/// typed. Claude Code reports some multi-line pastes inside its own markers;
/// anything else around the text (a person's draft) is a different prompt.
pub(crate) fn reports_prompt(kind: AgentKind, reported: &str, sent: &str) -> bool {
    reported == sent || (kind == AgentKind::ClaudeCode && sole_claude_paste(reported) == Some(sent))
}

/// The body of `<pasted_content id="3f9a">\nBODY\n</pasted_content id="3f9a">`
/// when that one block is the whole prompt.
fn sole_claude_paste(reported: &str) -> Option<&str> {
    let block = reported.trim().strip_prefix("<pasted_content id=\"")?;
    let (id, body) = block.split_once("\">\n")?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    body.strip_suffix(format!("\n</pasted_content id=\"{id}\">").as_str())
}

/// The exclusive right to type into one pane: the collaboration store's
/// per-pane worker action gate. Shared so a caller can hold it across several
/// injections (a wake body, then its Enter) and across endpoint checks.
pub type PaneInputGuard = Arc<OwnedMutexGuard<()>>;

/// Refusal text when a worker drain has paused the pane's input. Every
/// prompt path reports it the same way.
/// Advertised by a daemon whose `send_prompt` honours `force`
/// ([`idle_gate`]).
pub const SEND_PROMPT_STATE_GATE_CAPABILITY: &str = "send_prompt_state_gate_v1";
/// Refusal prefix of [`idle_gate`]. Nothing was typed.
pub const TARGET_NOT_IDLE: &str = "target_not_idle";

/// Refuse a gated `send_prompt` unless every live agent row on the target
/// pane (narrowed to `socket` and `session_id` when given) is Idle.
///
/// A working agent would get the text queued into, or merged with, its
/// current turn; a permission prompt or choice menu would take it as an
/// answer. Typing is only safe into an Idle composer, so anything else, an
/// untracked pane included, is refused unless the caller forces it. The
/// state is the hook-driven registry state, not the screen.
pub fn idle_gate(
    pane: &str,
    agents: &[Agent],
    socket: Option<&str>,
    session_id: Option<&str>,
) -> Result<(), String> {
    let live = live_rows(pane, agents, socket, session_id);
    if live.is_empty() {
        return Err(format!(
            "{TARGET_NOT_IDLE}: no tracked agent on pane {pane}, so its state is unknown; \
             nothing was sent. Pass force=true to type into it anyway."
        ));
    }
    if let Some(busy) = live
        .iter()
        .find(|agent| agent.state != crate::AgentState::Idle)
    {
        return Err(format!(
            "{TARGET_NOT_IDLE}: the agent on pane {pane} is {}; nothing was sent. Wait for it to \
             be idle (tend_wait with pane), use the mailbox (tend_call_peer) for work it \
             should pick up, or pass force=true to type into it anyway.",
            busy.state
        ));
    }
    Ok(())
}

/// The live rows a gate judges: those on `pane`, narrowed to `socket` and
/// `session_id` when given.
fn live_rows<'a>(
    pane: &str,
    agents: &'a [Agent],
    socket: Option<&str>,
    session_id: Option<&str>,
) -> Vec<&'a Agent> {
    agents
        .iter()
        .filter(|agent| agent.state != crate::AgentState::Stopped)
        // The same endpoint matching as the send's authority resolver, so
        // `default` and its full `-S` path name one server.
        .filter(|agent| {
            socket.is_none_or(|socket| {
                agent.tmux_socket.as_deref().is_some_and(|recorded| {
                    crate::backend::pane_endpoints_match(Some(pane), recorded, socket)
                })
            })
        })
        .filter(|agent| session_id.is_none_or(|session| agent.session_id == session))
        .collect()
}

/// How far apart the two screen reads of [`prompt_gate`] are: a prompt queued
/// during the failed turn starts the next one by itself right after it.
const ERROR_SETTLE: Duration = Duration::from_millis(400);

/// [`idle_gate`], which also refuses an idle agent whose screen shows a
/// dialog, and lets a prompt through to a Claude whose turn
/// ended on an API error (a dropped network) and that waits for a message.
///
/// Its row is `Error`, not Idle, and stays so until someone types. Two facts
/// have to agree: Claude's own hook reported the failed turn, which it does
/// only after its last retry, and the screen, read twice, shows that error
/// last in the transcript above an empty composer. A usage limit is not such
/// an error: a prompt would only fail again.
///
/// Call it under the pane's input guard, right before typing, and type on the
/// socket it returns: for a failed turn that is the path of the server whose
/// screen was read, as a short name may come to mean another one meanwhile.
pub async fn prompt_gate(
    store: &Store,
    backend: &SharedBackend,
    pane: &str,
    agents: &[Agent],
    socket: Option<&str>,
    session_id: Option<&str>,
) -> Result<Option<String>, String> {
    let resolve = &crate::tmux::one_socket;
    prompt_gate_resolving(store, backend, pane, agents, socket, session_id, resolve).await
}

/// The one server two spellings of a socket name now, if they do.
type ResolveSocket = dyn Fn(&str, &str) -> Option<PathBuf> + Sync;

async fn prompt_gate_resolving(
    store: &Store,
    backend: &SharedBackend,
    pane: &str,
    agents: &[Agent],
    socket: Option<&str>,
    session_id: Option<&str>,
    resolve: &ResolveSocket,
) -> Result<Option<String>, String> {
    use crate::agent_tui::stopped_on_error::{stopped_on_error, StoppedOnError};
    let Err(refused) = idle_gate(pane, agents, socket, session_id) else {
        return no_dialog(store, backend, pane, agents, socket, session_id)
            .await
            .map(|()| socket.map(str::to_owned));
    };
    let live = live_rows(pane, agents, socket, session_id);
    let Some(failed) = failed_turn(&live, socket, resolve) else {
        return Err(refused);
    };
    // A path given names one server already, in the spelling its host uses.
    let pinned = match socket {
        Some(path) if path.contains('/') => Some(path.to_owned()),
        _ => failed.server.to_str().map(str::to_owned),
    };
    if pinned.is_none() {
        return Err(refused);
    }
    for read in 0..2 {
        if read > 0 {
            tokio::time::sleep(ERROR_SETTLE).await;
        }
        let (backend, on, at) = (Arc::clone(backend), pinned.clone(), pane.to_owned());
        let screen =
            tokio::task::spawn_blocking(move || backend.capture_pane_on(on.as_deref(), &at))
                .await
                .ok()
                .flatten();
        let why = match screen.as_deref().map(stopped_on_error) {
            Some(StoppedOnError::Empty) => continue,
            Some(StoppedOnError::Draft) => "there is unsent text in its prompt",
            Some(StoppedOnError::No) => {
                "its screen does not show it waiting at an empty prompt below that error"
            }
            None => "its screen could not be read",
        };
        return Err(format!(
            "{TARGET_NOT_IDLE}: the agent on pane {pane} stopped on an error, but {why}; nothing \
             was sent. Look at the pane, or pass force=true to type into it anyway."
        ));
    }
    // A turn may have started while the screen was read.
    let agents = store.by_pane(pane).await;
    let live = live_rows(pane, &agents, socket, session_id);
    if failed_turn(&live, socket, resolve) == Some(failed) {
        return Ok(pinned);
    }
    // Another session may sit there by now, even an idle one: the screens read
    // above say nothing of it.
    idle_gate(pane, &agents, socket, session_id).and(Err(format!(
        "{TARGET_NOT_IDLE}: the agent on pane {pane} changed while its screen was read; nothing \
         was sent. Try again."
    )))
}

/// An idle row says its turn ended, not that nothing was asked since: a
/// permission or a choice can be on screen before its hook reports it, or
/// with no hook to report it, and a prompt's Enter would answer it. A screen
/// that cannot be read, or shows no dialog tend knows, leaves the row's word.
async fn no_dialog(
    store: &Store,
    backend: &SharedBackend,
    pane: &str,
    agents: &[Agent],
    socket: Option<&str>,
    session_id: Option<&str>,
) -> Result<(), String> {
    let kinds: Vec<_> = live_rows(pane, agents, socket, session_id)
        .iter()
        .map(|agent| agent.kind)
        .collect();
    let (backend, on, at) = (
        Arc::clone(backend),
        socket.map(str::to_owned),
        pane.to_owned(),
    );
    let asks = tokio::task::spawn_blocking(move || {
        backend
            .capture_pane_on(on.as_deref(), &at)
            .is_some_and(|screen| {
                kinds
                    .iter()
                    .any(|kind| crate::agent_tui::dialog_on_screen(&screen, *kind))
            })
    })
    .await
    .unwrap_or(false);
    if asks {
        return Err(format!(
            "{TARGET_NOT_IDLE}: the agent on pane {pane} shows a choice or a permission request; \
             nothing was sent. Answer it in the pane, or pass force=true to type into it anyway."
        ));
    }
    // A turn may have started while the screen was read.
    idle_gate(pane, &store.by_pane(pane).await, socket, session_id)
}

/// Whose turn failed, and on which server.
#[derive(Debug, PartialEq, Eq)]
struct FailedTurn {
    session: String,
    server: PathBuf,
}

/// The pane's one live row, when that row is a Claude whose own
/// hook reported that its turn ended on an error other than a usage limit.
///
/// The screen is read, and the prompt typed, on `socket`, so the row has to be
/// known to live on that very server: `%7` exists on every tmux server, and
/// two servers can share a socket name.
fn failed_turn(
    live: &[&Agent],
    socket: Option<&str>,
    resolve: &ResolveSocket,
) -> Option<FailedTurn> {
    let [agent] = live else {
        return None;
    };
    let recorded = agent.tmux_socket.as_deref()?;
    if !crate::backend::pane_endpoints_match(agent.pane.as_deref(), recorded, socket?) {
        return None;
    }
    let server = resolve(recorded, socket?)?;
    (agent.kind == AgentKind::ClaudeCode
        && agent.state == crate::AgentState::Error
        && agent.rate_limit_scope.is_none()
        && agent
            .state_source
            .is_some_and(|state| state.source == crate::provenance::StateSource::Hook))
    .then(|| FailedTurn {
        session: agent.session_id.clone(),
        server,
    })
}

pub const WORKER_DRAINING: &str = "worker_draining: managed terminal input is paused";

/// Take the pane's input guard. Waiting here is what keeps a second prompt
/// out of an input line another delivery is still submitting.
pub async fn lock_pane(collaboration: &CollaborationStore, pane: &str) -> PaneInputGuard {
    Arc::new(collaboration.worker_action_guard(pane).await)
}

/// One prompt to type into one pane.
#[derive(Debug, Clone, Copy)]
pub struct PromptDelivery<'a> {
    pub pane: &'a str,
    pub socket: Option<&'a str>,
    pub text: &'a str,
    /// Press Enter after the text.
    pub submit: bool,
    /// `Some` registers the prompt before typing, so the hook reporting it
    /// is stamped with this origin. `None` registers nothing and leaves the
    /// hook's own attribution.
    pub origin: Option<PromptOrigin>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryRefused {
    /// A worker drain paused this endpoint's input; nothing was typed.
    WorkerDraining,
    /// The backend refused before anything reached the pane; a caller may
    /// retry the whole delivery.
    NotSent,
    /// The backend was asked to type and did not report success (a failed
    /// or timed-out paste, a panic): the text may be in the pane. Retrying
    /// may type it twice.
    Unknown,
}

/// The text was typed. `submitted` says whether Enter was too.
pub struct Delivered {
    pub submitted: bool,
    observer: SubmissionObserver,
}

impl Delivered {
    /// Application evidence that the submitted prompt arrived; `None` when
    /// unknown or not submitted.
    pub async fn confirm(self) -> Option<bool> {
        if self.submitted {
            self.observer.confirm().await
        } else {
            None
        }
    }

    /// Require the turn hook to match the intended peer, not a replacement pane occupant.
    pub async fn peer_prompt_observed_at(self, session: &str) -> Option<time::OffsetDateTime> {
        if self.submitted {
            self.observer.observe(Some(session)).await
        } else {
            None
        }
    }
}

/// Take the pane's guard, then deliver. See [`deliver_prompt_holding`].
pub async fn deliver_prompt(
    collaboration: &CollaborationStore,
    store: &Store,
    backend: SharedBackend,
    delivery: PromptDelivery<'_>,
) -> Result<Delivered, DeliveryRefused> {
    let guard = lock_pane(collaboration, delivery.pane).await;
    let agents = store.by_pane(delivery.pane).await;
    deliver_prompt_holding(guard, collaboration, store, &agents, backend, delivery).await
}

/// The one prompt delivery path. With the pane's guard held for the whole
/// sequence: refuse a draining worker, register the expected prompt, type the
/// text, wait the host's submit grace, press Enter, and forget the
/// registration if Enter did not land. Text and Enter are two non-atomic
/// injections; holding the guard across both is what stops another delivery
/// from typing into the same line and being submitted with this one.
///
/// `agents` are the pane's rows, read after the guard was taken.
pub async fn deliver_prompt_holding(
    guard: PaneInputGuard,
    collaboration: &CollaborationStore,
    store: &Store,
    agents: &[Agent],
    backend: SharedBackend,
    delivery: PromptDelivery<'_>,
) -> Result<Delivered, DeliveryRefused> {
    deliver_prompt_by(None, guard, collaboration, store, agents, backend, delivery).await
}

/// [`deliver_prompt_holding`] for a caller that gives up and may send the
/// prompt again: after `type_by` nothing is typed ([`DeliveryRefused::NotSent`]).
pub async fn deliver_prompt_by(
    type_by: Option<std::time::Instant>,
    guard: PaneInputGuard,
    collaboration: &CollaborationStore,
    store: &Store,
    agents: &[Agent],
    backend: SharedBackend,
    delivery: PromptDelivery<'_>,
) -> Result<Delivered, DeliveryRefused> {
    let PromptDelivery {
        pane,
        socket,
        text,
        submit,
        origin,
    } = delivery;
    if collaboration.worker_input_blocked(pane, socket).await {
        return Err(DeliveryRefused::WorkerDraining);
    }
    let observer = SubmissionObserver::new(store, agents, socket, text);
    let expected = match origin {
        Some(origin) if submit && !text.is_empty() => {
            store.expect_prompt(pane, socket, text, origin).await
        }
        _ => None,
    };
    let (pane, socket, text) = (pane.to_owned(), socket.map(str::to_owned), text.to_owned());
    // `send_text_on` is a blocking shell-out / socket call.
    let (sent, submitted) = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        if type_by.is_some_and(|by| crate::backend::lookup::still_awaited(by, &pane).is_err()) {
            return (crate::TextSend::Refused, false);
        }
        let socket = socket.as_deref();
        let sent = backend.send_prompt_text_checked(socket, &pane, &text);
        let submitted = if sent == crate::TextSend::Sent && submit {
            if !text.is_empty() {
                std::thread::sleep(crate::backend::prompt_submit_grace(&pane));
            }
            backend.send_text_on(socket, &pane, "\r")
        } else {
            false
        };
        (sent, submitted)
    })
    .await
    // A panic in either phase may have come after the text landed.
    .unwrap_or((crate::TextSend::Unknown, false));
    if !submitted {
        if let Some(token) = expected {
            store.forget_expected_prompt(token);
        }
    }
    match sent {
        crate::TextSend::Sent => Ok(Delivered {
            submitted,
            observer,
        }),
        crate::TextSend::Refused => Err(DeliveryRefused::NotSent),
        crate::TextSend::Unknown => Err(DeliveryRefused::Unknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentEvent, AgentId};
    use time::OffsetDateTime;

    fn id(session: &str, socket: &str) -> AgentId {
        AgentId {
            kind: AgentKind::Codex,
            session_id: session.into(),
            surface: None,
            pane: Some("rmux:%7".into()),
            tmux_socket: Some(socket.into()),
            cwd: None,
        }
    }

    async fn start(store: &Store) -> Vec<Agent> {
        store
            .apply(&AgentEvent::Started {
                id: id("original", "/test.sock"),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        store.by_pane("rmux:%7").await
    }

    async fn submit(store: &Store, session: &str, socket: &str, text: &str) {
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id(session, socket),
                prompt: text.into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
    }

    /// Shows a Claude stopped on an API error and logs which socket was read.
    struct Stopped(std::sync::Mutex<Vec<Option<String>>>);

    impl crate::backend::PaneBackend for Stopped {
        fn kind(&self) -> crate::backend::HostKind {
            crate::backend::HostKind::Tmux
        }
        fn list_panes(&self) -> Vec<crate::tmux::PaneInfo> {
            Vec::new()
        }
        fn resolve_pane(&self, _: &str) -> Option<crate::tmux::PaneInfo> {
            None
        }
        fn capture_pane(&self, _: &str) -> Option<String> {
            None
        }
        fn capture_pane_on(&self, socket: Option<&str>, _: &str) -> Option<String> {
            self.0.lock().unwrap().push(socket.map(str::to_owned));
            Some(crate::agent_tui::stopped_on_error::tests::stopped_screen())
        }
        fn pane_pid_map(&self) -> std::collections::HashMap<u32, String> {
            std::collections::HashMap::new()
        }
        fn current_pane(&self) -> Option<String> {
            None
        }
        fn focus_pane(&self, _: &str) -> bool {
            false
        }
        fn send_text(&self, _: &str, _: &str) -> bool {
            false
        }
    }

    /// `default` can move to another server between the reads, whose `%7` may
    /// look the same. The server judged first is the one read twice and typed
    /// into, or nothing is typed.
    #[tokio::test]
    async fn a_failed_turn_keeps_the_server_its_socket_name_meant_first() {
        let store = Store::shared();
        store
            .apply(&AgentEvent::NotificationFired {
                id: tmux_id(),
                level: crate::NotificationLevel::Error,
                message: "API Error".into(),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let agents = store.by_pane("%7").await;
        for (then, expected) in [("/one/default", true), ("/two/default", false)] {
            let stopped = Arc::new(Stopped(std::sync::Mutex::default()));
            let backend: SharedBackend = stopped.clone();
            let lookups = std::sync::Mutex::new(vec![then, "/one/default"]);
            let resolve = move |_: &str, _: &str| lookups.lock().unwrap().pop().map(PathBuf::from);
            let on = Some("default");
            let gate = prompt_gate_resolving(&store, &backend, "%7", &agents, on, None, &resolve);
            let one = Some("/one/default".to_owned());
            let gate = gate.await;
            assert_eq!(gate.is_ok(), expected, "{gate:?}");
            if let Ok(socket) = gate {
                assert_eq!(socket, one);
            }
            assert_eq!(*stopped.0.lock().unwrap(), [one.clone(), one]);
        }
    }

    /// The gate judges only rows on the endpoint being typed into: a live row
    /// elsewhere neither vouches for nor blocks it.
    #[tokio::test]
    async fn the_idle_gate_is_scoped_to_the_selected_endpoint() {
        let store = Store::shared();
        let mut agents = start(&store).await;
        let mut other = agents[0].clone();
        other.session_id = "other".into();
        other.tmux_socket = Some("/other.sock".into());
        agents[0].state = crate::AgentState::Idle;
        other.state = crate::AgentState::Stopped;
        let rows = [agents[0].clone(), other.clone()];
        // Idle on A, only a stopped row on B: typing into B is untracked.
        assert!(idle_gate("rmux:%7", &rows, Some("/other.sock"), None).is_err());
        assert!(idle_gate("rmux:%7", &rows, Some("/test.sock"), None).is_ok());
        // Busy on A does not refuse an idle B.
        agents[0].state = crate::AgentState::Working;
        other.state = crate::AgentState::Idle;
        let rows = [agents[0].clone(), other];
        assert!(idle_gate("rmux:%7", &rows, Some("/other.sock"), None).is_ok());
        let refused = idle_gate("rmux:%7", &rows, Some("/test.sock"), None).unwrap_err();
        assert!(refused.starts_with(TARGET_NOT_IDLE), "{refused}");
    }

    #[tokio::test]
    async fn fast_submission_is_not_lost_before_wait_starts() {
        let store = Store::shared();
        let agents = start(&store).await;
        let observer = SubmissionObserver::new(&store, &agents, Some("/test.sock"), "continue");
        submit(&store, "original", "/test.sock", "continue").await;
        assert_eq!(observer.confirm().await, Some(true));
    }

    #[tokio::test]
    async fn historical_prompt_and_reused_pane_do_not_confirm_delivery() {
        let store = Store::shared();
        let agents = start(&store).await;
        submit(&store, "original", "/test.sock", "continue").await;
        let observer = SubmissionObserver::new(&store, &agents, Some("/test.sock"), "continue");
        submit(&store, "replacement", "/test.sock", "continue").await;
        submit(&store, "original", "/other.sock", "continue").await;
        submit(&store, "original", "/test.sock", "user's different prompt").await;
        assert_eq!(observer.confirm().await, None);
    }

    #[tokio::test]
    async fn missing_hook_and_empty_enter_are_unknown() {
        let store = Store::shared();
        let agents = start(&store).await;
        let observer = SubmissionObserver::new(&store, &agents, Some("/test.sock"), "continue");
        assert_eq!(observer.confirm().await, None);
        let observer = SubmissionObserver::new(&store, &agents, Some("/test.sock"), "");
        submit(&store, "original", "/test.sock", "some pending draft").await;
        assert_eq!(observer.confirm().await, None);
    }

    /// A Claude row in a native tmux pane, recorded with the short socket name
    /// its hooks report.
    fn tmux_id() -> AgentId {
        AgentId {
            kind: AgentKind::ClaudeCode,
            session_id: "original".into(),
            surface: None,
            pane: Some("%7".into()),
            tmux_socket: Some("default".into()),
            cwd: None,
        }
    }

    async fn tmux_event(store: &Store, prompt: Option<&str>) -> Vec<Agent> {
        let (id, at) = (tmux_id(), OffsetDateTime::now_utc());
        let event = match prompt {
            Some(prompt) => AgentEvent::PromptSubmitted {
                id,
                prompt: prompt.into(),
                at,
            },
            None => AgentEvent::Started { id, at },
        };
        store.apply(&event).await;
        store.by_pane("%7").await
    }

    /// MCP sends the `-S` path from its own `$TMUX`; the row holds `default`.
    #[tokio::test]
    async fn a_tmux_socket_path_and_its_short_name_confirm_as_one_server() {
        let store = Store::shared();
        let agents = tmux_event(&store, None).await;
        let path = crate::tmux::socket_path_or_default("default");
        let observer = SubmissionObserver::new(&store, &agents, path.to_str(), "continue");
        let other = path.with_file_name("other");
        let other = SubmissionObserver::new(&store, &agents, other.to_str(), "continue");
        // Another server's socket of the same name: this row's hook says
        // nothing of a prompt typed there.
        let namesake =
            SubmissionObserver::new(&store, &agents, Some("/elsewhere/default"), "continue");
        tmux_event(&store, Some("continue")).await;
        let (observer, other, namesake) =
            tokio::join!(observer.confirm(), other.confirm(), namesake.confirm());
        assert_eq!((observer, other, namesake), (Some(true), None, None));
    }

    /// rmux endpoints are full paths: one basename in two directories is two
    /// servers.
    #[tokio::test]
    async fn rmux_paths_sharing_a_basename_do_not_confirm_each_other() {
        let store = Store::shared();
        let agents = start(&store).await;
        let observer =
            SubmissionObserver::new(&store, &agents, Some("/elsewhere/test.sock"), "continue");
        submit(&store, "original", "/test.sock", "continue").await;
        assert_eq!(observer.confirm().await, None);
    }

    /// Claude Code reports a multi-line paste inside its own markers.
    #[tokio::test]
    async fn a_prompt_reported_as_a_claude_paste_confirms_and_keeps_its_origin() {
        let store = Store::shared();
        let agents = tmux_event(&store, None).await;
        let text = "Run the checks.\n\n- lint\n- unit tests";
        let observer = SubmissionObserver::new(&store, &agents, Some("default"), text);
        let mut prompts = store.subscribe_prompts();
        let token = store
            .expect_prompt("%7", Some("default"), text, PromptOrigin::Peer)
            .await;
        assert!(token.is_some());
        let reported =
            format!("\n\n<pasted_content id=\"3f9a\">\n{text}\n</pasted_content id=\"3f9a\">\n");
        tmux_event(&store, Some(&reported)).await;
        assert_eq!(observer.confirm().await, Some(true));
        assert_eq!(prompts.recv().await.unwrap().origin, PromptOrigin::Peer);
    }

    /// A prompt typed into another server's socket of the same name is never
    /// this row's: nothing is registered for it, so this row's own hook keeps
    /// an unknown origin and a delivery registered here stays unconsumed.
    #[tokio::test]
    async fn a_namesake_tmux_server_never_takes_a_registration() {
        let store = Store::shared();
        tmux_event(&store, None).await;
        let mut prompts = store.subscribe_prompts();
        let text = "Run the checks.\n\n- lint";
        let elsewhere = store
            .expect_prompt("%7", Some("/elsewhere/default"), text, PromptOrigin::Peer)
            .await;
        assert_eq!(elsewhere, None);
        let reported =
            format!("<pasted_content id=\"3f9a\">\n{text}\n</pasted_content id=\"3f9a\">");
        tmux_event(&store, Some(&reported)).await;
        assert_eq!(prompts.recv().await.unwrap().origin, PromptOrigin::Unknown);

        // Registered here by path, a hook naming the other server leaves it.
        let path = crate::tmux::socket_path_or_default("default");
        let token = store
            .expect_prompt("%7", path.to_str(), text, PromptOrigin::Peer)
            .await
            .unwrap();
        let mut row = store.by_pane("%7").await.remove(0);
        row.tmux_socket = Some("/elsewhere/default".into());
        let at = OffsetDateTime::now_utc();
        assert_eq!(
            store.take_expected_prompt(&row, text, at),
            PromptOrigin::Unknown
        );
        assert!(!store.expected_prompt_consumed(token));
        tmux_event(&store, Some(&reported)).await;
        assert_eq!(prompts.recv().await.unwrap().origin, PromptOrigin::Peer);
        assert!(store.expected_prompt_consumed(token));
    }

    #[test]
    fn only_a_paste_of_exactly_the_sent_text_reports_it() {
        let paste = |open: &str, body: &str, close: &str| {
            format!("<pasted_content id=\"{open}\">\n{body}\n</pasted_content id=\"{close}\">")
        };
        let sent = "line one\nline two\nline three";
        assert!(reports_prompt(AgentKind::Codex, sent, sent));
        assert!(reports_prompt(
            AgentKind::ClaudeCode,
            &paste("3f9a", sent, "3f9a"),
            sent
        ));
        // Only Claude Code writes those markers; elsewhere they were typed.
        assert!(!reports_prompt(
            AgentKind::Codex,
            &paste("3f9a", sent, "3f9a"),
            sent
        ));
        let whole = paste("3f9a", sent, "3f9a");
        for other in [
            // The person's own draft was submitted along with it.
            format!("{whole}\n\n and also this"),
            format!("my draft {whole}"),
            format!("{whole}\n{whole}"),
            paste("3f9a", sent, "77b0"),
            paste("3f9a", "line one\nline two", "3f9a"),
            paste("", sent, ""),
            format!("{sent}\n"),
        ] {
            assert!(
                !reports_prompt(AgentKind::ClaudeCode, &other, sent),
                "{other:?}"
            );
        }
    }

    #[test]
    fn native_prompt_boundaries_do_not_need_a_timer() {
        assert!(crate::backend::prompt_submit_grace("rmux:%7").is_zero());
        assert!(crate::backend::prompt_submit_grace("%7").is_zero());
        assert!(!crate::backend::prompt_submit_grace("cmux:p7").is_zero());
    }

    async fn origin_of(store: &Store, session: &str) -> Option<crate::PromptOrigin> {
        store
            .by_pane("rmux:%7")
            .await
            .into_iter()
            .find(|agent| agent.session_id == session)
            .and_then(|agent| agent.last_prompt_origin)
    }

    async fn submit_at(store: &Store, session: &str, socket: &str, text: &str, at: OffsetDateTime) {
        store
            .apply(&AgentEvent::PromptSubmitted {
                id: id(session, socket),
                prompt: text.into(),
                at,
            })
            .await;
    }

    #[tokio::test]
    async fn a_registered_delivery_stamps_exactly_the_prompt_it_typed() {
        use crate::PromptOrigin;
        let store = Store::shared();
        start(&store).await;
        let mut prompts = store.subscribe_prompts();
        let token = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "ship it",
                PromptOrigin::PersonViaTend,
            )
            .await;
        assert!(token.is_some());
        submit(&store, "original", "/test.sock", "ship it").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::PersonViaTend)
        );
        assert_eq!(
            prompts.recv().await.unwrap().origin,
            PromptOrigin::PersonViaTend
        );

        // The same text again, with no new delivery, is unknown.
        submit(&store, "original", "/test.sock", "ship it").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Unknown)
        );

        // Two identical deliveries each stamp one prompt, in order.
        let _ = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "continue",
                PromptOrigin::Peer,
            )
            .await;
        let _ = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "continue",
                PromptOrigin::Automation,
            )
            .await;
        submit(&store, "original", "/test.sock", "continue").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Peer)
        );
        submit(&store, "original", "/test.sock", "continue").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Automation)
        );

        // A pane with no tracked agent on that endpoint registers nothing.
        assert!(store
            .expect_prompt("rmux:%7", Some("/other.sock"), "hi", PromptOrigin::Peer)
            .await
            .is_none());

        // A forgotten delivery does not match.
        let token = store
            .expect_prompt("rmux:%7", Some("/test.sock"), "x", PromptOrigin::Peer)
            .await
            .unwrap();
        store.forget_expected_prompt(token);
        submit(&store, "original", "/test.sock", "x").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Unknown)
        );
    }

    #[tokio::test]
    async fn a_replacement_session_in_the_same_pane_never_takes_the_old_ones_delivery() {
        use crate::PromptOrigin;
        let store = Store::shared();
        start(&store).await;
        let _ = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "continue",
                PromptOrigin::Peer,
            )
            .await
            .unwrap();
        store
            .apply(&AgentEvent::Started {
                id: id("replacement", "/test.sock"),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        submit(&store, "replacement", "/test.sock", "continue").await;
        assert_eq!(
            origin_of(&store, "replacement").await,
            Some(PromptOrigin::Unknown)
        );
        // With two sessions on the pane, a new delivery cannot be bound.
        assert!(store
            .expect_prompt("rmux:%7", Some("/test.sock"), "go", PromptOrigin::Peer)
            .await
            .is_none());
    }

    /// A registration is consumed only by the hook for its own prompt;
    /// another registration's hook, or a forget, does not consume it.
    #[tokio::test]
    async fn a_registration_is_pending_until_its_own_hook() {
        use crate::PromptOrigin;
        let store = Store::shared();
        start(&store).await;
        let earlier = store
            .expect_prompt("rmux:%7", Some("/test.sock"), "earlier", PromptOrigin::Tend)
            .await
            .unwrap();
        let ours = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "continue",
                PromptOrigin::Tend,
            )
            .await
            .unwrap();
        assert!(!store.expected_prompt_consumed(earlier) && !store.expected_prompt_consumed(ours));
        submit(&store, "original", "/test.sock", "earlier").await;
        assert!(store.expected_prompt_consumed(earlier));
        assert!(!store.expected_prompt_consumed(ours));
        submit(&store, "original", "/test.sock", "continue").await;
        assert!(store.expected_prompt_consumed(ours));
        // Forgotten (or expired) is not consumed.
        let dropped = store
            .expect_prompt("rmux:%7", Some("/test.sock"), "never", PromptOrigin::Tend)
            .await
            .unwrap();
        store.forget_expected_prompt(dropped);
        assert!(!store.expected_prompt_consumed(dropped));
    }

    #[tokio::test]
    async fn cancelling_one_delivery_leaves_another_endpoints_alone() {
        use crate::PromptOrigin;
        let store = Store::shared();
        start(&store).await;
        store
            .apply(&AgentEvent::Started {
                id: id("second", "/two.sock"),
                at: OffsetDateTime::now_utc(),
            })
            .await;
        let first = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "continue",
                PromptOrigin::Peer,
            )
            .await
            .unwrap();
        let _ = store
            .expect_prompt(
                "rmux:%7",
                Some("/two.sock"),
                "continue",
                PromptOrigin::PersonViaTend,
            )
            .await
            .unwrap();
        store.forget_expected_prompt(first);
        submit(&store, "second", "/two.sock", "continue").await;
        assert_eq!(
            origin_of(&store, "second").await,
            Some(PromptOrigin::PersonViaTend)
        );
        submit(&store, "original", "/test.sock", "continue").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Unknown)
        );
    }

    #[tokio::test]
    async fn a_hook_stamped_before_the_delivery_is_an_older_prompt() {
        use crate::PromptOrigin;
        let store = Store::shared();
        start(&store).await;
        let earlier = OffsetDateTime::now_utc() - time::Duration::milliseconds(500);
        let _ = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "continue",
                PromptOrigin::Peer,
            )
            .await
            .unwrap();
        submit_at(&store, "original", "/test.sock", "continue", earlier).await;
        assert_eq!(origin_of(&store, "original").await, None);
        // A stale hook does not change live origin. The delivery is still
        // there for the prompt it typed.
        submit(&store, "original", "/test.sock", "continue").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Peer)
        );
    }

    #[tokio::test]
    async fn the_same_session_reporting_from_elsewhere_does_not_take_the_delivery() {
        use crate::PromptOrigin;
        let store = Store::shared();
        start(&store).await;
        let _ = store
            .expect_prompt(
                "rmux:%7",
                Some("/test.sock"),
                "continue",
                PromptOrigin::Peer,
            )
            .await
            .unwrap();
        // The session resumed on another server: not the prompt tend typed.
        submit(&store, "original", "/other.sock", "continue").await;
        let elsewhere = store
            .by_pane("rmux:%7")
            .await
            .into_iter()
            .find(|agent| agent.tmux_socket.as_deref() == Some("/other.sock"))
            .and_then(|agent| agent.last_prompt_origin);
        assert_ne!(elsewhere, Some(PromptOrigin::Peer));
        // Back where tend typed it, the delivery is still there.
        submit(&store, "original", "/test.sock", "continue").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Peer)
        );
    }

    #[test]
    fn callers_may_declare_only_a_person_peer_or_automation() {
        use crate::PromptOrigin;
        assert_eq!(PromptOrigin::declared(None), PromptOrigin::Tend);
        assert_eq!(
            PromptOrigin::declared(Some(PromptOrigin::Unknown)),
            PromptOrigin::Tend
        );
        assert_eq!(
            PromptOrigin::declared(Some(PromptOrigin::PersonViaTend)),
            PromptOrigin::PersonViaTend
        );
    }

    /// Records every injection. Typing is slow, so two unguarded deliveries
    /// would both type before either presses Enter.
    struct SlowPane {
        keys: std::sync::Mutex<Vec<String>>,
    }

    impl crate::PaneBackend for SlowPane {
        fn kind(&self) -> crate::HostKind {
            crate::HostKind::Tmux
        }
        fn list_panes(&self) -> Vec<crate::tmux::PaneInfo> {
            Vec::new()
        }
        fn resolve_pane(&self, _: &str) -> Option<crate::tmux::PaneInfo> {
            None
        }
        fn capture_pane(&self, _: &str) -> Option<String> {
            None
        }
        fn pane_pid_map(&self) -> std::collections::HashMap<u32, String> {
            std::collections::HashMap::new()
        }
        fn current_pane(&self) -> Option<String> {
            None
        }
        fn focus_pane(&self, _: &str) -> bool {
            false
        }
        fn send_text(&self, _: &str, text: &str) -> bool {
            self.keys.lock().unwrap().push(text.into());
            true
        }
        fn send_prompt_text_on(&self, _: Option<&str>, _: &str, text: &str) -> bool {
            std::thread::sleep(Duration::from_millis(100));
            self.keys.lock().unwrap().push(text.into());
            true
        }
    }

    fn slow_pane() -> Arc<SlowPane> {
        Arc::new(SlowPane {
            keys: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn delivery(text: &str) -> PromptDelivery<'_> {
        PromptDelivery {
            pane: "rmux:%7",
            socket: Some("/test.sock"),
            text,
            submit: true,
            origin: Some(PromptOrigin::Peer),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_pane_guard_keeps_two_deliveries_out_of_one_input_line() {
        let store = Store::shared();
        start(&store).await;
        let collaboration =
            CollaborationStore::in_memory(crate::collaboration::CollaborationOptions::default());
        let pane = slow_pane();
        let backend: SharedBackend = pane.clone();
        let (first, second) = tokio::join!(
            deliver_prompt(&collaboration, &store, backend.clone(), delivery("wake")),
            deliver_prompt(&collaboration, &store, backend.clone(), delivery("review")),
        );
        assert!(first.unwrap().submitted);
        assert!(second.unwrap().submitted);
        let keys = pane.keys.lock().unwrap().clone();
        // Each prompt is followed by its own Enter, in either order.
        assert!(
            keys == ["wake", "\r", "review", "\r"] || keys == ["review", "\r", "wake", "\r"],
            "deliveries interleaved: {keys:?}"
        );
    }

    #[tokio::test]
    async fn a_delivery_waits_for_a_held_pane_guard() {
        let store = Store::shared();
        start(&store).await;
        let collaboration =
            CollaborationStore::in_memory(crate::collaboration::CollaborationOptions::default());
        let pane = slow_pane();
        let held = lock_pane(&collaboration, "rmux:%7").await;
        let waiting = tokio::spawn({
            let collaboration = collaboration.clone();
            let store = store.clone();
            let backend: SharedBackend = pane.clone();
            async move {
                deliver_prompt(&collaboration, &store, backend, delivery("late"))
                    .await
                    .map(|d| d.submitted)
            }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            pane.keys.lock().unwrap().is_empty(),
            "typed under a held guard"
        );
        drop(held);
        assert_eq!(waiting.await.unwrap(), Ok(true));
        assert_eq!(*pane.keys.lock().unwrap(), ["late", "\r"]);
    }

    #[tokio::test]
    async fn a_draining_worker_is_refused_and_nothing_is_registered() {
        let store = Store::shared();
        start(&store).await;
        let collaboration =
            CollaborationStore::in_memory(crate::collaboration::CollaborationOptions::default());
        collaboration
            .block_worker_input_for_test("rmux:%7", Some("/test.sock"))
            .await;
        let pane = slow_pane();
        let refused = deliver_prompt(&collaboration, &store, pane.clone(), delivery("go")).await;
        assert!(matches!(refused, Err(DeliveryRefused::WorkerDraining)));
        assert!(pane.keys.lock().unwrap().is_empty());
        // No expected prompt was left behind for a later hook to take.
        submit(&store, "original", "/test.sock", "go").await;
        assert_eq!(
            origin_of(&store, "original").await,
            Some(PromptOrigin::Unknown)
        );
    }

    /// The 2026-11-14 stall: a stop left uncertain on 11-09 still paused
    /// input to pane %19 after a tmux restore gave that id to another agent,
    /// so every typed wake to it was refused without a trace. Once its fenced
    /// process is gone, the stop resolves and the pane takes input again.
    #[tokio::test]
    async fn a_stop_whose_process_exited_no_longer_refuses_the_pane() {
        let store = Store::shared();
        start(&store).await;
        let collaboration =
            CollaborationStore::in_memory(crate::collaboration::CollaborationOptions::default());
        // This pid with another birth: the fenced process has exited.
        let gone = crate::collaboration::ProcessFence {
            pid: std::process::id(),
            birth: "a process that has exited".into(),
        };
        collaboration
            .plant_uncertain_stop_for_test("rmux:%7", Some("/test.sock"), gone)
            .await;
        let pane = slow_pane();
        let refused = deliver_prompt(&collaboration, &store, pane.clone(), delivery("go")).await;
        assert!(matches!(refused, Err(DeliveryRefused::WorkerDraining)));

        assert_eq!(collaboration.resolve_exited_drains().await.unwrap(), 1);
        let views = collaboration.worker_drains().await;
        assert_eq!(
            views[0].phase,
            crate::collaboration::WorkerDrainPhase::Exited
        );
        let delivered = deliver_prompt(&collaboration, &store, pane.clone(), delivery("go")).await;
        assert_eq!(delivered.map(|d| d.submitted), Ok(true));
        assert_eq!(*pane.keys.lock().unwrap(), ["go", "\r"]);
        // Resolved once; nothing left to resolve.
        assert_eq!(collaboration.resolve_exited_drains().await.unwrap(), 0);
    }

    /// A stop whose process is still alive stays unresolved and keeps the
    /// pane's input paused: only exit evidence releases it.
    #[tokio::test]
    async fn a_stop_whose_process_lives_keeps_refusing_the_pane() {
        let store = Store::shared();
        start(&store).await;
        let collaboration =
            CollaborationStore::in_memory(crate::collaboration::CollaborationOptions::default());
        collaboration
            .block_worker_input_for_test("rmux:%7", Some("/test.sock"))
            .await;
        assert_eq!(collaboration.resolve_exited_drains().await.unwrap(), 0);
        let pane = slow_pane();
        let refused = deliver_prompt(&collaboration, &store, pane.clone(), delivery("go")).await;
        assert!(matches!(refused, Err(DeliveryRefused::WorkerDraining)));
        assert!(pane.keys.lock().unwrap().is_empty());
    }
}
