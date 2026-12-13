use super::{
    evaluate, ClosureReason, CollaborationError, CollaborationReply, CollaborationRequest,
    CollaborationStore, Purpose, QuestionClosure, RequestStatus, SubjectInputs, Verdict,
    DISMISSED_BODY,
};
use crate::collaboration::{fyi, older, system_asks, HumanAction};
use time::OffsetDateTime;

const OLDER_EPISODE: &str = "dismissed-older";

fn exclusion(request: &CollaborationRequest, now: OffsetDateTime) -> Option<&'static str> {
    if !request.needs_human_response() {
        return Some("no longer open");
    }
    // Decided only by the owner on the dashboard: a dismissal would reach
    // the external participant as a decline.
    if crate::collaboration::is_owner_only_external(request) {
        return Some("an external participant's card is decided on the dashboard");
    }
    if request.waiting_outside(now) {
        return Some("the person is handling this outside Tend");
    }
    if system_asks::system_ask_kind(request).is_some() || request.interruption.is_some() {
        return Some("requires its own decision");
    }
    if request
        .decision
        .as_ref()
        .is_some_and(|decision| decision.deadline.is_some())
    {
        return Some("has a deadline");
    }
    let updated = request
        .updates
        .last()
        .map_or(request.created_at, |update| update.at);
    if !older::is_old(updated, now) {
        return Some("no longer Older");
    }
    if request
        .subject_check
        .as_ref()
        .is_some_and(|check| check.kept_episode.is_some())
    {
        return Some("explicitly kept");
    }
    None
}

impl CollaborationStore {
    /// Evaluate and optionally dismiss the specified generations. The mailbox
    /// and the registry hold the same locks as unanswerable closure.
    pub(crate) async fn decision_older(
        &self,
        registry: &crate::state::Store,
        action: older::OnHost,
    ) -> Result<Vec<older::Receipt>, CollaborationError> {
        self.ensure_enabled()?;
        let _transaction = self.transaction_lock.lock().await;
        let snapshot = self.requests.read().await;
        let hold = registry.hold().await;
        let now = OffsetDateTime::now_utc();
        let agents = hold.agents();
        let observations = hold.observations();
        let scan = observations.scan();
        let bindings = observations.bindings();
        let mut facts = self.subject.facts();
        facts.extend(observations.peek_facts());
        let inputs = SubjectInputs {
            agents: &agents,
            scan: scan.as_deref(),
            bindings: &bindings,
        };
        let mut rows = Vec::new();
        let mut receipts = Vec::new();
        for item in &action.items {
            let item = item.clone();
            let Some(request) = snapshot.get(&item.id) else {
                receipts.push(older::Receipt::kept(item, "question is missing"));
                continue;
            };
            let kind = if request.fyi {
                older::Kind::Fyi
            } else if request.human_action == Some(HumanAction::Approval) {
                older::Kind::Approval
            } else {
                older::Kind::Question
            };
            if item.kind != kind {
                receipts.push(older::Receipt::kept(item, "question category changed"));
                continue;
            }
            if request.generation() != item.generation {
                receipts.push(older::Receipt::kept(
                    item,
                    "question changed after it was read",
                ));
                continue;
            }
            let mut receipt = eligible_receipt(item, request);
            if action.confirm
                && ((kind == older::Kind::Fyi && request.seen.is_some())
                    || request
                        .closure
                        .as_ref()
                        .is_some_and(|closure| closure.episode == OLDER_EPISODE))
            {
                receipt.status = older::Status::Removed;
            } else if let Some(reason) = exclusion(request, now) {
                receipt = older::Receipt::kept(receipt.item, reason);
            } else if kind == older::Kind::Fyi {
                if action.confirm {
                    rows.push(mark_seen(request, &action, now));
                    receipt.status = older::Status::Removed;
                }
            } else {
                match evaluate(request, &snapshot, &inputs, &facts, now, Purpose::Close) {
                    Some(Verdict::Gone { causes, .. })
                        if self.unanswerable(request, now).is_none() =>
                    {
                        if let Some(cause) = causes.first().copied().filter(|_| action.confirm) {
                            rows.push(dismiss(request, &action, cause, now));
                            receipt.status = older::Status::Removed;
                        }
                    }
                    Some(Verdict::Alive) => {
                        receipt = older::Receipt::kept(receipt.item, "asker is still live");
                    }
                    _ => {
                        receipt = older::Receipt::kept(
                            receipt.item,
                            "asker is not established gone or question is already folded",
                        );
                    }
                }
            }
            receipts.push(receipt);
        }
        drop(snapshot);
        if !rows.is_empty() {
            self.commit_request_rows(&rows).await?;
            drop(hold);
            self.publish_change();
        }
        Ok(receipts)
    }
}

