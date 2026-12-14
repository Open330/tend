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
        let device = action.surface == crate::collaboration_audit::DEVICE_SURFACE;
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
            let mut receipt = eligible_receipt(item, request, device);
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

/// A question's Older receipt. For a paired device (`device`, the `ios`
/// surface) the whole source text is classified before it is cut to a
/// title (a stored full-format wake used as a body carries its external
/// marker past the cut): such a text reads as the generic question title.
/// The operator's title is as before.
fn eligible_receipt(
    item: older::Fence,
    request: &CollaborationRequest,
    device: bool,
) -> older::Receipt {
    let source = request
        .decision
        .as_ref()
        .and_then(|decision| decision.needed.as_deref())
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(&request.body);
    let title = if device && crate::collaboration::stale_external_text(source) {
        older::GENERIC_QUESTION_TITLE.to_owned()
    } else {
        older::preview_title(source)
    };
    older::Receipt {
        item,
        status: older::Status::Eligible,
        title: Some(title),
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
    use super::*;
    use crate::collaboration::{Participant, RoomId};

    /// A legacy full-format wake stored as a question's body, its external
    /// marker past the 240-character title cut: a device's Older receipt is
    /// classified on the whole body (generic), the operator's title is cut
    /// as before.
    #[test]
    fn a_devices_older_title_is_classified_before_the_cut() {
        let header = "[tend:req_18e7f3fc81ee47e8_1] Notice from console (dashboard).";
        let body = format!(
            "{header} {}\n\n[tend:dispatch-secret-1] @muse (external participant) posted an update: done",
            "x".repeat(300)
        );
        let room = RoomId {
            host: "tmux".into(),
            socket: Some("default".into()),
            window_id: "@1".into(),
        };
        let request: CollaborationRequest = serde_json::from_value(serde_json::json!({
            "id": "req_q", "kind": "question", "body": body, "expects_reply": true,
            "work_mode": "read_only", "status": "queued",
            "created_at": "2026-10-21T06:47:00Z",
            "from": Participant::console(room.clone()), "to": Participant::console(room),
        }))
        .unwrap();
        let fence = || older::Fence {
            id: "req_q".into(),
            kind: older::Kind::Question,
            generation: 1,
        };
        let owner = eligible_receipt(fence(), &request, false).title.unwrap();
        assert!(owner.starts_with(header), "{owner}");
        assert!(
            !owner.contains("external participant"),
            "the marker is past the cut"
        );
        let device = eligible_receipt(fence(), &request, true).title.unwrap();
        assert_eq!(device, older::GENERIC_QUESTION_TITLE);
    }
}
