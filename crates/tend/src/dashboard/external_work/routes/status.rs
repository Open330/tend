//! `GET /api/external/outbound/{id}/status`: where one outbound row stands,
//! from the row itself, its approval card and the mailbox request it became.
//! Reads only, and never the payload, a card body or a reply body.
//!
//! `delivered` means the participant's mailbox holds it. A participant is
//! never woken and reading leaves no mark, so nothing here says it was read:
//! the next evidence there is of the participant is its claim.
use super::error;
use crate::collaboration::{
    self, ApprovalCredential, ApprovalDecision, CollaborationError, CollaborationRequest,
    CollaborationStore, Participant, RequestStatus, DISPATCH_AFTER_DEADLINE_EVIDENCE,
};
use crate::dashboard::external_work::store::{Row, State as RowState};
use crate::dashboard::external_work::{
    assignment_request, relay_console, renew, Payload, SendFailure, OUTBOUND_SESSION,
};
use crate::dashboard::server::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Approval {
    /// It went, or goes, without a card.
    NotRequired,
    Pending,
    Approved,
    Declined,
    /// The card ended with no decision that counts.
    Closed,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    NotSent,
    /// On its way, and not in the mailbox yet.
    Queued,
    Delivered,
    Claimed,
    Replied,
    /// The mailbox request ended without a reply.
    Closed,
    Unknown,
}

#[derive(Debug, Serialize)]
struct Status {
    id: String,
    state: RowState,
    approval_request_id: Option<String>,
    request_id: Option<String>,
    created_at: i64,
    updated_at: i64,
    /// When the engagement ends; `null` while there is none on record.
    expires_at: Option<i64>,
    /// When the engagement was revoked, if it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<i64>,
    approval: Approval,
    delivery: Delivery,
    /// The outbound id it was renewed as, if it was: that one is to be
    /// followed, and this one not repeated.
    #[serde(skip_serializing_if = "Option::is_none")]
    renewed_as: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approved_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replied_at: Option<i64>,
}

struct ApprovalEvidence {
    approval: Approval,
    approved_at: Option<i64>,
    reason: Option<&'static str>,
}

impl ApprovalEvidence {
    fn new(approval: Approval, reason: Option<&'static str>) -> Self {
        Self {
            approval,
            approved_at: None,
            reason,
        }
    }
}

struct DeliveryEvidence {
    delivery: Delivery,
    delivered_at: Option<i64>,
    replied_at: Option<i64>,
    reason: Option<&'static str>,
}

impl DeliveryEvidence {
    fn new(delivery: Delivery, reason: Option<&'static str>) -> Self {
        Self {
            delivery,
            delivered_at: None,
            replied_at: None,
            reason,
        }
    }
}

pub(super) async fn outbound_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let row = match state.outbound.send_checked(&id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "no such outbound request; it never existed or is no longer on record",
            )
        }
        Err(failure) if failure.kind() == std::io::ErrorKind::InvalidData => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "this outbound request is on record but cannot be read",
            )
        }
        Err(_) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the outbound store is unavailable",
            )
        }
    };
    let Ok(renewed) = renew::successor(&state.outbound, &row) else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "the outbound store is unavailable",
        );
    };
    let engagement = state
        .external
        .engagements()
        .into_iter()
        .find(|engagement| engagement.id == row.engagement_id);
    let approval = approval(&state.collaboration, &row).await;
    let delivery = delivery(&state.collaboration, &row).await;
    // The row's note says why it ended; on any other row it is the relay's
    // own bookkeeping.
    let note = match row.state {
        RowState::Declined | RowState::Expired | RowState::Refused => row.note.as_deref(),
        _ => None,
    };
    let reasons: Vec<&str> = [note, approval.reason, delivery.reason]
        .into_iter()
        .flatten()
        .collect();
    Json(Status {
        id: row.id,
        state: row.state,
        approval_request_id: row.approval_request_id,
        request_id: row.request_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
        expires_at: engagement.as_ref().map(|engagement| engagement.expires_at),
        revoked_at: engagement.and_then(|engagement| engagement.revoked_at),
        approval: approval.approval,
        delivery: delivery.delivery,
        renewed_as: renewed.map(|row| row.id),
        reason: (!reasons.is_empty()).then(|| reasons.join("; ")),
        approved_at: approval.approved_at,
        delivered_at: delivery.delivered_at,
        replied_at: delivery.replied_at,
    })
    .into_response()
}