fn eligible_receipt(item: older::Fence, request: &CollaborationRequest) -> older::Receipt {
    let title = request
        .decision
        .as_ref()
        .and_then(|decision| decision.needed.as_deref())
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(&request.body);
    older::Receipt {
        item,
        status: older::Status::Eligible,
        title: Some(older::preview_title(title)),
        reason: None,
    }
}

fn mark_seen(
    request: &CollaborationRequest,
    action: &older::OnHost,
    now: OffsetDateTime,
) -> CollaborationRequest {
    let mut row = request.clone();
    row.status = RequestStatus::Completed;
    row.seen = Some(fyi::SeenMark {
        at: now,
        by: Some(action.actor.clone()),
        surface: action.surface.clone(),
    });
    row.reply = Some(reply(RequestStatus::Completed, fyi::SEEN_REPLY, now));
    row
}

fn dismiss(
    request: &CollaborationRequest,
    action: &older::OnHost,
    cause: super::GoneCause,
    now: OffsetDateTime,
) -> CollaborationRequest {
    let mut row = request.clone();
    row.status = RequestStatus::Declined;
    row.reply = Some(reply(RequestStatus::Declined, DISMISSED_BODY, now));
    row.closure = Some(QuestionClosure {
        reason: ClosureReason::SubjectGone,
        cause,
        episode: OLDER_EPISODE.into(),
        by: "person".into(),
        surface: action.surface.clone(),
        actor: Some(action.actor.clone()),
        at: now,
        gone_since: None,
        after: None,
    });
    row
}

fn reply(status: RequestStatus, body: &str, at: OffsetDateTime) -> CollaborationReply {
    CollaborationReply {
        status,
        body: body.into(),
        at,
        submission: None,
        operator_approval: None,
        report: None,
        artifacts: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::exclusion;
    use crate::collaboration::{
        CollaborationOptions, CollaborationStore, NewRequest, Participant, RoomId,
        EXTERNAL_OUTBOUND_SESSION,
    };
    use time::{Duration, OffsetDateTime};

    /// Bulk Older never dismisses an external participant's message or the
    /// outbound relay's card: a dismissal is a decline the participant reads.
    #[tokio::test]
    async fn bulk_older_keeps_owner_only_external_cards() {
        let store = CollaborationStore::in_memory(CollaborationOptions::default());
        let console = Participant::console(RoomId {
            host: "web".into(),
            socket: None,
            window_id: "dashboard".into(),
        });
        let message = store
            .external_message(
                &Participant::external("dots", "eng-1"),
                console.clone(),
                "hello",
                ("ws".into(), "w".into()),
                uuid::Uuid::new_v4().to_string(),
                None,
            )
            .await
            .unwrap();
        let mut relay = console.clone();
        relay.console = false;
        relay.agent_session_id = EXTERNAL_OUTBOUND_SESSION.into();
        relay.pane = "tend-external-outbound".into();
        let card = store
            .create(
                relay,
                console,
                NewRequest {
                    body: "Send to external participant @dots".into(),
                    expects_reply: true,
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
        let later = OffsetDateTime::now_utc() + Duration::days(30);
        for request in [message, card] {
            assert_eq!(
                exclusion(&request, later),
                Some("an external participant's card is decided on the dashboard")
            );
        }
    }
}
