//! Why a request, or the reply to one, has not been handed over.
//!
//! The waker follows a vanished session to whoever holds its name in its
//! window, and refuses when that window is not established to be the same one
//! ([`super::RecipientSlot::same_window`]). A refusal must not look like
//! silence, so each pass leaves its reasons here and they are read with the
//! request (`execution_observation.undelivered`).
//!
//! They are kept in memory and worked out again by every pass: rows stored
//! before are explained without being rewritten. Only a request that recorded
//! its window's server is also marked interrupted
//! ([`RECIPIENT_WINDOW_UNCONFIRMED`]), which ends its sender's wait.

use super::{
    pane_of, sender_follow, CollaborationRequest, CollaborationStore, Participant, RequestStatus,
    PENDING_SESSION_PREFIX,
};
use crate::tmux::PaneInfo;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use time::OffsetDateTime;

/// Interruption reason of a request whose recipient is gone while a stranger
/// holds its name in a window of the same id.
pub const RECIPIENT_WINDOW_UNCONFIRMED: &str = "recipient_window_unconfirmed";

/// What was not handed over.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// The request, to its recipient.
    Request,
    /// The reply, to the request's sender.
    Reply,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The session is gone and no single session has its name in its window.
    SessionGone,
    /// The session is gone. One with its name is in a window of the same id,
    /// which is not established to be the same window.
    WindowUnconfirmed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Undelivered {
    pub part: Part,
    pub reason: Reason,
    /// When a pass first found it so. Starts over when tendd restarts.
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
}

impl Undelivered {
    /// One sentence for whoever reads the request.
    #[must_use]
    pub const fn explain(&self) -> &'static str {
        match (self.part, self.reason) {
            (Part::Request, Reason::SessionGone) => {
                "Not delivered: the recipient's session is gone. If it returns, it still gets the request."
            }
            (Part::Request, Reason::WindowUnconfirmed) => {
                "Not delivered: the recipient's session is gone. The agent now in a window with the same id could not be confirmed as the one addressed (the terminal server restarted since, or does not say when it started). Cancel this request and send it to an agent you have checked."
            }
            (Part::Reply, Reason::SessionGone) => {
                "The reply is stored but nobody was told: the asking session is gone. If it returns, it is still told."
            }
            (Part::Reply, Reason::WindowUnconfirmed) => {
                "The reply is stored but was not given to anyone: the asking session is gone, and the agent now in a window with the same id could not be confirmed as the one that asked (the terminal server restarted since, or does not say when it started)."
            }
        }
    }
}

/// Why the vanished recipient of `request` has no successor.
#[must_use]
pub fn request_reason(
    request: &CollaborationRequest,
    participants: &[Participant],
    panes: &[PaneInfo],
) -> Reason {
    let stranger = request.to_slot.as_ref().is_some_and(|slot| {
        participants.iter().any(|p| {
            !p.same_endpoint(&request.from)
                && slot.held_by(p, panes)
                && !slot.same_window(p, panes, request.created_at)
        })
    });
    if stranger {
        Reason::WindowUnconfirmed
    } else {
        Reason::SessionGone
    }
}

/// Why the vanished sender of `request` has no successor to give the reply.
#[must_use]
pub fn reply_reason(
    request: &CollaborationRequest,
    participants: &[Participant],
    panes: &[PaneInfo],
) -> Reason {
    if sender_follow::held_by_a_stranger(request, participants, panes) {
        Reason::WindowUnconfirmed
    } else {
        Reason::SessionGone
    }
}

/// A request waiting for the agent that starts in a pane is matched by that
/// pane's id alone. Whether the server holding the pane now started after the
/// request was made, so the id means another pane.
///
/// A server that does not say when it started passes: this wait lasts from a
/// launch to the agent's first hook, and is all such a backend offers.
#[must_use]
pub fn pending_pane_replaced(request: &CollaborationRequest, panes: &[PaneInfo]) -> bool {
    waits_for_a_pane(request)
        && pane_of(&request.to, panes)
            .and_then(|pane| pane.server_started_at)
            .is_some_and(|started| started > request.created_at.unix_timestamp())
}

fn waits_for_a_pane(request: &CollaborationRequest) -> bool {
    request
        .to
        .agent_session_id
        .starts_with(PENDING_SESSION_PREFIX)
}

impl CollaborationStore {
    /// Replace the reasons with this pass's. A reason that stands keeps when
    /// it was first found.
    pub fn note_undelivered(&self, found: Vec<(String, Part, Reason)>) {
        let now = OffsetDateTime::now_utc();
        let mut notes = self
            .undelivered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = notes.take().unwrap_or_default();
        *notes = Some(
            found
                .into_iter()
                .map(|(id, part, reason)| {
                    let since = before
                        .get(&id)
                        .filter(|note| note.part == part && note.reason == reason)
                        .map_or(now, |note| note.since);
                    let note = Undelivered {
                        part,
                        reason,
                        since,
                    };
                    (id, note)
                })
                .collect::<HashMap<_, _>>(),
        );
    }

    fn undelivered_note(&self, request: &CollaborationRequest) -> Option<Undelivered> {
        let part = if request.status.is_terminal() {
            Part::Reply
        } else {
            Part::Request
        };
        self.undelivered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()?
            .get(&request.id)
            .copied()
            // Handed over since the pass that noted it.
            .filter(|note| {
                note.part == part
                    && match part {
                        Part::Reply => request.reply_wake_owed(),
                        Part::Request => {
                            request.status == RequestStatus::Queued && request.notified_at.is_none()
                        }
                    }
            })
    }

    /// Attach why `request` was not handed over to a copy being read out.
    pub fn observe_undelivered(&self, request: &mut CollaborationRequest) {
        if let Some(note) = self.undelivered_note(request) {
            request
                .execution_observation
                .get_or_insert_with(Default::default)
                .undelivered = Some(note);
        }
    }

    /// Whether the last pass found only a stranger where `request`, or its
    /// reply, was to go.
    pub(super) fn withheld_from_window(&self, request: &CollaborationRequest) -> bool {
        self.undelivered_note(request)
            .is_some_and(|note| note.reason == Reason::WindowUnconfirmed)
    }

    /// Whether `request` waits for the agent starting in a pane whose id now
    /// means another pane ([`pending_pane_replaced`]): whoever is in it may
    /// not take the request.
    pub(super) fn withheld_from_pane(&self, request: &CollaborationRequest) -> bool {
        waits_for_a_pane(request) && self.withheld_from_window(request)
    }

    /// The interruption reason for a request withheld from a stranger, once
    /// that has stood for the grace a session has to come back in. Only for
    /// a request that recorded its window's server: older rows are explained
    /// when read and stay as they were stored.
    pub(super) fn recipient_window_unconfirmed(
        &self,
        request: &CollaborationRequest,
        now: OffsetDateTime,
    ) -> Option<&'static str> {
        request.to_slot.as_ref()?.server_started_at?;
        let unscanned = self
            .undelivered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none();
        let holds = if unscanned {
            // tendd restarted and has not looked yet: an episode stands.
            request.status == RequestStatus::Queued
                && request.notified_at.is_none()
                && request
                    .interruption
                    .as_ref()
                    .is_some_and(|info| info.active && info.reason == RECIPIENT_WINDOW_UNCONFIRMED)
        } else {
            self.undelivered_note(request).is_some_and(|note| {
                note.reason == Reason::WindowUnconfirmed
                    && now - note.since >= sender_follow::SENDER_GONE_GRACE
            })
        };
        holds.then_some(RECIPIENT_WINDOW_UNCONFIRMED)
    }
}
