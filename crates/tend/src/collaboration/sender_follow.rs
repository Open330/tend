//! Reply wakes that follow their sender.
//!
//! A reply wake is typed into the sender's own session once it is Idle. When
//! that session ended (it exited, or the provider replaced it, as Claude Code
//! does on `/clear`), the wake had nowhere to go and the reply sat unread with
//! nobody told. Recipients already follow their slot to a successor
//! (`successor_for`); this does the same for senders.
//!
//! A request records the names its sender held when it was sent: its alias
//! and first role, in its window. When the sender's session is gone, meaning
//! not in the pane scan and with no live registry row, and exactly one other
//! live session holds that alias (or, failing that, that role), the request's
//! sender is rebound to it. A session that merely reuses the sender's pane
//! inherits nothing, as everywhere else in the mailbox. Nor does one in a
//! window that only reuses the sender's window id after the terminal server
//! restarted (`RecipientSlot::same_window`). The reply wake and the right to read the reply move with
//! it. With no single successor, a human item is opened after
//! [`SENDER_GONE_GRACE`] instead of dropping the wake silently. The wake stays
//! owed either way, so a returning session still gets it.
use super::{
    CollaborationError, CollaborationRequest, CollaborationStore, HumanAction, Participant,
    RecipientSlot, RequestKind, RequestStatus, WorkMode,
};
use crate::state::Agent;
use crate::tmux::PaneInfo;
use crate::{AgentKind, AgentState};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// How long a terminal reply waits for its vanished sender (or a successor)
/// before a person is told.
pub const SENDER_GONE_GRACE: time::Duration = time::Duration::minutes(2);

/// Sender-side slot following, kept on the request.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SenderFollowState {
    /// The slot the sender held when it sent the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<RecipientSlot>,
    /// Sender sessions this request followed away from, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rebound_from: Vec<String>,
    /// The human item opened because the sender is gone with no successor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_action_request_id: Option<String>,
    /// When that item was opened, a session under the sender's name was in
    /// a window not established to be the sender's: said in the item.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub window_unconfirmed: bool,
}

/// The names `sender` can be followed by: its alias and its first role, in
/// its durable Work when it has one, else its window. None when it has
/// neither name.
pub(super) fn sender_slot(
    sender: &Participant,
    work: Option<(String, String)>,
) -> Option<RecipientSlot> {
    if sender.console
        || super::is_pending_session(&sender.agent_session_id)
        || (sender.alias.is_none() && sender.roles.is_empty())
    {
        return None;
    }
    let server_started_at = work.is_none().then_some(sender.server_started_at).flatten();
    let (workspace_id, work_id) = work.unzip();
    Some(RecipientSlot {
        room: sender.room.clone(),
        workspace_id,
        work_id,
        role: sender.roles.first().cloned(),
        alias: sender.alias.clone(),
        server_started_at,
    })
}

/// Where an owed reply wake for `request` can go now.
#[derive(Debug, Clone, PartialEq)]
pub enum SenderWhereabouts {
    /// The sender's session is still around (perhaps busy, or briefly out of
    /// the pane scan); the ordinary wake handles it.
    Present,
    /// The session is gone and exactly this one session holds its slot.
    Successor(Box<Participant>),
    /// The session is gone and no single session holds its slot, or the one
    /// that does is not established to be in the sender's own window.
    Gone,
}

/// Judge the sender of an owed reply against the current scan and registry.
pub fn sender_whereabouts(
    request: &CollaborationRequest,
    participants: &[Participant],
    agents: &[Agent],
    panes: &[PaneInfo],
) -> SenderWhereabouts {
    let sender = &request.from;
    // Daemon services (recovery, this module's own items) have no session to
    // follow; their replies are consumed by the daemon.
    if sender.agent_session_id.starts_with("tend:")
        || sender.console
        || super::is_pending_session(&sender.agent_session_id)
        || participants
            .iter()
            .any(|p| !p.console && p.same_session(sender))
        || agents.iter().any(|agent| {
            agent.session_id == sender.agent_session_id && agent.state != AgentState::Stopped
        })
    {
        return SenderWhereabouts::Present;
    }
    let candidate = |p: &&Participant| {
        !p.console
            && !p.same_session(sender)
            && !p.same_session(&request.to)
            // Not one still launching: its pending id stands for whoever
            // starts in that pane, and the session is followed once it has.
            && !super::is_pending_session(&p.agent_session_id)
            && !p
                .agent_session_id
                .starts_with(crate::state::SYNTHETIC_SESSION_PREFIX)
    };
    // The one session that now holds the sender's alias, else its role.
    // Never a session merely because it reuses the sender's pane: identity
    // does not follow pane reuse.
    let Some(slot) = request
        .sender_follow
        .as_ref()
        .and_then(|follow| follow.slot.as_ref())
    else {
        return SenderWhereabouts::Gone;
    };
    let narrowed = |role: Option<&String>, alias: Option<&String>| {
        (role.is_some() || alias.is_some()).then(|| RecipientSlot {
            role: role.cloned(),
            alias: alias.cloned(),
            ..slot.clone()
        })
    };
    // The preferred name decides when anyone holds it: an alias held by
    // several sessions is ambiguous and never falls back to the role.
    for slot in [
        narrowed(None, slot.alias.as_ref()),
        narrowed(slot.role.as_ref(), None),
    ]
    .into_iter()
    .flatten()
    {
        let holders: Vec<_> = participants
            .iter()
            .filter(candidate)
            .filter(|p| slot.held_by(p, panes))
            .collect();
        match holders.as_slice() {
            [] => {}
            [successor] if slot.same_window(successor, panes, request.created_at) => {
                return SenderWhereabouts::Successor(Box::new((*successor).clone()));
            }
            _ => return SenderWhereabouts::Gone,
        }
    }
    SenderWhereabouts::Gone
}