async fn approval(mailbox: &CollaborationStore, row: &Row) -> ApprovalEvidence {
    let Some(card_id) = row.approval_request_id.as_deref() else {
        if row.card_body.is_none() {
            return ApprovalEvidence::new(Approval::NotRequired, None);
        }
        return match row.state {
            RowState::AwaitingApproval => ApprovalEvidence::new(
                Approval::Pending,
                Some("the approval card is not linked yet"),
            ),
            RowState::Declined | RowState::Expired | RowState::Refused => {
                ApprovalEvidence::new(Approval::Closed, None)
            }
            _ => ApprovalEvidence::new(
                Approval::Unknown,
                Some("it needed approval, but no approval card is linked to it"),
            ),
        };
    };
    let card = match mailbox.peek_for(&relay_console(), card_id).await {
        Ok(card) => card,
        Err(CollaborationError::NotFound(_)) => {
            return recorded_approval(row.state, "the approval card is no longer in the mailbox")
        }
        Err(_) => return recorded_approval(row.state, "the approval card could not be read"),
    };
    // Only the relay's own card counts, as when it is carried out.
    if card.from.agent_session_id != OUTBOUND_SESSION || !card.to.console {
        return ApprovalEvidence::new(
            Approval::Unknown,
            Some("the linked approval is not the relay's own card"),
        );
    }
    let decided = card
        .reply
        .as_ref()
        .and_then(|reply| Some((reply.operator_approval.as_ref()?, reply.at)));
    match decided {
        Some((decided, at)) => match decided.decision {
            ApprovalDecision::Declined => ApprovalEvidence::new(Approval::Declined, None),
            // The relay refuses it; until it has, the row does not say why.
            ApprovalDecision::Approved
                if decided.credential == ApprovalCredential::PairedDevice =>
            {
                ApprovalEvidence::new(
                    Approval::Closed,
                    (row.state == RowState::AwaitingApproval).then_some(
                        "approved from a paired device, which does not count for outbound sends",
                    ),
                )
            }
            ApprovalDecision::Approved => ApprovalEvidence {
                approval: Approval::Approved,
                approved_at: Some(at.unix_timestamp()),
                reason: None,
            },
        },
        None if card.status.is_terminal() => ApprovalEvidence::new(Approval::Closed, None),
        None => ApprovalEvidence::new(Approval::Pending, None),
    }
}

/// What the row alone proves about its card, when the card cannot be read: a
/// row with one is sent only once the owner approved it.
fn recorded_approval(state: RowState, unread: &'static str) -> ApprovalEvidence {
    match state {
        RowState::Sent | RowState::Sending => ApprovalEvidence::new(Approval::Approved, None),
        RowState::Declined => ApprovalEvidence::new(Approval::Declined, None),
        RowState::Expired => ApprovalEvidence::new(Approval::Closed, None),
        RowState::AwaitingApproval | RowState::Refused | RowState::Inbound => {
            ApprovalEvidence::new(Approval::Unknown, Some(unread))
        }
    }
}

/// What the mailbox has of a row.
enum Held {
    Request(Box<CollaborationRequest>),
    Nothing,
    /// Another request is under the row's dispatch id.
    Other,
    Unreadable,
}

async fn delivery(mailbox: &CollaborationStore, row: &Row) -> DeliveryEvidence {
    // Never approved, so never sent.
    if matches!(
        row.state,
        RowState::Declined | RowState::Expired | RowState::Inbound
    ) {
        return DeliveryEvidence::new(Delivery::NotSent, None);
    }
    // An awaiting or refused row is looked up too: a stop between the mailbox
    // write and the row's own leaves it behind what the mailbox holds.
    let held = match &row.payload {
        Payload::Answer {
            request_id,
            body,
            answers_seq,
        } => {
            let endpoint = Participant::external(&row.participant_id, &row.engagement_id);
            match mailbox
                .external_owner_answer_committed(&endpoint, request_id, body, *answers_seq)
                .await
            {
                // The request is the participant's assignment: its claim and
                // reply say nothing of this answer.
                Ok(Some(request)) => {
                    return DeliveryEvidence {
                        delivered_at: request
                            .updates
                            .iter()
                            .rev()
                            .find(|update| update.answers == Some(*answers_seq))
                            .map(|update| update.at.unix_timestamp()),
                        ..DeliveryEvidence::new(Delivery::Delivered, None)
                    }
                }
                Ok(None) => Held::Nothing,
                Err(_) => Held::Unreadable,
            }
        }
        _ => held_assignment(mailbox, row).await,
    };
    match (held, row.state) {
        (Held::Request(request), _) => assignment_delivery(&request),
        (Held::Nothing, RowState::AwaitingApproval | RowState::Refused)
        | (Held::Other, RowState::Refused) => DeliveryEvidence::new(Delivery::NotSent, None),
        (Held::Nothing, RowState::Sending) => DeliveryEvidence::new(
            Delivery::Queued,
            Some("not in the participant's mailbox yet; the relay retries it"),
        ),
        (Held::Nothing, _) => DeliveryEvidence::new(
            Delivery::Unknown,
            Some("recorded as sent, but the mailbox has no record of it now"),
        ),
        (Held::Other, _) => DeliveryEvidence::new(
            Delivery::Unknown,
            Some("the mailbox holds a different request under its dispatch id"),
        ),
        (Held::Unreadable, _) => DeliveryEvidence::new(
            Delivery::Unknown,
            Some("its mailbox request could not be read"),
        ),
    }
}

