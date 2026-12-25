//! Whether a recipient's pane positively shows its agent at an empty prompt.
//!
//! Read by the waker before it types into a person's session, and by a
//! sender's cancellation of a request whose text was typed but never taken
//! up ([`crate::collaboration::sender_cancel`]): text still in the prompt
//! could be submitted later.
use crate::collaboration::{turn_offer::PointerHoldReason, Participant};
use crate::worker_stop::IdlePrompt;
use crate::SharedBackend;

/// The backend that owns `pane`'s id namespace, if it can take text.
#[must_use]
pub fn text_backend(backends: &[SharedBackend], pane: &str) -> Option<SharedBackend> {
    let kind = crate::backend::pane_id_host_kind(pane)?;
    backends
        .iter()
        .find(|backend| backend.kind() == kind && backend.caps().send_text)
        .cloned()
}

/// Whether a listed pane's server is the addressed one.
#[must_use]
pub fn endpoint_matches(pane: &str, actual: Option<&str>, expected: Option<&str>) -> bool {
    match (actual, expected) {
        (None, None) => true,
        (Some(actual), Some(expected)) => {
            crate::backend::pane_endpoints_match(Some(pane), actual, expected)
        }
        _ => false,
    }
}

/// `recipient`'s pane as listed now on its own server (one pane id can exist
/// on several), or `None` when it is missing or ambiguous.
pub async fn addressed_pane(
    backend: SharedBackend,
    recipient: &Participant,
) -> Option<crate::tmux::PaneInfo> {
    let (pane_id, socket) = (recipient.pane.clone(), recipient.socket.clone());
    let listed = tokio::task::spawn_blocking(move || {
        backend
            .list_panes()
            .into_iter()
            .filter(|pane| {
                pane.pane_id == pane_id
                    && endpoint_matches(&pane_id, pane.socket.as_deref(), socket.as_deref())
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let pane = listed.first().cloned()?;
    // A grouped session lists one pane several times; anything else is
    // ambiguity, not evidence.
    (!listed
        .iter()
        .any(|other| other.window_id != pane.window_id || other.socket != pane.socket))
    .then_some(pane)
}

/// The pane's foreground program is positively the agent itself (not a
/// shell or another program left running under its old screen), and its raw
/// screen positively shows an empty, idle prompt at the bottom. `Err` says
/// which of these did not hold.
pub async fn prompt_empty(
    recipient: &Participant,
    backends: &[SharedBackend],
) -> Result<(), PointerHoldReason> {
    let Some(backend) = text_backend(backends, &recipient.pane) else {
        return Err(PointerHoldReason::PromptUnreadable);
    };
    let Some(pane) = Box::pin(addressed_pane(backend.clone(), recipient)).await else {
        return Err(PointerHoldReason::OccupantChanged);
    };
    let recipient = recipient.clone();
    tokio::task::spawn_blocking(move || {
        if !crate::discovery::foreground_is_agent(&pane, recipient.agent_kind) {
            return Err(PointerHoldReason::ForegroundNotAgent);
        }
        let raw = backend
            .capture_pane_on(recipient.socket.as_deref(), &recipient.pane)
            .ok_or(PointerHoldReason::PromptUnreadable)?;
        match crate::worker_stop::read_idle_prompt(&raw, recipient.agent_kind) {
            IdlePrompt::Empty => Ok(()),
            IdlePrompt::Draft => Err(PointerHoldReason::PromptHasDraft),
            IdlePrompt::Unreadable => Err(PointerHoldReason::PromptUnreadable),
        }
    })
    .await
    .unwrap_or(Err(PointerHoldReason::PromptUnreadable))
}