/// The slots `request`'s sender can be followed by, one per name it had.
fn named_slots(request: &CollaborationRequest) -> Vec<RecipientSlot> {
    let Some(slot) = request
        .sender_follow
        .as_ref()
        .and_then(|follow| follow.slot.as_ref())
    else {
        return Vec::new();
    };
    let by = |role: Option<String>, alias: Option<String>| RecipientSlot {
        role,
        alias,
        ..slot.clone()
    };
    [
        slot.alias.clone().map(|alias| by(None, Some(alias))),
        slot.role.clone().map(|role| by(Some(role), None)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Whether any session holds one of the names `request`'s sender had, even
/// when several do and [`sender_whereabouts`] names no successor. Without a
/// pane list that cannot be ruled out.
pub(super) fn slot_may_be_held(
    request: &CollaborationRequest,
    participants: &[Participant],
    panes: &[PaneInfo],
) -> bool {
    let names = named_slots(request);
    !names.is_empty()
        && (panes.is_empty()
            || names.iter().any(|name| {
                participants
                    .iter()
                    .any(|p| !p.same_session(&request.from) && name.held_by(p, panes))
            }))
}

/// Whether a session holds one of the names `request`'s sender had in a
/// window not established to be the sender's.
pub(super) fn held_by_a_stranger(
    request: &CollaborationRequest,
    participants: &[Participant],
    panes: &[PaneInfo],
) -> bool {
    named_slots(request).iter().any(|name| {
        participants.iter().any(|p| {
            !p.same_session(&request.from)
                && !p.same_session(&request.to)
                && name.held_by(p, panes)
                && !name.same_window(p, panes, request.created_at)
        })
    })
}

/// The text of a gone-sender item about `parent`'s reply.
pub(super) fn gone_sender_body(parent: &CollaborationRequest) -> String {
    let status = parent.status;
    let withheld = if parent
        .sender_follow
        .as_ref()
        .is_some_and(|follow| follow.window_unconfirmed)
    {
        "\nAnother session has the same name in a window with the same id, but Tend cannot confirm \
         that it is the sender's window (the terminal server restarted since, or does not say \
         when it started), so the reply was not given to it."
    } else {
        ""
    };
    format!(
        "The reply to request {id} ({status:?}) arrived, but its sender session {session} \
         ({label}) is gone and no single session holds its slot, so nobody was told.\n\
         Read the reply with `tend msg list --scope all --request-id {id} --full` and decide whether to hand it to another \
         agent. Answering this item records that you have seen it; it does not move the \
         reply. If the sender's session returns, it is still woken.{withheld}",
        id = parent.id,
        session = parent.from.agent_session_id,
        label = parent.from.label(),
    )
}

/// [`gone_sender_body`] about `lead`, naming the other replies its item
/// covers.
pub(super) fn gone_sender_item_body(lead: &CollaborationRequest, covers: &[String]) -> String {
    let others: Vec<_> = covers
        .iter()
        .filter(|id| **id != lead.id)
        .cloned()
        .collect();
    gone_sender_body(lead)
        + &super::system_asks::covers_note(super::system_asks::SystemAskKind::ReplyWake, &others)
}

pub(super) fn gone_sender_action(
    parent: &CollaborationRequest,
    id: String,
    now: OffsetDateTime,
) -> CollaborationRequest {
    let mut action = parent.clone();
    action.id = id;
    action.late_replies.clear();
    action.retirement = None;
    action.task_contract = None;
    action.attempt = None;
    action.supersedes_request_id = None;
    action.superseded_by = None;
    action.dispatch_id = None;
    action.source_node_id = None;
    action.delegation_parent = None;
    action.interruption = None;
    action.turn_offer = None;
    action.sender_follow = None;
    action.decision = None;
    action.from = Participant::console(parent.from.room.clone());
    action.from.console = false;
    action.from.agent_kind = AgentKind::Task;
    action.from.agent_session_id = "tend:reply-wake".into();
    action.from.pane = "tend-reply-wake".into();
    action.from.alias = Some("Tend reply wake".into());
    action.to = Participant::console(parent.from.room.clone());
    action.initiator = None;
    action.provenance = None;
    action.protected_review = None;
    action.parent_request_id = Some(parent.id.clone());
    action.kind = RequestKind::Question;
    action.work_mode = WorkMode::ReadOnly;
    action.human_action = Some(HumanAction::Information);
    // Not an FYI: tendd folds and closes it by its gone sender
    // (`subject_check.rs`), which an FYI is exempt from.
    action.fyi = false;
    action.seen = None;
    action.body = gone_sender_body(parent);
    action.subject_check = None;
    action.subject_bindings.clear();
    action.closure = None;
    action.system_ask = Some(super::system_asks::SystemAskState {
        subject_session: parent.from.agent_session_id.clone(),
        // About an assignment sent to an external participant: an external
        // row itself.
        external: super::involves_external(parent),
        ..super::system_asks::SystemAskState::default()
    });
    action.status = RequestStatus::Queued;
    action.created_at = now;
    action.claimed_at = None;
    action.notified_at = None;
    action.wake_prompt_observed_at = None;
    action.reply_notified_at = None;
    action.reply_read_at = None;
    // Nobody is woken for the answer: it is read off this item.
    action.reply_wake = Some(super::ReplyWake::Released {
        reason: super::ReplyWakeRelease::Withdrawn,
        at: now,
    });
    action.wake_delivery = None;
    action.reply = None;
    action.updates.clear();
    action
}

impl CollaborationStore {
    /// Move an owed reply's sender from the vanished `old` session to its
    /// slot's successor. Refused unless the reply wake is still owed and
    /// `old` is still the recorded sender.
    pub async fn rebind_sender(
        &self,
        request_id: &str,
        old: &Participant,
        new: Participant,
    ) -> Result<Option<CollaborationRequest>, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let mut staged = self.stage_request_rows(&[request_id]).await;
        let Some(request) = staged.get_mut(request_id) else {
            return Ok(None);
        };
        if !request.reply_wake_owed() || !request.from.same_session(old) || new.console {
            return Ok(None);
        }
        let previous = std::mem::replace(&mut request.from, new);
        request
            .sender_follow
            .get_or_insert_with(SenderFollowState::default)
            .rebound_from
            .push(previous.agent_session_id);
        let rebound = request.clone();
        self.commit_request_rows(std::slice::from_ref(&rebound))
            .await?;
        self.publish_change();
        Ok(Some(rebound))
    }

    /// Open one human item for an owed reply whose sender is gone with no
    /// successor, once [`SENDER_GONE_GRACE`] has passed since the reply.
    /// Idempotent: the item's id is kept on the request.
    pub async fn report_gone_sender(
        &self,
        request_id: &str,
    ) -> Result<Option<CollaborationRequest>, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let now = OffsetDateTime::now_utc();
        let mut staged = self.stage_request_rows(&[request_id]).await;
        let Some(parent) = staged.get_mut(request_id) else {
            return Ok(None);
        };
        let replied_at = parent.reply.as_ref().map(|reply| reply.at);
        // A reply already older than the stale week when its sender is first
        // found gone would only open an item the next cleanup closes as
        // stale: on 2026-11-12 an upgrade opened one for every such reply on
        // three hosts at once, about replies up to 73 days old. If the sender
        // comes back it is still woken; nobody is asked about it.
        if replied_at.is_some_and(|at| now - at >= super::system_asks::SYSTEM_ASK_STALE_AFTER) {
            return Ok(None);
        }
        // A question closed because its asker is gone has no answer to hand on.
        if parent.closure.is_some()
            || !parent.reply_wake_owed()
            || replied_at.is_none_or(|at| now - at < SENDER_GONE_GRACE)
            || parent
                .sender_follow
                .as_ref()
                .is_some_and(|follow| follow.gone_action_request_id.is_some())
        {
            return Ok(None);
        }
        if self.withheld_from_window(parent) {
            parent
                .sender_follow
                .get_or_insert_with(SenderFollowState::default)
                .window_unconfirmed = true;
        }
        // An open item about the same gone sender, in the same room, takes
        // this reply too instead of a second item.
        let subject = parent.from.agent_session_id.clone();
        let external = super::involves_external(parent);
        let existing = {
            let requests = self.requests.read().await;
            requests
                .values()
                .filter(|r| r.needs_human_response())
                .filter(|r| {
                    super::system_asks::system_ask_kind(r)
                        == Some(super::system_asks::SystemAskKind::ReplyWake)
                })
                .filter(|r| r.to.room == parent.from.room)
                // Grouped by who may see it: an external reply never joins
                // (or turns external) an ordinary item, nor the reverse.
                .filter(|r| r.system_ask.as_ref().is_some_and(|state| state.external) == external)
                .find(|r| {
                    r.system_ask
                        .as_ref()
                        .is_some_and(|state| state.subject_session == subject)
                })
                .cloned()
        };
        let action = if let Some(mut existing) = existing {
            let state = existing.system_ask.get_or_insert_with(Default::default);
            if !state.covers.iter().any(|id| id == request_id) {
                state.covers.push(request_id.to_owned());
            }

            let covers = state.covers.clone();
            let own = {
                let requests = self.requests.read().await;
                existing
                    .parent_request_id
                    .as_deref()
                    .and_then(|id| requests.get(id).cloned())
            };
            let own = own.filter(|own| {
                super::system_asks::still_waiting(
                    super::system_asks::SystemAskKind::ReplyWake,
                    own,
                    &existing.id,
                )
            });
            existing.body = gone_sender_item_body(own.as_ref().unwrap_or(parent), &covers);
            existing
        } else {
            gone_sender_action(
                parent,
                super::request_id_for(now, super::involves_external(parent)),
                now,
            )
        };
        parent
            .sender_follow
            .get_or_insert_with(SenderFollowState::default)
            .gone_action_request_id = Some(action.id.clone());
        let rows = [parent.clone(), action.clone()];
        self.commit_request_rows(&rows).await?;
        self.publish_change();
        tracing::info!(
            request_id,
            action_request_id = action.id,
            "reply arrived for a sender that is gone; opened a human item",
        );
        Ok(Some(action))
    }

    /// Withdraw unanswered gone-sender items whose reply has since been read
    /// or delivered (the sender came back, or someone read it). An item
    /// covering several replies goes once all of them are; it keeps the
    /// record of why.
    pub async fn retire_gone_sender_items(&self) -> Result<(), CollaborationError> {
        use super::system_asks::{
            still_waiting, SystemAskCloseReason, SystemAskCloser, SystemAskClosure, SystemAskKind,
        };
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let now = OffsetDateTime::now_utc();
        let rows: Vec<_> = {
            let requests = self.requests.read().await;
            requests
                .values()
                .filter(|action| {
                    action.status == RequestStatus::Queued
                        && action.reply.is_none()
                        && super::system_asks::system_ask_kind(action)
                            == Some(SystemAskKind::ReplyWake)
                })
                .filter_map(|action| {
                    let mut linked: Vec<&str> =
                        action.parent_request_id.as_deref().into_iter().collect();
                    if let Some(state) = &action.system_ask {
                        linked.extend(state.covers.iter().map(String::as_str));
                    }
                    let parents: Vec<_> =
                        linked.iter().filter_map(|id| requests.get(*id)).collect();
                    // Missing originals are `system_asks::settle`'s to judge.
                    if parents.is_empty()
                        || parents.iter().any(|parent| {
                            still_waiting(SystemAskKind::ReplyWake, parent, &action.id)
                        })
                    {
                        return None;
                    }
                    // An unmanaged item is withdrawn only through the
                    // original that still names it, as before.
                    if action.system_ask.is_none()
                        && !parents.iter().any(|parent| {
                            parent
                                .sender_follow
                                .as_ref()
                                .and_then(|follow| follow.gone_action_request_id.as_deref())
                                == Some(action.id.as_str())
                        })
                    {
                        return None;
                    }
                    let mut retired = action.clone();
                    retired.status = RequestStatus::Cancelled;
                    if let Some(state) = retired.system_ask.as_mut() {
                        state.closed = Some(SystemAskClosure {
                            reason: SystemAskCloseReason::ParentClosed,
                            at: now,
                            by: SystemAskCloser::Daemon,
                            into: None,
                            subject_gone: None,
                        });
                    }
                    Some(retired)
                })
                .collect()
        };
        if !rows.is_empty() {
            self.commit_request_rows(&rows).await?;
            self.publish_change();
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "dashboard"))]
impl CollaborationStore {
    /// tendd's own item for a gone sender's reply to an assignment sent to an
    /// external participant, as [`Self::report_gone_sender`] opens it (route
    /// tests outside this module). `sender` asked; returns the item's id.
    pub(crate) async fn external_gone_sender_item_for_test(&self, sender: &Participant) -> String {
        let mut reviewer = sender.clone();
        reviewer.agent_session_id = "test-reviewer".into();
        reviewer.pane = "%99".into();
        reviewer.alias = None;
        reviewer.launch_purpose = super::LaunchPurpose::Worker;
        let id = self
            .create(
                sender.clone(),
                reviewer.clone(),
                super::NewRequest {
                    body: "review".into(),
                    ..super::NewRequest::default()
                },
            )
            .await
            .unwrap()
            .id;
        self.claim_by_id(&reviewer, &id).await.unwrap();
        self.reply(
            &reviewer,
            &id,
            RequestStatus::Completed,
            "lgtm".into(),
            vec![],
        )
        .await
        .unwrap();
        let mut row = self.requests.read().await[&id].clone();
        row.reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
        // As an assignment sent to an external participant.
        row.to = Participant::external("dots", "eng-1");
        self.commit_request_rows(&[row]).await.unwrap();
        self.report_gone_sender(&id).await.unwrap().unwrap().id
    }
}

#[cfg(test)]
mod tests {
    use super::super::undelivered;
    use super::*;
    use crate::collaboration::{CollaborationOptions, NewRequest};
    use std::sync::Arc;

    fn participant(session: &str, pane: &str, alias: Option<&str>) -> Participant {
        serde_json::from_value(serde_json::json!({
            "agent_kind":"claude_code", "agent_session_id":session, "pane":pane,
            "socket":"default", "alias": alias,
            "room":{"host":"tmux","socket":"default","window_id":"@1"}, "state":"idle"
        }))
        .unwrap()
    }

    fn worker(session: &str, pane: &str) -> Participant {
        let mut worker = participant(session, pane, Some("codex"));
        worker.launch_purpose = super::super::LaunchPurpose::Worker;
        worker
    }

    /// The panes of `holders`, on a server that started at `started`.
    fn panes_since(holders: &[Participant], started: Option<i64>) -> Vec<PaneInfo> {
        holders
            .iter()
            .map(|holder| PaneInfo {
                workspace_id: None,
                work_id: None,
                server_started_at: started,
                ..work_pane(&holder.pane, &holder.room.window_id)
            })
            .collect()
    }

    async fn replied(store: &Arc<CollaborationStore>, sender: &Participant) -> String {
        let reviewer = worker("reviewer", "%9");
        let id = store
            .create(
                sender.clone(),
                reviewer.clone(),
                NewRequest {
                    body: "review".into(),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap()
            .id;
        store.claim_by_id(&reviewer, &id).await.unwrap();
        store
            .reply(
                &reviewer,
                &id,
                RequestStatus::Completed,
                "lgtm".into(),
                vec![],
            )
            .await
            .unwrap();
        id
    }

    async fn row(store: &CollaborationStore, id: &str) -> CollaborationRequest {
        store.requests.read().await[id].clone()
    }

    /// An item whose own question was closed goes on for the other reply it
    /// covers, and sends the person to that one.
    #[tokio::test]
    async fn an_item_points_at_a_reply_that_still_waits() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", Some("lead"));
        let closed = replied(&store, &lead).await;
        let open = replied(&store, &lead).await;
        let later = replied(&store, &lead).await;
        for id in [&closed, &open, &later] {
            let mut requests = store.requests.write().await;
            requests.get_mut(id).unwrap().reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
        }
        let item = store.report_gone_sender(&closed).await.unwrap().unwrap().id;
        store.report_gone_sender(&open).await.unwrap().unwrap();
        let read = |id: &str| format!("--request-id {id} ");
        assert!(row(&store, &item).await.body.contains(&read(&closed)));

        store
            .requests
            .write()
            .await
            .get_mut(&closed)
            .unwrap()
            .closure = Some(super::super::subject_check::QuestionClosure {
            reason: super::super::subject_check::ClosureReason::SubjectGone,
            cause: super::super::subject_check::GoneCause::Ended,
            episode: String::new(),
            by: "person".into(),
            surface: "cli".into(),
            actor: None,
            at: OffsetDateTime::now_utc(),
            gone_since: None,
            after: None,
        });
        store.cleanup_system_asks(&[], false).await.unwrap();
        let shown = row(&store, &item).await;
        assert!(shown.needs_human_response());
        assert!(shown.body.contains(&read(&open)), "{}", shown.body);
        assert!(!shown.body.contains(&closed), "{}", shown.body);
        assert!(!shown.body.contains("also covers"), "{}", shown.body);

        // One that joins now does not bring the closed one back.
        let joined = store.report_gone_sender(&later).await.unwrap().unwrap();
        assert_eq!(joined.id, item);
        assert!(!joined.body.contains(&closed), "{}", joined.body);
        assert!(joined.body.contains(&open) && joined.body.contains(&later));
    }

    #[tokio::test]
    async fn a_reply_follows_its_sender_to_the_successor_in_its_slot() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", Some("lead"));
        let id = replied(&store, &lead).await;
        let request = row(&store, &id).await;
        assert_eq!(
            request
                .sender_follow
                .as_ref()
                .and_then(|f| f.slot.as_ref())
                .and_then(|s| s.alias.as_deref()),
            Some("lead")
        );
        // The stall: the sender's session was replaced (e.g. /clear) before
        // the reply came back. Its successor holds the same alias.
        let successor = participant("lead-2", "%1", Some("lead"));
        let scan = [successor.clone(), worker("reviewer", "%9")];
        assert_eq!(
            sender_whereabouts(&request, &scan, &[], &panes_since(&scan, Some(1))),
            SenderWhereabouts::Successor(Box::new(successor.clone()))
        );
        let rebound = store
            .rebind_sender(&id, &lead, successor.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(rebound.from.same_session(&successor));
        assert_eq!(
            rebound.sender_follow.unwrap().rebound_from,
            vec!["lead-1".to_string()]
        );
        // The successor is now owed the wake and may read the reply.
        let batch = store
            .reserve_reply_wakes(&successor)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch.requests[0].id, id);
        assert!(store.get_for(&successor, &id).await.is_ok());
        // A second rebind from the old session is refused.
        assert!(store
            .rebind_sender(&id, &lead, participant("x", "%3", None))
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_present_sender_stays_and_ambiguous_or_unnamed_slots_are_gone() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", Some("lead"));
        let id = replied(&store, &lead).await;
        let request = row(&store, &id).await;
        // Still in the scan (perhaps busy): not ours to move.
        assert_eq!(
            sender_whereabouts(&request, std::slice::from_ref(&lead), &[], &[]),
            SenderWhereabouts::Present
        );
        // Two holders of the alias: no choice is made.
        let scan = [
            participant("a", "%2", Some("lead")),
            participant("b", "%3", Some("lead")),
        ];
        assert_eq!(
            sender_whereabouts(&request, &scan, &[], &[]),
            SenderWhereabouts::Gone
        );
        // No alias or role to follow.
        let anonymous = participant("anon", "%4", None);
        let id = replied(&store, &anonymous).await;
        let request = row(&store, &id).await;
        assert!(request.sender_follow.is_none());
        assert_eq!(
            sender_whereabouts(&request, &[participant("z", "%5", None)], &[], &[]),
            SenderWhereabouts::Gone
        );
        // A new session that merely reuses the sender's pane inherits nothing.
        let in_place = participant("anon-2", "%4", None);
        assert_eq!(
            sender_whereabouts(&request, std::slice::from_ref(&in_place), &[], &[]),
            SenderWhereabouts::Gone
        );
        // A role-only successor is followed when the alias is not held.
        let mut lead = participant("lead-9", "%6", Some("old-alias"));
        lead.roles = vec!["implementer".into()];
        let id = replied(&store, &lead).await;
        let request = row(&store, &id).await;
        let mut successor = participant("lead-10", "%6", None);
        successor.roles = vec!["implementer".into()];
        assert_eq!(
            sender_whereabouts(
                &request,
                std::slice::from_ref(&successor),
                &[],
                &panes_since(std::slice::from_ref(&successor), Some(1))
            ),
            SenderWhereabouts::Successor(Box::new(successor))
        );
    }

    /// Observed on 2026-12-27: requests of November were rebound to a
    /// session started that day, whose window had their sender's window id
    /// and minted alias after a tmux server restart.
    #[tokio::test]
    async fn a_reply_stays_when_the_window_is_not_the_senders() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", Some("codex"));
        let id = replied(&store, &lead).await;
        let request = row(&store, &id).await;
        let made = request.created_at.unix_timestamp();
        let scan = [participant("stranger", "%1", Some("codex"))];
        // Started later, in the same second, or at a time it does not say.
        for started in [Some(made + 60), Some(made), None] {
            let panes = panes_since(&scan, started);
            assert_eq!(
                sender_whereabouts(&request, &scan, &[], &panes),
                SenderWhereabouts::Gone,
                "{started:?}"
            );
            assert_eq!(
                undelivered::reply_reason(&request, &scan, &panes),
                undelivered::Reason::WindowUnconfirmed
            );
        }
        assert_eq!(
            undelivered::reply_reason(&request, &[], &[]),
            undelivered::Reason::SessionGone
        );

        // The reason is read with the request; the row itself is untouched.
        store.note_undelivered(vec![(
            id.clone(),
            undelivered::Part::Reply,
            undelivered::Reason::WindowUnconfirmed,
        )]);
        let mut read = store
            .peek_for(&worker("reviewer", "%9"), &id)
            .await
            .unwrap();
        store.observe_undelivered(&mut read);
        let note = read.execution_observation.unwrap().undelivered.unwrap();
        assert_eq!(note.reason, undelivered::Reason::WindowUnconfirmed);
        assert_eq!(row(&store, &id).await, request);

        // The person's item says why too.
        {
            let mut requests = store.requests.write().await;
            requests.get_mut(&id).unwrap().reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
        }
        let item = store.report_gone_sender(&id).await.unwrap().unwrap();
        assert!(item.body.contains("the same id"), "{}", item.body);
        // Read by the returned sender: nothing is left to explain.
        let mut read = store.get_for(&lead, &id).await.unwrap();
        store.observe_undelivered(&mut read);
        assert!(read.execution_observation.is_none());
    }

    /// A launch still pending in the sender's window is not its successor:
    /// its id names the pane, not a session.
    #[tokio::test]
    async fn a_pending_launch_does_not_take_over_a_reply() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", Some("codex"));
        let id = replied(&store, &lead).await;
        let request = row(&store, &id).await;
        let pending = [participant("pending-pane:default:%1", "%1", Some("codex"))];
        assert_eq!(
            sender_whereabouts(&request, &pending, &[], &panes_since(&pending, Some(1))),
            SenderWhereabouts::Gone
        );
    }

    /// On 2026-11-12 an upgrade opened a reply-wake item for every owed
    /// reply whose sender was gone, on three hosts in the same minute, about
    /// replies 25 to 73 days old. A reply already past the stale week opens
    /// nothing; the wake stays owed for a sender that comes back.
    #[tokio::test]
    async fn a_reply_already_a_week_old_opens_no_item() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", None);
        let id = replied(&store, &lead).await;
        {
            let mut requests = store.requests.write().await;
            let reply = requests.get_mut(&id).unwrap().reply.as_mut().unwrap();
            reply.at -= super::super::system_asks::SYSTEM_ASK_STALE_AFTER;
        }
        assert!(store.report_gone_sender(&id).await.unwrap().is_none());
        assert!(store.pending_human_notifications().await.is_empty());
        assert!(
            row(&store, &id).await.reply_wake_owed(),
            "a returning sender is still woken"
        );
    }

    #[tokio::test]
    async fn a_gone_sender_opens_one_human_item_after_the_grace_and_it_retires() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", None);
        let id = replied(&store, &lead).await;
        assert!(
            store.report_gone_sender(&id).await.unwrap().is_none(),
            "within the grace"
        );
        {
            let mut requests = store.requests.write().await;
            let reply = requests.get_mut(&id).unwrap().reply.as_mut().unwrap();
            reply.at -= SENDER_GONE_GRACE;
        }
        let action = store.report_gone_sender(&id).await.unwrap().unwrap();
        assert!(action.needs_human_response());
        assert_eq!(action.parent_request_id.as_deref(), Some(id.as_str()));
        assert!(action.body.contains(&format!(
            "tend msg list --scope all --request-id {id} --full"
        )));
        assert_eq!(store.pending_human_notifications().await.len(), 1);
        assert!(
            store.report_gone_sender(&id).await.unwrap().is_none(),
            "only one item"
        );
        assert!(
            row(&store, &id).await.reply_wake_owed(),
            "the wake stays owed for a returning session"
        );
        // Someone reads the reply: the unanswered item is withdrawn.
        store
            .requests
            .write()
            .await
            .get_mut(&id)
            .unwrap()
            .mark_reply_read(OffsetDateTime::now_utc());
        store.retire_gone_sender_items().await.unwrap();
        assert_eq!(
            row(&store, &action.id).await.status,
            RequestStatus::Cancelled
        );
        assert!(store.pending_human_notifications().await.is_empty());
    }

    fn work_pane(id: &str, window: &str) -> PaneInfo {
        PaneInfo {
            dead: None,
            server_started_at: None,
            session_group: None,
            agent_program: None,
            worker_launch_id: None,
            worker_input_readiness: None,
            agent_role: None,
            agent_alias: None,
            workspace_id: Some("webapp".into()),
            work_id: Some("ENG-1".into()),
            pane_id: id.into(),
            session_id: "$1".into(),
            session: "webapp".into(),
            window_id: window.into(),
            window_name: "ENG-1".into(),
            window_index: "0".into(),
            pane_index: "0".into(),
            tty: String::new(),
            current_command: "claude".into(),
            title: String::new(),
            current_path: "/repo".into(),
            pane_pid: 0,
            socket: Some("default".into()),
        }
    }

    #[tokio::test]
    async fn replies_for_one_gone_sender_share_one_item_until_all_are_seen() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", None);
        let first = replied(&store, &lead).await;
        let second = replied(&store, &lead).await;
        for id in [&first, &second] {
            let mut requests = store.requests.write().await;
            requests.get_mut(id).unwrap().reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
        }
        let action = store.report_gone_sender(&first).await.unwrap().unwrap();
        let joined = store.report_gone_sender(&second).await.unwrap().unwrap();
        assert_eq!(joined.id, action.id, "the second reply joins the open item");
        assert_eq!(store.pending_human_notifications().await.len(), 1);
        let item = row(&store, &action.id).await;
        assert_eq!(
            item.system_ask.as_ref().unwrap().covers,
            vec![second.clone()]
        );
        assert!(item.body.contains(&second), "{}", item.body);
        // One reply read: the other still needs telling.
        store
            .requests
            .write()
            .await
            .get_mut(&first)
            .unwrap()
            .mark_reply_read(OffsetDateTime::now_utc());
        store.retire_gone_sender_items().await.unwrap();
        assert!(row(&store, &action.id).await.needs_human_response());
        store
            .requests
            .write()
            .await
            .get_mut(&second)
            .unwrap()
            .mark_reply_read(OffsetDateTime::now_utc());
        store.retire_gone_sender_items().await.unwrap();
        let retired = row(&store, &action.id).await;
        assert_eq!(retired.status, RequestStatus::Cancelled);
        assert_eq!(
            retired.system_ask.unwrap().closed.unwrap().reason,
            super::super::system_asks::SystemAskCloseReason::ParentClosed
        );
    }

    #[tokio::test]
    async fn a_reply_that_joined_an_old_item_gets_its_own_full_grace() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", None);
        let old = replied(&store, &lead).await;
        {
            let mut requests = store.requests.write().await;
            requests.get_mut(&old).unwrap().reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
        }
        // Opened when the reply was fresh; a month has passed since.
        let action = store.report_gone_sender(&old).await.unwrap().unwrap();
        {
            let mut requests = store.requests.write().await;
            requests.get_mut(&old).unwrap().reply.as_mut().unwrap().at -= time::Duration::days(30);
            requests.get_mut(&action.id).unwrap().created_at -= time::Duration::days(30);
        }
        let fresh = replied(&store, &lead).await;
        {
            let mut requests = store.requests.write().await;
            requests.get_mut(&fresh).unwrap().reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
        }
        assert_eq!(
            store.report_gone_sender(&fresh).await.unwrap().unwrap().id,
            action.id
        );
        // The old reply is read; the fresh one still needs telling.
        store
            .requests
            .write()
            .await
            .get_mut(&old)
            .unwrap()
            .mark_reply_read(OffsetDateTime::now_utc());
        let cleanup = store.cleanup_system_asks(&[], true).await.unwrap();
        assert!(cleanup.closed.is_empty(), "{cleanup:?}");
        {
            let mut requests = store.requests.write().await;
            requests.get_mut(&fresh).unwrap().reply.as_mut().unwrap().at -= time::Duration::days(8);
        }
        let cleanup = store.cleanup_system_asks(&[], true).await.unwrap();
        assert_eq!(cleanup.closed.len(), 1, "{cleanup:?}");
    }

    /// tend's own item about a sender established gone closes in the full
    /// pass, recorded as stale with how it went, unless the person kept it
    /// or the sender is back; it does not come back.
    #[tokio::test]
    async fn a_folded_gone_sender_item_closes_unless_kept() {
        use super::super::subject_check::GoneCause;
        use super::super::system_asks::{SystemAskCloseReason, SystemAskCloser};
        use crate::subject_evidence::{FactKind, SubjectFact};
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", None);
        let id = replied(&store, &lead).await;
        {
            let mut requests = store.requests.write().await;
            requests.get_mut(&id).unwrap().reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
        }
        let action = store.report_gone_sender(&id).await.unwrap().unwrap();
        store
            .record_subject_facts(vec![SubjectFact::new(
                FactKind::Ended,
                "lead-1",
                Some("%1"),
                None,
                None,
                OffsetDateTime::now_utc(),
            )])
            .unwrap();
        let registry = crate::state::Store::default();
        // A scan that read every process and found nothing unnamed.
        registry
            .subject_observations()
            .set_scan(crate::subject_evidence::PaneScan {
                at: OffsetDateTime::now_utc(),
                hosts: Vec::new(),
                processes_read: true,
                outside: Vec::new(),
                outside_resumed: Vec::new(),
            });
        // Listed, not folded: stays.
        let cleanup = store
            .cleanup_system_asks_checked(&registry, true)
            .await
            .unwrap();
        assert!(cleanup.closed.is_empty(), "{cleanup:?}");
        let episode = store.fold_for_test(&action.id, GoneCause::Ended).await;
        let cleanup = store
            .cleanup_system_asks_checked(&registry, true)
            .await
            .unwrap();
        assert_eq!(cleanup.closed.len(), 1, "{cleanup:?}");
        assert_eq!(cleanup.closed[0].reason, SystemAskCloseReason::Stale);
        assert_eq!(cleanup.closed[0].subject_gone, Some(GoneCause::Ended));
        // The plain pass, without the subject check, leaves it.
        let plain = store.cleanup_system_asks(&[], true).await.unwrap();
        assert!(plain.closed.is_empty(), "{plain:?}");
        // Kept: the person's call wins.
        store.keep_unanswerable(&action.id, &episode).await.unwrap();
        let cleanup = store
            .cleanup_system_asks_checked(&registry, true)
            .await
            .unwrap();
        assert!(cleanup.closed.is_empty(), "{cleanup:?}");
        // Not kept: the hourly pass closes it, and it stays closed.
        {
            let mut requests = store.requests.write().await;
            let check = requests
                .get_mut(&action.id)
                .unwrap()
                .subject_check
                .as_mut()
                .unwrap();
            check.kept_episode = None;
        }
        let swept = store.sweep_system_asks_checked(&registry).await.unwrap();
        assert_eq!(swept.closed.len(), 1, "{swept:?}");
        let closed = row(&store, &action.id).await;
        assert_eq!(closed.status, RequestStatus::Cancelled);
        let closure = closed.system_ask.unwrap().closed.unwrap();
        assert_eq!(closure.reason, SystemAskCloseReason::Stale);
        assert_eq!(closure.subject_gone, Some(GoneCause::Ended));
        assert_eq!(closure.by, SystemAskCloser::Daemon);
        assert!(store.report_gone_sender(&id).await.unwrap().is_none());
        store.retire_gone_sender_items().await.unwrap();
        assert_eq!(
            row(&store, &action.id).await.status,
            RequestStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn answering_the_gone_sender_item_owes_no_further_wake() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", None);
        let id = replied(&store, &lead).await;
        {
            let mut requests = store.requests.write().await;
            let reply = requests.get_mut(&id).unwrap().reply.as_mut().unwrap();
            reply.at -= SENDER_GONE_GRACE;
        }
        let action = store.report_gone_sender(&id).await.unwrap().unwrap();
        store
            .reply(
                &action.to,
                &action.id,
                RequestStatus::Completed,
                "seen".into(),
                vec![],
            )
            .await
            .unwrap();
        let answered = row(&store, &action.id).await;
        assert!(
            !answered.reply_wake_owed(),
            "the item's answer is read off the item, not woken to a service"
        );
        assert_eq!(
            sender_whereabouts(&answered, &[], &[], &[]),
            SenderWhereabouts::Present,
            "a daemon service is never followed"
        );
    }

    #[tokio::test]
    async fn an_ambiguous_alias_never_falls_back_to_a_role_holder() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let mut lead = participant("lead-1", "%1", Some("lead"));
        lead.roles = vec!["implementer".into()];
        let id = replied(&store, &lead).await;
        let request = row(&store, &id).await;
        let a = participant("a", "%2", Some("lead"));
        let mut b = participant("b", "%3", Some("lead"));
        b.roles = vec!["implementer".into()];
        assert_eq!(
            sender_whereabouts(&request, &[a, b], &[], &[]),
            SenderWhereabouts::Gone
        );
    }

    #[tokio::test]
    async fn a_sender_in_durable_work_is_followed_into_a_recreated_window() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let lead = participant("lead-1", "%1", Some("lead"));
        let reviewer = worker("reviewer", "%9");
        let id = store
            .create_with_sender_work(
                lead.clone(),
                reviewer.clone(),
                NewRequest {
                    body: "review".into(),
                    ..NewRequest::default()
                },
                None,
                Some(("webapp".into(), "ENG-1".into())),
            )
            .await
            .unwrap()
            .id;
        store.claim_by_id(&reviewer, &id).await.unwrap();
        store
            .reply(
                &reviewer,
                &id,
                RequestStatus::Completed,
                "ok".into(),
                vec![],
            )
            .await
            .unwrap();
        let request = row(&store, &id).await;
        // The Work's window was recreated: a new window id, same Work.
        let mut successor = participant("lead-2", "%4", Some("lead"));
        successor.room.window_id = "@7".into();
        let panes = [work_pane("%4", "@7")];
        assert_eq!(
            sender_whereabouts(&request, std::slice::from_ref(&successor), &[], &panes),
            SenderWhereabouts::Successor(Box::new(successor))
        );
    }

    /// A gone sender's item about an assignment sent to an external
    /// participant is an external row of its own: hidden from devices and
    /// from anyone but the operator, never merged with (or turning) the
    /// ordinary item about the same sender, and marked on load for an item
    /// written before it carried that.
    #[tokio::test]
    async fn a_gone_senders_item_about_an_external_assignment_is_external() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone.sqlite3");
        let store = CollaborationStore::load(CollaborationOptions {
            path: Some(path.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
        let lead = participant("lead-1", "%1", None);
        let ordinary = replied(&store, &lead).await;
        let outside = replied(&store, &lead).await;
        let gone = |id: &str, external: bool| {
            let store = Arc::clone(&store);
            let id = id.to_owned();
            async move {
                let mut row = row(&store, &id).await;
                row.reply.as_mut().unwrap().at -= SENDER_GONE_GRACE;
                if external {
                    // As an assignment sent to an external participant.
                    row.to = Participant::external("dots", "eng-1");
                }
                store.commit_request_rows(&[row]).await.unwrap();
            }
        };
        gone(&ordinary, false).await;
        gone(&outside, true).await;
        assert!(super::super::involves_external(
            &row(&store, &outside).await
        ));
        let item = store.report_gone_sender(&ordinary).await.unwrap().unwrap();
        assert!(!super::super::involves_external(&item));
        assert!(!super::super::hidden_from_devices(&item));
        // The external reply gets its own item; the ordinary one stays
        // ordinary and visible.
        let separate = store.report_gone_sender(&outside).await.unwrap().unwrap();
        assert_ne!(separate.id, item.id);
        let ordinary_item = row(&store, &item.id).await;
        assert!(!ordinary_item.system_ask.as_ref().unwrap().external);
        assert!(!super::super::hidden_from_devices(&ordinary_item));
        assert!(ordinary_item.system_ask.as_ref().unwrap().covers.is_empty());
        let item = row(&store, &separate.id).await;
        assert!(item.system_ask.as_ref().unwrap().external);
        assert!(super::super::involves_external(&item));
        assert!(super::super::hidden_from_devices(&item));
        // A settle pass never merges one into the other.
        let lead_agent: crate::Agent = serde_json::from_value(serde_json::json!({
            "kind": "claude_code", "session_id": "lead-1", "pane": "%1", "tmux_socket": "default",
            "state": "idle", "state_entered_at": "2026-01-01T00:00:00Z",
            "started_at": "2026-01-01T00:00:00Z", "last_activity_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        store.sweep_system_asks(&[lead_agent]).await.unwrap();
        for id in [&ordinary_item.id, &item.id] {
            let closed = row(&store, id).await.system_ask.unwrap().closed;
            assert!(
                closed.is_none_or(
                    |c| c.reason != super::super::system_asks::SystemAskCloseReason::Collapsed
                ),
                "{id}"
            );
        }
        let console = Participant::console(lead.room.clone());
        let hidden = store
            .query_for(
                &console,
                super::super::RequestMailbox::All,
                super::super::MailboxScope::All,
                &super::super::CollaborationQuery {
                    hide_external: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(hidden
            .requests
            .iter()
            .all(|r| r.id != item.id && r.id != outside));
        assert_eq!(hidden.total, 2, "the ordinary request and its item");

        // Written before the flag: set on load from what it covers.
        let mut old = item.clone();
        old.system_ask.as_mut().unwrap().external = false;
        store.commit_request_rows(&[old]).await.unwrap();
        drop(store);
        let reloaded = CollaborationStore::load(CollaborationOptions {
            path: Some(path),
            ..Default::default()
        })
        .await
        .unwrap();
        let item = row(&reloaded, &item.id).await;
        assert!(item.system_ask.as_ref().unwrap().external);
        assert!(super::super::hidden_from_devices(&item));
    }
}
