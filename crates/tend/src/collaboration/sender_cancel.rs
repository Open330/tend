//! A sender takes back its own request before the recipient acted on it.
//!
//! [`CollaborationStore::cancel_for`] cancels a queued request for a sender
//! on this host. This adds the two cases it leaves out:
//!
//! - **From another host.** A request a Fleet host relayed is stored here as
//!   the console's, so only its recorded origin says who sent it: the
//!   sending node and the agent that asked. Both must match.
//! - **A duplicate that was typed but never started.** Tend claims a request
//!   before it types the body, so a sender could never take back one whose
//!   text went nowhere: it stayed open, reserving its folder, until the
//!   recipient answered it. The sender names the request it repeats
//!   (`duplicate_of`), and the recipient must be shown not to have started.
//!
//! Everything is decided under the mailbox transaction lock, which a claim, a
//! wake and a turn offer also take, so exactly one of a cancel and a claim
//! wins. What cannot be shown unread or unstarted is refused as before; the
//! recipient's own reply, or `tend msg release-hold` once it is gone, still
//! ends such a request.
//!
//! "Read" is what the mailbox records: a claim, a delivered wake or an offer.
//! A recipient that listed its inbox without claiming leaves no trace.
use super::{
    hold_review, recovery::exact_agent, wake_retry, CollaborationError, CollaborationRequest,
    CollaborationStore, Participant, RequestRetirement, RequestStatus,
};
use crate::{fleet::NodeId, Agent, AgentKind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use time::OffsetDateTime;

/// `hello` capability: `collaboration_cancel` takes `sender`.
pub const SENDER_CANCEL_CAPABILITY: &str = "collaboration_sender_cancel_v1";

/// [`RequestRetirement::reason`] of a request its sender took back.
const CANCELLED: &str = "cancelled by its sender";
const DUPLICATE: &str = "its sender declared it a duplicate";

/// Who takes the request back, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SenderCancel {
    /// The Fleet node the request was sent from; absent on its own host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_node_id: Option<NodeId>,
    /// The session of the agent there that sent it; absent when a person did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_session: Option<String>,
    /// The request this one repeats, on the recipient's host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
}

impl SenderCancel {
    /// The mark a cancelled row keeps, by which a retry whose first answer
    /// was lost recognises its own cancellation.
    fn retirement(&self, at: OffsetDateTime) -> RequestRetirement {
        let evidence = match (&self.duplicate_of, &self.source_node_id) {
            (Some(other), _) => format!("duplicate of {other}"),
            (None, Some(node)) => format!("cancelled from Fleet node {}", node.as_str()),
            (None, None) => "cancelled on this host".to_owned(),
        };
        RequestRetirement {
            reason: if self.duplicate_of.is_some() {
                DUPLICATE
            } else {
                CANCELLED
            }
            .to_owned(),
            evidence,
            at,
        }
    }
}

fn refused(id: &str, why: impl std::fmt::Display) -> CollaborationError {
    CollaborationError::NotCancellable {
        request: id.to_owned(),
        why: why.to_string(),
    }
}

/// `caller` with `cancel` is who sent `request`.
fn is_sender(request: &CollaborationRequest, caller: &Participant, cancel: &SenderCancel) -> bool {
    if !request.from.same_session(caller) {
        return false;
    }
    let Some(source) = &cancel.source_node_id else {
        return true;
    };
    request.from.console
        && request.source_node_id.as_ref() == Some(source)
        && request
            .initiator
            .as_ref()
            .map(|initiator| initiator.agent_session_id.as_str())
            == cancel.initiator_session.as_deref()
}

/// Why a queued request may already have been read, if it may.
fn queued_but_shown(request: &CollaborationRequest) -> Option<&'static str> {
    if request.wake_delivery.is_some() {
        return Some("it is being delivered to its recipient now");
    }
    // A request that expects a reply is worked on only once it is claimed,
    // whatever pointed at it. A notice is read by being shown.
    if !request.expects_reply
        && (request.notified_at.is_some()
            || request
                .turn_offer
                .as_ref()
                .is_some_and(|offer| offer.latest_offer_at().is_some()))
    {
        return Some("its recipient was already shown it");
    }
    None
}

/// Tend claimed `request` to type it, the delivery ended, and nothing on the
/// row says the recipient did anything with it.
fn typed_only(request: &CollaborationRequest) -> bool {
    request.status == RequestStatus::Claimed
        && request.expects_reply
        && request.human_action.is_none()
        && !request.to.console
        && request.wake_delivery.is_none()
        && request.wake_prompt_observed_at.is_none()
        && request.updates.is_empty()
        // Tend claims before it types; an agent claims after its wake.
        && request
            .claimed_at
            .zip(request.notified_at)
            .is_some_and(|(claimed, notified)| claimed <= notified)
}