/// The request this very assignment was dispatched as, under either id shape.
async fn held_assignment(mailbox: &CollaborationStore, row: &Row) -> Held {
    let (proposer, request, uuid) = match assignment_request(row) {
        Ok(parts) => parts,
        // It makes no valid request, so none was ever dispatched.
        Err(SendFailure::Refused(_)) => return Held::Nothing,
        Err(SendFailure::Pending(_)) => return Held::Unreadable,
    };
    let endpoint = Participant::external(&row.participant_id, &row.engagement_id);
    for external in [true, false] {
        let id = collaboration::dispatch_row_id(&uuid, external);
        match mailbox.peek_for(&relay_console(), &id).await {
            Ok(found)
                if CollaborationStore::is_external_dispatch_of(
                    &found, &proposer, &endpoint, &request,
                ) =>
            {
                return Held::Request(Box::new(found))
            }
            Ok(_) => return Held::Other,
            Err(CollaborationError::NotFound(_)) => {}
            Err(_) => return Held::Unreadable,
        }
    }
    Held::Nothing
}

fn assignment_delivery(request: &CollaborationRequest) -> DeliveryEvidence {
    // Written already cancelled: it never reached the participant open.
    if request
        .retirement
        .as_ref()
        .is_some_and(|retirement| retirement.evidence == DISPATCH_AFTER_DEADLINE_EVIDENCE)
    {
        return DeliveryEvidence::new(
            Delivery::Closed,
            Some("the time to send it had passed when it reached the mailbox"),
        );
    }
    let delivery = if request.reply.is_some() {
        Delivery::Replied
    } else if request.status.is_terminal() {
        Delivery::Closed
    } else if request.status == RequestStatus::Claimed {
        Delivery::Claimed
    } else {
        Delivery::Delivered
    };
    DeliveryEvidence {
        delivery,
        delivered_at: Some(request.created_at.unix_timestamp()),
        replied_at: request
            .reply
            .as_ref()
            .map(|reply| reply.at.unix_timestamp()),
        reason: None,
    }
}