/// The recipient's exact session took no turn since `request` was typed.
fn never_started(request: &CollaborationRequest, agents: &[Agent], now: OffsetDateTime) -> bool {
    let (Some(typed_at), Some(agent)) = (request.claimed_at, exact_agent(&request.to, agents))
    else {
        return false;
    };
    now - typed_at >= wake_retry::WAKE_SUBMIT_GRACE
        // Only these report every turn by hook and draw a prompt Tend can
        // read as empty, and this session's hooks have reported one: a row
        // that never moves would otherwise prove nothing.
        && matches!(agent.kind, AgentKind::ClaudeCode | AgentKind::Codex)
        && (agent.last_prompt_at.is_some() || agent.last_response_at.is_some())
        && wake_retry::untouched_since(agent, typed_at)
}

/// The request `cancel` names as the one `request` repeats can stand in for
/// it: the same sender's, to the same session, and itself not taken back.
fn duplicate_stands(
    request: &CollaborationRequest,
    caller: &Participant,
    cancel: &SenderCancel,
    other: &str,
    requests: &HashMap<String, CollaborationRequest>,
) -> Result<(), &'static str> {
    if other == request.id {
        return Err("a request cannot be a duplicate of itself");
    }
    let Some(kept) = requests.get(other) else {
        return Err("the request it is said to repeat is not on this host");
    };
    if kept.to.agent_session_id != request.to.agent_session_id || !is_sender(kept, caller, cancel) {
        return Err("the request it is said to repeat has another sender or recipient");
    }
    if matches!(
        kept.status,
        RequestStatus::Cancelled | RequestStatus::Expired
    ) || kept.retirement.is_some()
    {
        return Err("the request it is said to repeat was itself cancelled, retired or expired");
    }
    Ok(())
}

impl CollaborationStore {
    /// The recipient of `request_id` when only its pane can still say
    /// whether a typed request was taken up; `None` when the row alone
    /// decides.
    pub async fn typed_recipient(&self, request_id: &str) -> Option<Participant> {
        let requests = self.requests.read().await;
        requests
            .get(request_id)
            .filter(|request| typed_only(request))
            .map(|request| request.to.clone())
    }

    /// Cancel `request_id` for its sender (see the module docs).
    ///
    /// `prompt_empty` is whether the recipient's pane was just seen at an
    /// empty prompt ([`crate::recipient_prompt::prompt_empty`]); it matters
    /// only for a request that was typed ([`Self::typed_recipient`]). The
    /// registry is held still through the commit, so a turn that starts
    /// meanwhile is seen here or finds the request cancelled. The same
    /// cancellation again returns the cancelled row.
    pub async fn cancel_by_sender(
        &self,
        caller: &Participant,
        request_id: &str,
        cancel: &SenderCancel,
        prompt_empty: bool,
        registry: &crate::state::Store,
    ) -> Result<CollaborationRequest, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let requests = self.requests.read().await;
        let original = requests
            .get(request_id)
            .ok_or_else(|| CollaborationError::NotFound(request_id.into()))?;
        if !is_sender(original, caller, cancel) || super::involves_external(original) {
            return Err(CollaborationError::NotParticipant(request_id.into()));
        }
        let now = OffsetDateTime::now_utc();
        let mark = cancel.retirement(now);
        if original.status.is_terminal() {
            let own = original
                .retirement
                .as_ref()
                .is_some_and(|r| r.reason == mark.reason && r.evidence == mark.evidence);
            return if own {
                Ok(original.clone())
            } else {
                Err(CollaborationError::AlreadyTerminal(request_id.into()))
            };
        }
        if let Some(other) = &cancel.duplicate_of {
            duplicate_stands(original, caller, cancel, other, &requests)
                .map_err(|why| refused(request_id, why))?;
        }
        // Lock order as in `release_hold`: the mailbox's, then the registry's.
        let hold = registry.hold().await;
        if original.status == RequestStatus::Queued {
            if let Some(why) = queued_but_shown(original) {
                return Err(refused(request_id, why));
            }
        } else if cancel.duplicate_of.is_none() || !typed_only(original) {
            return Err(CollaborationError::AlreadyClaimed(request_id.into()));
        } else if !hold_review::descendants(original, &requests).is_empty()
            || !never_started(original, &hold.agents(), now)
        {
            return Err(refused(
                request_id,
                "its recipient may have started it: its session is not shown idle and untouched since the request was typed",
            ));
        } else if !prompt_empty {
            return Err(refused(
                request_id,
                "its text may still be in the recipient's prompt, which could not be read as empty",
            ));
        }
        let mut cancelled = original.clone();
        cancelled.status = RequestStatus::Cancelled;
        cancelled.retirement = Some(mark);
        if let Some(info) = &mut cancelled.interruption {
            info.active = false;
        }
        let mut changed = vec![cancelled.clone()];
        if let Some(action) = hold_review::linked_recovery(original, &requests) {
            let mut closed = action.clone();
            closed.status = RequestStatus::Cancelled;
            if let Some(info) = &mut closed.interruption {
                info.active = false;
            }
            changed.push(closed);
        }
        drop(requests);
        self.commit_request_rows(&changed).await?;
        drop(hold);
        self.publish_change();
        Ok(cancelled)
    }
}

#[cfg(test)]
#[path = "sender_cancel_tests.rs"]
mod tests;