#[cfg(test)]
mod tests {
    // As in `external_work::tests`: boxing every call would hide the steps.
    #![allow(clippy::large_futures)]
    use super::*;
    use crate::collaboration::{CollaborationOptions, OperatorApproval};
    use crate::dashboard::external::{Action, Engagement, External, InputLevel, ParticipantKind};
    use crate::dashboard::external_work::Relay;
    use crate::dashboard::server::router;
    use crate::dashboard::DashboardConfig;
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request};
    use serde_json::{json, Value};
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt;

    const TOKEN: &str = "operator-token";
    const OBJECTIVE: &str = "Summarize the private parser paths";
    const ANSWER: &str = "The main one";

    struct Env {
        state: AppState,
        engagement: Engagement,
        participant_token: String,
        _dir: tempfile::TempDir,
    }

    async fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let external = External::open(Some(dir.path().join("external.sqlite3")))
            .await
            .unwrap();
        let mut config = DashboardConfig::loopback_default();
        config.token = Some(TOKEN.into());
        config.remote_mcp_origin = Some("https://tend.example".to_owned());
        let mut state = AppState::new(
            crate::Store::shared(),
            Arc::new(config),
            Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
                60,
            ))),
            crate::session::PtySessionBackend::shared(),
        )
        .with_collaboration(mailbox(true))
        .with_proof_node("node-local");
        state.external = external.clone();
        let (participant, credential) = external
            .approve_participant("dots", ParticipantKind::Agent, "client-ref", &[7u8; 32])
            .unwrap()
            .unwrap();
        let engagement = external
            .open_engagement(
                &participant.id,
                "local",
                "ws",
                "work-1",
                time::OffsetDateTime::now_utc().unix_timestamp() + 3600,
                vec![Action::Converse, Action::TextResult],
                InputLevel::Excerpts,
                "owner-cli",
            )
            .unwrap()
            .unwrap();
        Env {
            state,
            engagement,
            participant_token: credential.access_token,
            _dir: dir,
        }
    }

    fn mailbox(enabled: bool) -> Arc<CollaborationStore> {
        CollaborationStore::in_memory(CollaborationOptions {
            enabled,
            ..CollaborationOptions::default()
        })
    }

    async fn call(state: &AppState, request: Request<Body>) -> (StatusCode, Value) {
        let response = router(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 22).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn read_as(state: &AppState, id: &str, bearer: &str) -> (StatusCode, Value) {
        let request = Request::get(format!("/api/external/outbound/{id}/status"))
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .body(Body::empty())
            .unwrap();
        call(state, request).await
    }

    impl Env {
        fn relay(&self) -> Relay {
            Relay::from_state(&self.state)
        }

        async fn post(&self, uri: &str, bearer: &str, body: Value) -> Value {
            let request = Request::post(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::from(body.to_string()))
                .unwrap();
            let (status, reply) = call(&self.state, request).await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            reply
        }

        /// The owner proposes an assignment: its outbound id and its card's.
        async fn assign(&self) -> (String, String) {
            let receipt = self
                .post(
                    "/api/external/assignments",
                    TOKEN,
                    json!({
                        "engagement": self.engagement.id,
                        "objective": OBJECTIVE,
                        "acceptance_criteria": ["Lists every path"],
                    }),
                )
                .await;
            let card = text(&receipt["approval_request_id"]);
            (text(&receipt["outbound_id"]), card)
        }

        /// The assignment as the participant reads it.
        async fn view(&self, request: &str) -> Value {
            self.tool("ext_get_assignment", json!({ "id": request }))
                .await
        }

        /// The owner's decision alone, before the relay carries it out.
        async fn decide(
            &self,
            card: &str,
            decision: ApprovalDecision,
            credential: ApprovalCredential,
        ) {
            self.state
                .collaboration
                .reply_with_operator_approval(
                    &relay_console(),
                    card,
                    "Recorded.".into(),
                    OperatorApproval {
                        decision,
                        recorded_by: "owner".into(),
                        credential,
                        attested: None,
                    },
                )
                .await
                .unwrap();
        }

        async fn approve(&self, card: &str) {
            self.decide(
                card,
                ApprovalDecision::Approved,
                ApprovalCredential::OperatorToken,
            )
            .await;
            self.relay().process_approvals().await;
        }

        /// An answer proposed to the participant's question: its outbound id,
        /// its card's, the assignment it is on and the question's sequence.
        async fn propose_answer(&self) -> (String, String, String, u64) {
            let (id, card) = self.assign().await;
            self.approve(&card).await;
            let request = text(&self.status(&id).await["request_id"]);
            let view = self.view(&request).await;
            let attempt = view["attempt"]["id"].clone();
            self.tool("ext_claim", json!({"id": request, "key": "c1"}))
                .await;
            self.tool(
                "ext_update",
                json!({"id": request, "attempt": attempt, "generation": 0, "key": "q1",
                    "body": "Which branch?", "question": true}),
            )
            .await;
            let answers_seq = self
                .state
                .collaboration
                .peek_for(&relay_console(), &request)
                .await
                .unwrap()
                .updates
                .iter()
                .find(|update| update.question)
                .unwrap()
                .sequence;
            let receipt = self
                .relay()
                .propose(
                    &relay_console(),
                    &self.engagement,
                    "dots",
                    Payload::Answer {
                        request_id: request.clone(),
                        body: ANSWER.into(),
                        answers_seq,
                    },
                    None,
                )
                .await
                .unwrap();
            (
                text(&receipt["outbound_id"]),
                text(&receipt["approval_request_id"]),
                request,
                answers_seq,
            )
        }

        async fn status(&self, id: &str) -> Value {
            let (status, body) = read_as(&self.state, id, TOKEN).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }

        /// The participant's own tool call.
        async fn tool(&self, name: &str, arguments: Value) -> Value {
            let reply = self
                .post(
                    "/mcp",
                    &self.participant_token,
                    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": name, "arguments": arguments}}),
                )
                .await;
            assert!(reply.get("error").is_none(), "{reply}");
            assert_ne!(reply["result"]["isError"], true, "{reply}");
            reply["result"]["structuredContent"].clone()
        }
    }

    fn text(value: &Value) -> String {
        value.as_str().unwrap().to_owned()
    }

    fn assert_stands(status: &Value, state: &str, approval: &str, delivery: &str) {
        assert_eq!(status["state"], state, "{status}");
        assert_eq!(status["approval"], approval, "{status}");
        assert_eq!(status["delivery"], delivery, "{status}");
    }

    #[tokio::test]
    async fn a_send_is_followed_from_its_card_to_the_reply() {
        let env = env().await;
        let (id, card) = env.assign().await;
        let status = env.status(&id).await;
        assert_stands(&status, "awaiting_approval", "pending", "not_sent");
        assert_eq!(status["id"], id.as_str());
        assert_eq!(status["approval_request_id"], card.as_str());
        assert_eq!(status["request_id"], Value::Null);
        assert_eq!(status["expires_at"], env.engagement.expires_at);
        assert!(status["created_at"].is_i64() && status["updated_at"].is_i64());
        for unknown in ["approved_at", "delivered_at", "replied_at", "reason"] {
            assert!(status.get(unknown).is_none(), "{unknown}: {status}");
        }

        // Approved, and the relay has not carried it out yet.
        env.decide(
            &card,
            ApprovalDecision::Approved,
            ApprovalCredential::OperatorToken,
        )
        .await;
        let status = env.status(&id).await;
        assert_stands(&status, "awaiting_approval", "approved", "not_sent");
        assert!(status["approved_at"].is_i64(), "{status}");

        env.relay().process_approvals().await;
        let status = env.status(&id).await;
        assert_stands(&status, "sent", "approved", "delivered");
        assert!(status["delivered_at"].is_i64(), "{status}");
        assert!(status.get("replied_at").is_none(), "{status}");
        let request = text(&status["request_id"]);

        // Reading it is no acknowledgement; claiming it is.
        let view = env.view(&request).await;
        assert_eq!(env.status(&id).await["delivery"], "delivered");
        let attempt = text(&view["attempt"]["id"]);
        env.tool("ext_claim", json!({"id": request, "key": "c1"}))
            .await;
        assert_eq!(env.status(&id).await["delivery"], "claimed");

        let view = env.view(&request).await;
        env.tool(
            "ext_submit",
            json!({
                "id": request, "attempt": attempt, "key": "s1", "status": "failed",
                "generation": view["generation"], "summary": "Secret reply text",
                "report": {"attempt_id": attempt, "criteria": [{"criterion": 0, "outcome": "fail"}]},
            }),
        )
        .await;
        let status = env.status(&id).await;
        assert_stands(&status, "sent", "approved", "replied");
        assert!(status["replied_at"].is_i64(), "{status}");
        let shown = status.to_string();
        assert!(!shown.contains(OBJECTIVE) && !shown.contains("Secret reply text"));
    }

    /// An answer's delivery is its own, not the claim or reply of the
    /// assignment it is on.
    #[tokio::test]
    async fn an_answer_is_delivered_once_the_mailbox_has_it() {
        let env = env().await;
        let (answer, card, _, _) = env.propose_answer().await;
        let status = env.status(&answer).await;
        assert_stands(&status, "awaiting_approval", "pending", "not_sent");
        env.approve(&card).await;
        let status = env.status(&answer).await;
        assert_stands(&status, "sent", "approved", "delivered");
        assert!(status["delivered_at"].is_i64(), "{status}");
    }

    /// A stop between the mailbox commit and the row's own update leaves the
    /// row awaiting an answer the participant already has.
    #[tokio::test]
    async fn an_answer_committed_before_its_row_moved_is_delivered() {
        let env = env().await;
        let (answer, card, request, answers_seq) = env.propose_answer().await;
        env.decide(
            &card,
            ApprovalDecision::Approved,
            ApprovalCredential::OperatorToken,
        )
        .await;
        let status = env.status(&answer).await;
        assert_stands(&status, "awaiting_approval", "approved", "not_sent");
        env.state
            .collaboration
            .external_owner_answer(
                &relay_console(),
                &Participant::external(&env.engagement.participant_id, &env.engagement.id),
                &request,
                ANSWER.into(),
                answers_seq,
                None,
            )
            .await
            .unwrap();
        let status = env.status(&answer).await;
        assert_stands(&status, "awaiting_approval", "approved", "delivered");
        assert!(status["delivered_at"].is_i64(), "{status}");

        // The mailbox cannot be asked, so it may have gone.
        let off = env.state.clone().with_collaboration(mailbox(false));
        let (code, status) = read_as(&off, &answer, TOKEN).await;
        assert_eq!(code, StatusCode::OK, "{status}");
        assert_stands(&status, "awaiting_approval", "unknown", "unknown");
        assert!(status["reason"].is_string(), "{status}");
    }

    /// The same stop for an assignment, as a released build could leave it,
    /// under either id shape.
    #[tokio::test]
    async fn an_assignment_committed_before_its_row_moved_is_delivered() {
        let env = env().await;
        let (id, card) = env.assign().await;
        env.decide(
            &card,
            ApprovalDecision::Approved,
            ApprovalCredential::OperatorToken,
        )
        .await;
        let row = env.state.outbound.get(&id).unwrap().unwrap();
        let current = env
            .relay()
            .dispatch_assignment(&row, &env.engagement)
            .await
            .unwrap();
        let status = env.status(&id).await;
        assert_stands(&status, "awaiting_approval", "approved", "delivered");
        assert!(status["delivered_at"].is_i64(), "{status}");

        let mailbox = &env.state.collaboration;
        let (_, _, uuid) = assignment_request(&row).unwrap();
        let legacy = collaboration::dispatch_row_id(&uuid, false);
        mailbox.rekey_for_test(&current, &legacy).await;
        let status = env.status(&id).await;
        assert_stands(&status, "awaiting_approval", "approved", "delivered");

        // Something else under its id proves neither.
        let mut other = mailbox.row_for_test(&legacy).await.unwrap();
        other.body = "Another request".into();
        mailbox.put_rows_for_test(&[other]).await;
        let status = env.status(&id).await;
        assert_stands(&status, "awaiting_approval", "approved", "unknown");
        assert!(status["reason"].is_string(), "{status}");
        assert!(status.get("delivered_at").is_none(), "{status}");
    }

    #[tokio::test]
    async fn a_revoked_engagement_shows_when_it_was_revoked() {
        let env = env().await;
        let (id, _) = env.assign().await;
        assert!(env.status(&id).await.get("revoked_at").is_none());
        assert!(env
            .state
            .external
            .revoke_engagement(&env.engagement.id)
            .unwrap());
        let revoked_at = env
            .state
            .external
            .engagements()
            .into_iter()
            .find(|engagement| engagement.id == env.engagement.id)
            .unwrap()
            .revoked_at
            .unwrap();
        let status = env.status(&id).await;
        assert_eq!(status["revoked_at"], revoked_at, "{status}");
        assert_eq!(status["expires_at"], env.engagement.expires_at);
    }

    #[tokio::test]
    async fn a_declined_expired_or_refused_send_reads_as_not_sent() {
        let env = env().await;
        let (declined, declined_card) = env.assign().await;
        let (device, device_card) = env.assign().await;
        let (refused, refused_card) = env.assign().await;
        let (expired, _) = env.assign().await;
        env.decide(
            &declined_card,
            ApprovalDecision::Declined,
            ApprovalCredential::OperatorToken,
        )
        .await;
        env.decide(
            &device_card,
            ApprovalDecision::Approved,
            ApprovalCredential::PairedDevice,
        )
        .await;
        // Not a decision that counts, before the relay has refused it too.
        let status = env.status(&device).await;
        assert_stands(&status, "awaiting_approval", "closed", "not_sent");
        env.decide(
            &refused_card,
            ApprovalDecision::Approved,
            ApprovalCredential::OperatorToken,
        )
        .await;
        env.state
            .external
            .expire_engagement(&env.engagement.id, 7200);
        env.relay().process_approvals().await;

        for (id, state, approval) in [
            (&declined, "declined", "declined"),
            (&device, "refused", "closed"),
            (&refused, "refused", "approved"),
            (&expired, "expired", "closed"),
        ] {
            let status = env.status(id).await;
            assert_stands(&status, state, approval, "not_sent");
            assert!(status["reason"].is_string(), "{status}");
            assert!(status.get("delivered_at").is_none(), "{status}");
            assert_eq!(status["expires_at"], env.engagement.expires_at - 7200);
        }
    }

    /// A row says less than the mailbox, so `sent` alone is no delivery.
    #[tokio::test]
    async fn a_send_the_mailbox_cannot_show_is_not_called_delivered() {
        let env = env().await;
        let (unsent, _) = env.assign().await;
        env.state
            .outbound
            .execute_for_test("UPDATE outbound SET state = 'sent', note = 'dispatching'");
        assert_eq!(env.status(&unsent).await["state"], "sending");
        assert_eq!(env.status(&unsent).await["delivery"], "queued");
        env.state
            .outbound
            .execute_for_test("UPDATE outbound SET note = NULL");
        let status = env.status(&unsent).await;
        assert_eq!(status["delivery"], "unknown", "{status}");
        assert!(status["reason"].is_string(), "{status}");

        // With the mailbox off, the row still proves the owner's approval.
        let (id, card) = env.assign().await;
        env.approve(&card).await;
        let off = env.state.clone().with_collaboration(mailbox(false));
        let (code, status) = read_as(&off, &id, TOKEN).await;
        assert_eq!(code, StatusCode::OK, "{status}");
        assert_stands(&status, "sent", "approved", "unknown");
        assert!(status.get("approved_at").is_none(), "{status}");
    }

    #[tokio::test]
    async fn unknown_unreadable_and_failed_reads_are_told_apart() {
        let env = env().await;
        let (id, _) = env.assign().await;
        let (code, _) = read_as(&env.state, "xo_missing", TOKEN).await;
        assert_eq!(code, StatusCode::NOT_FOUND);

        // An inbound message is in the same table, and is no send.
        let mut message = env.state.outbound.get(&id).unwrap().unwrap();
        message.id = "xi_message".into();
        message.payload = Payload::Message {
            body: "hello".into(),
        };
        message.state = RowState::Inbound;
        env.state.outbound.insert(&message).unwrap();
        let (code, _) = read_as(&env.state, "xi_message", TOKEN).await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        env.state.outbound.corrupt_payload_for_test("xi_message");
        let (code, _) = read_as(&env.state, "xi_message", TOKEN).await;
        assert_eq!(code, StatusCode::NOT_FOUND);

        env.state.outbound.corrupt_payload_for_test(&id);
        let (code, body) = read_as(&env.state, &id, TOKEN).await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(text(&body["error"]).contains("on record"), "{body}");
        // Every other reader still leaves such a row out.
        assert!(env.state.outbound.get(&id).unwrap().is_none());
        let (code, _) = read_as(&env.state, "xo_missing", TOKEN).await;
        assert_eq!(code, StatusCode::NOT_FOUND);

        // A failed read is never taken for a missing row.
        env.state.outbound.break_outbound_for_test();
        for id in [id.as_str(), "xo_missing"] {
            let (code, body) = read_as(&env.state, id, TOKEN).await;
            assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            assert!(text(&body["error"]).contains("unavailable"), "{body}");
        }
    }

    /// A payload stored as a blob fails any read that touches its row, so a
    /// lookup that succeeds beside one read only its own id.
    #[tokio::test]
    async fn a_lookup_reads_no_other_row() {
        let env = env().await;
        let (id, _) = env.assign().await;
        let (damaged, _) = env.assign().await;
        env.state.outbound.execute_for_test(&format!(
            "UPDATE outbound SET payload = X'00' WHERE id = '{damaged}'"
        ));
        let (code, body) = read_as(&env.state, "xo_missing", TOKEN).await;
        assert_eq!(code, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(env.status(&id).await["id"], id.as_str());
        let (code, body) = read_as(&env.state, &damaged, TOKEN).await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }

    #[tokio::test]
    async fn only_the_owner_reads_it() {
        let env = env().await;
        let (id, card) = env.assign().await;
        for bearer in ["wrong", env.participant_token.as_str()] {
            let (code, body) = read_as(&env.state, &id, bearer).await;
            assert!(
                code == StatusCode::UNAUTHORIZED || code == StatusCode::FORBIDDEN,
                "{code} {body}"
            );
            assert!(!body.to_string().contains(&card), "{body}");
        }
    }
}
