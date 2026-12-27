//! The `ext_*` MCP tools: everything a `tex_` bearer can call on `/mcp`.
//!
//! A device token never reaches these (its bearer is not `tex_`, so
//! `remote_mcp` routes it to the device tools), and these never reach a
//! device route: each tool is one stream B mailbox op on the caller's own
//! external endpoint, after [`External::engagement_for`] re-checked the
//! engagement and this host served it.
//!
//! | Tool | Needs | Mailbox op |
//! | --- | --- | --- |
//! | `ext_events(after?, engagement?)` | a live engagement (or all the caller's) | `external_events` |
//! | `ext_get_assignment(id)` | a live engagement | read, projected to allowed fields |
//! | `ext_claim(id, key)` | `text_result` or `patch` | `external_claim` |
//! | `ext_update(id, attempt, generation, key, body)` | `converse` | `external_update` |
//! | `ext_submit(id, attempt, key, report, …)` | `text_result` | `external_submit` |
//! | `ext_message(engagement, key, body)` | `converse` | a question to the owner |
//!
//! Mutations take a key: a retry with the same key and payload returns the
//! first result, the same key with another payload is a conflict
//! ([`External::remember_mutation`]). Every call is one audit line with ids,
//! status and, for a refused call, a fixed reason code: never a body, and
//! never the refusal's message (it may quote the caller's text).
use super::super::external::{Action, Engagement, EngagementError, ExternalPrincipal, Mutation};
use super::{endpoint, is_local, relay_console, Payload, Relay};
use crate::collaboration::{
    CollaborationRequest, ExternalEvent, ExternalFeed, Participant, RequestStatus, TaskReport,
};
use crate::dashboard::server::AppState;
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::fmt::Write as _;

/// Inline evidence: entries, bytes per entry, bytes in all.
const MAX_EVIDENCE_ITEMS: usize = 8;
const MAX_EVIDENCE_BYTES: usize = 4 * 1024;
const MAX_EVIDENCE_TOTAL: usize = 8 * 1024;
/// A submission's summary.
const MAX_SUMMARY_BYTES: usize = 4 * 1024;
/// An `ext_update` body; a mailbox configured with less takes less.
const MAX_UPDATE_BYTES: usize = 8 * 1024;
const MAX_KEY_CHARS: usize = 128;
/// What a stored locator starts with when the evidence is the submission's own
/// text. Reserved: a caller writes it as kind `text` (see [`own_text`]).
const OWN_TEXT_PREFIX: &str = "submission:";

/// The report of a text-only answer, as the documentation shows it.
macro_rules! text_report {
    () => {
        r#"{"attempt_id":"ATTEMPT","criteria":[{"criterion":0,"outcome":"pass","evidence":[{"kind":"text","locator":"summary"}]}]}"#
    };
}
/// A whole text-only `ext_submit`: in the tool's description and the docs. A
/// test submits exactly this, with only `ID` and `ATTEMPT` filled in.
macro_rules! text_submit {
    () => {
        concat!(
            r#"{"id":"ID","attempt":"ATTEMPT","key":"submit-1","generation":0,"summary":"Your answer","report":"#,
            text_report!(),
            "}"
        )
    };
}
#[cfg(test)]
pub(super) const TEXT_SUBMIT_EXAMPLE: &str = text_submit!();

struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    read_only: bool,
    schema: fn() -> Value,
}

fn key_schema() -> Value {
    json!({ "type": "string", "minLength": 1, "maxLength": MAX_KEY_CHARS,
        "description": "Your idempotency key: a retry with the same key and arguments returns the first result; reusing it with other arguments is refused." })
}

/// What a tool that takes text says of its `maxLength`s: JSON Schema counts
/// characters, the mailbox bytes, so a Korean text within one can be refused.
macro_rules! in_bytes {
    () => {
        "Text limits are bytes: a Korean, Japanese or Chinese character is 3-4."
    };
}
#[cfg(test)]
pub(super) const IN_BYTES: &str = in_bytes!();

/// Refuse a `what` over `max` bytes, with its size and `instead`: what to do
/// about it. Before [`keyed`] for a
/// fixed limit, so the shorter call may use the same key.
fn fits(
    what: &str,
    text: &str,
    max: usize,
    reason: &'static str,
    instead: &str,
) -> Result<(), Refusal> {
    if text.len() <= max {
        return Ok(());
    }
    Err(refuse(
        StatusCode::PAYLOAD_TOO_LARGE,
        reason,
        format!(
            "{what} is {} bytes ({} characters); at most {max} bytes fit, and a Korean, Japanese or Chinese character takes 3 or 4. {instead}",
            text.len(),
            text.chars().count(),
        ),
    ))
}

/// [`fits`] for the cap the mailbox is configured with, which can change
/// under an accepted call: run it inside [`keyed`], where a replay has already
/// been answered. The key is held by then, so the shorter call needs another.
fn fits_mailbox(what: &str, text: &str, cap: usize) -> Result<(), Refusal> {
    let instead = format!("Shorten it, then {NEW_KEY}.");
    fits(what, text, cap, "message_too_large", &instead)
}

/// [`TaskReport`]'s schema with the one evidence kind only `ext_submit` takes.
fn report_schema() -> Value {
    let mut schema = crate::collaboration::task_report_schema();
    for list in [
        "/properties/evidence",
        "/properties/criteria/items/properties/evidence",
    ] {
        if let Some(kinds) = schema
            .pointer_mut(&format!("{list}/items/properties/kind/enum"))
            .and_then(Value::as_array_mut)
        {
            kinds.insert(0, json!("text"));
        }
    }
    schema
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "ext_events",
        title: "Read your events",
        description: "Your events (dispatched, claimed, updated, submitted, cancelled, replied), oldest first, from all your open engagements. Each names its engagement and a request id; read it with ext_get_assignment. Poll this; nothing is pushed. Pass an answer's `cursor` back as `after` for only what came later.",
        read_only: true,
        schema: || json!({ "type": "object", "properties": {
            "after": {
                "type": ["object", "integer"],
                "description": "The last answer's `cursor`; omit for everything. A number (highest seq seen) needs `engagement`.",
            },
            "engagement": { "type": "string", "description": "Only this one." },
            "limit": { "type": "integer", "minimum": 1, "maximum": 256 },
        }, "additionalProperties": false }),
    },
    Tool {
        name: "ext_get_assignment",
        title: "Read an assignment",
        description: "One assignment (or your message) as you may see it: objective, acceptance criteria, approved inputs, basis revision, status, the attempt to claim and the generation to update against, and the thread between you and the requester.",
        read_only: true,
        schema: || json!({ "type": "object", "required": ["id"], "properties": {
            "id": { "type": "string" },
        }, "additionalProperties": false }),
    },
    Tool {
        name: "ext_claim",
        title: "Claim an assignment",
        description: "Accept the attempt the assignment was dispatched with. Claim before you report a completed result.",
        read_only: false,
        schema: || json!({ "type": "object", "required": ["id", "key"], "properties": {
            "id": { "type": "string" }, "key": key_schema(),
        }, "additionalProperties": false }),
    },
    Tool {
        name: "ext_update",
        title: "Post progress or a question",
        description: concat!("A progress note or a question on an assignment. Pass attempt and generation from ext_get_assignment; a stale generation is refused: read again. Set `question` true when the update asks the requester something that blocks progress — only then is an idle requester nudged. The answer arrives as an updated event. ", in_bytes!()),
        read_only: false,
        schema: || json!({ "type": "object", "required": ["id", "attempt", "generation", "key", "body"], "properties": {
            "id": { "type": "string" }, "attempt": { "type": "string" },
            "generation": { "type": "integer", "minimum": 0 }, "key": key_schema(),
            "body": { "type": "string", "minLength": 1, "maxLength": MAX_UPDATE_BYTES },
            "question": { "type": "boolean", "default": false },
        }, "additionalProperties": false }),
    },
    Tool {
        name: "ext_submit",
        title: "Submit a result",
        description: concat!(
            "Your result for an attempt you claimed: a status, a short summary, a report (each acceptance criterion's outcome and evidence) and optional inline evidence (at most 8 texts of 4 KiB, 8 KiB in all). ",
            in_bytes!(),
            " A completed result needs every criterion passed with evidence. If the attempt has a basis_revision, copy it into report.basis_revision. No uploads yet. ",
            "Locator by kind: text (your answer itself is the result) `summary` or `evidence:N`, the Nth inline entry from 0; commit the full commit id; artifact a URL or path; test_run the command or run URL; agent_event the event id. ",
            "Text-only example: ",
            text_submit!(),
        ),
        read_only: false,
        schema: || json!({ "type": "object", "required": ["id", "attempt", "key", "generation", "report"], "properties": {
            "id": { "type": "string" }, "attempt": { "type": "string" }, "key": key_schema(),
            "generation": { "type": "integer", "minimum": 0, "description": "The one you worked against, from ext_get_assignment. A stale one is refused: read again." },
            "status": { "enum": ["completed", "failed", "blocked"], "default": "completed" },
            "summary": { "type": "string", "maxLength": MAX_SUMMARY_BYTES,
                "description": "Outer space is ignored on retry." },
            "report": report_schema(),
            "evidence": { "type": "array", "maxItems": MAX_EVIDENCE_ITEMS, "items": { "type": "object",
                "required": ["label", "text"], "additionalProperties": false, "properties": {
                    "label": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "text": { "type": "string", "minLength": 1, "maxLength": MAX_EVIDENCE_BYTES },
                } } },
        }, "additionalProperties": false }),
    },
    Tool {
        name: "ext_message",
        title: "Message the owner",
        description: concat!("A message to the person who engaged you, outside any assignment. Their answer arrives as a replied event; read it with ext_get_assignment on the returned id. ", in_bytes!()),
        read_only: false,
        schema: || json!({ "type": "object", "required": ["engagement", "key", "body"], "properties": {
            "engagement": { "type": "string" }, "key": key_schema(),
            "body": { "type": "string", "minLength": 1, "maxLength": crate::collaboration::MAX_EXTERNAL_MESSAGE_BYTES },
        }, "additionalProperties": false }),
    },
];

/// What an external connection is told at `initialize`.
pub(in crate::dashboard) fn instructions() -> String {
    "You are an external participant in someone's Tend workspace: you see only the engagements \
     they opened for you and the assignments sent to you there. Poll ext_events, read each \
     assignment with ext_get_assignment, claim it, post progress or questions with ext_update, \
     and submit your result with ext_submit. Every write takes your own idempotency key."
        .to_owned()
}

/// Whether `name` is one of the `ext_*` tools.
pub(in crate::dashboard) fn is_tool(name: &str) -> bool {
    TOOLS.iter().any(|tool| tool.name == name)
}

/// What a device that also holds the external role is told at `initialize`,
/// after its device instructions.
pub(in crate::dashboard) fn linked_instructions() -> String {
    "This connection is also an external participant: Tend agents can send you assignments. \
     Poll ext_events, read each with ext_get_assignment, claim it, post progress or questions \
     with ext_update, and submit your result with ext_submit. Every ext_* write takes your own \
     idempotency key."
        .to_owned()
}

/// The tools a `tex_` bearer sees: only these.
pub(in crate::dashboard) fn list() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "title": tool.title,
                "description": tool.description,
                "inputSchema": (tool.schema)(),
                "annotations": {
                    "readOnlyHint": tool.read_only,
                    "destructiveHint": false,
                    "openWorldHint": false,
                },
            })
        })
        .collect()
}

/// A refused call. `message` goes to the caller only and may quote what it
/// sent; `reason` is what the audit line keeps, and being `&'static str` it
/// is always one of the literals in this file.
struct Refusal {
    status: StatusCode,
    reason: &'static str,
    message: String,
}

type Outcome = Result<Value, Refusal>;

fn refuse(status: StatusCode, reason: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        status,
        reason,
        message: message.into(),
    }
}

fn envelope(content: &Value, error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": content.to_string() }],
        "structuredContent": content,
        "isError": error,
    })
}

fn arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, Refusal> {
    args.get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            refuse(
                StatusCode::BAD_REQUEST,
                "argument_missing",
                format!("{name} is required (a nonempty string)"),
            )
        })
}

fn key(args: &Value) -> Result<&str, Refusal> {
    let key = arg(args, "key")?;
    if key.chars().count() > MAX_KEY_CHARS || key.chars().any(char::is_control) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "key_invalid",
            "key must be 1 to 128 characters without control characters",
        ));
    }
    Ok(key)
}

fn engagement_error(error: &EngagementError) -> Refusal {
    match error {
        EngagementError::Unknown => refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such engagement or assignment",
        ),
        EngagementError::Closed => refuse(
            StatusCode::UNAUTHORIZED,
            "engagement_closed",
            "the engagement is revoked or expired",
        ),
        EngagementError::ActionNotAllowed => refuse(
            StatusCode::FORBIDDEN,
            "action_not_allowed",
            "the engagement does not allow this action",
        ),
        EngagementError::Unreadable => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "engagement_unreadable",
            "the engagement's permissions cannot be read now; try again later",
        ),
    }
}

/// `engagement_for` with any of `actions` (a read needs only a live one).
///
/// An external participant names only an engagement, never a Work; the
/// engagement is pinned to one Work at open time, so the Work the gate checks
/// against is the engagement's own. The cross-Work protection that matters for
/// a participant — using engagement A's credential to touch a request on
/// Work B — is enforced in [`locate`], which compares the mailbox request's
/// Work to the engagement's. A's gate still verifies participant, liveness,
/// host and the action on top of that.
fn engagement(
    relay: &Relay,
    principal: &ExternalPrincipal,
    engagement_id: &str,
    actions: &[Action],
) -> Result<Engagement, Refusal> {
    // The engagement's pinned Work, to assert to the gate. A missing one is
    // indistinguishable from any other unknown engagement, so it leaks
    // nothing (the gate would return Unknown anyway).
    let pinned = relay
        .external
        .engagements()
        .into_iter()
        .find(|e| e.id == engagement_id && e.participant_id == principal.participant_id);
    let Some(pinned) = pinned else {
        return Err(engagement_error(&EngagementError::Unknown));
    };
    let (host, ws, work) = (
        pinned.host_node.clone(),
        pinned.workspace_id.clone(),
        pinned.work_id.clone(),
    );
    let mut last = EngagementError::Unknown;
    for action in actions {
        match relay
            .external
            .engagement_for(principal, engagement_id, *action, &host, &ws, &work)
        {
            Ok(engagement) => {
                if !is_local(&engagement.host_node, relay.local_node.as_deref()) {
                    return Err(refuse(
                        StatusCode::FORBIDDEN,
                        "other_host",
                        format!(
                            "this engagement's Work is on host {}; this server serves only its own host's Work (P1)",
                            engagement.host_node
                        ),
                    ));
                }
                return Ok(engagement);
            }
            Err(EngagementError::ActionNotAllowed) => last = EngagementError::ActionNotAllowed,
            Err(error) => return Err(engagement_error(&error)),
        }
    }
    Err(engagement_error(&last))
}

const ANY: [Action; 3] = [Action::TextResult, Action::Converse, Action::Patch];
const RESULT: [Action; 2] = [Action::TextResult, Action::Patch];

/// One of this participant's assignments (or messages), re-checked: its
/// engagement is the caller's, live, on this host, allowing `actions`, and
/// the mailbox request is that engagement's, on its Work.
async fn locate(
    relay: &Relay,
    principal: &ExternalPrincipal,
    request_id: &str,
    actions: &[Action],
) -> Result<(super::store::Row, Engagement, CollaborationRequest), Refusal> {
    let missing = || {
        refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such engagement or assignment",
        )
    };
    let row = relay
        .store
        .by_request(request_id)
        .map_err(|_| {
            refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "store_unavailable",
                "the outbound store is unavailable",
            )
        })?
        .filter(|row| row.participant_id == principal.participant_id)
        .ok_or_else(missing)?;
    let engagement = engagement(relay, principal, &row.engagement_id, actions)?;
    let me = endpoint(&engagement);
    let request = relay
        .collaboration
        .peek_for(&relay_console(), request_id)
        .await
        .map_err(|_| missing())?;
    let mine = match row.payload.kind() {
        "message" => request.from == me,
        _ => request.to == me,
    };
    if !mine {
        return Err(missing());
    }
    if request.workspace_id.as_deref() != Some(engagement.workspace_id.as_str())
        || request.work_id.as_deref() != Some(engagement.work_id.as_str())
    {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "other_work",
            "that request is not on this engagement's Work",
        ));
    }
    Ok((row, engagement, request))
}

/// What an external participant may see of a request: allowed fields only,
/// never mailbox internals (participants, paths, provenance, other requests).
pub(super) fn projection(
    row: &super::store::Row,
    engagement: &Engagement,
    request: &CollaborationRequest,
    relayed: &[super::store::RelayedAnswer],
) -> Value {
    let me = endpoint(engagement);
    // The participant's OWN updates come from the mailbox thread. Every approved
    // answer, on the other hand, is served from C's durable relay record — its
    // stored body, never read back from mailbox history — so an answer survives
    // even after the mailbox trims the update that carried it (whether or not C
    // recorded a sequence for it). The relay author's own mailbox updates are
    // therefore skipped here: C's records are the single source for them.
    let mut thread: Vec<Value> = request
        .updates
        .iter()
        .filter(|update| update.author == me)
        .map(|update| {
            json!({
                "seq": update.sequence,
                "from": "you",
                "body": update.body.clone(),
                "at": update.at.unix_timestamp(),
            })
        })
        .collect();
    // Approved answers from C's record. Those with a sequence carry it (so the
    // participant can order them against their own updates); those without are
    // appended. The body is always C's approved text.
    // One per mailbox answer identity (the store dedupes too).
    let mut answered = std::collections::HashSet::new();
    for answer in relayed {
        if answer.answers_seq.is_some_and(|seq| !answered.insert(seq)) {
            continue;
        }
        let mut item = json!({ "from": "requester", "body": answer.body });
        if let Some(seq) = answer.sequence {
            item["seq"] = json!(seq);
        }
        thread.push(item);
    }
    // Order by sequence when present (own updates always have one; answers may),
    // keeping sequence-less answers last in record order.
    thread.sort_by_key(|item| item.get("seq").and_then(Value::as_u64).unwrap_or(u64::MAX));
    let mut out = json!({
        "id": request.id,
        "engagement": engagement.id,
        "type": row.payload.kind(),
        "status": request.status,
        "generation": request.generation(),
        "thread": thread,
    });
    match &row.payload {
        Payload::Assignment {
            objective,
            acceptance_criteria,
            basis_revision,
            inputs,
            brief,
        } => {
            out["objective"] = json!(objective);
            out["acceptance_criteria"] = json!(acceptance_criteria);
            out["basis_revision"] = json!(basis_revision);
            out["inputs"] = json!(inputs);
            if let Some(brief) = brief {
                out["brief"] = json!(brief);
            }
            if let Some(attempt) = &request.attempt {
                out["attempt"] =
                    json!({ "id": attempt.id, "basis_revision": attempt.basis_revision });
            }
            if let Some(reply) = &request.reply {
                out["your_submission"] =
                    json!({ "status": reply.status, "at": reply.at.unix_timestamp() });
            }
        }
        Payload::Message { body } => {
            out["your_message"] = json!(body);
            // Only the local owner can answer an external participant's message:
            // a paired device is refused at the decision route (see
            // `answer_decide`), so a reply on the request came through the
            // authenticated operator path. The reply is projected as-is.
            if let Some(reply) = &request.reply {
                out["answer"] = json!({ "status": reply.status, "body": reply.body, "at": reply.at.unix_timestamp() });
            }
        }
        Payload::Answer { .. } => {}
    }
    out
}

/// Run a keyed mutation once: replay a retry, refuse a changed payload.
async fn keyed<F, Fut>(
    relay: &Relay,
    engagement: &Engagement,
    op: Action,
    tool: &str,
    key: &str,
    payload: &Value,
    run: F,
) -> Outcome
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Outcome>,
{
    let scoped = format!("{tool}:{key}");
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    // A's `remember_mutation` reserves the key atomically before returning
    // `Fresh`, so a concurrent same-key retry sees `InFlight` (not a second
    // run) and a crash between reserve and record is retried after the
    // reservation's TTL. Stream C adds no key bookkeeping of its own.
    match relay
        .external
        .remember_mutation(&engagement.id, op, &scoped, &bytes)
    {
        Mutation::Replay(result) => {
            let mut value: Value = serde_json::from_str(&result).unwrap_or(Value::Null);
            value["replayed"] = json!(true);
            Ok(value)
        }
        Mutation::InFlight => Err(refuse(
            StatusCode::CONFLICT,
            "key_in_flight",
            "an earlier call with this key is still running; retry shortly",
        )),
        Mutation::Conflict => Err(refuse(
            StatusCode::CONFLICT,
            "key_conflict",
            "that key was already used with other arguments",
        )),
        Mutation::Rejected => Err(refuse(
            StatusCode::BAD_REQUEST,
            "key_rejected",
            "the idempotency key is too long, or this engagement has too many keys",
        )),
        Mutation::Closed => Err(refuse(
            // The engagement died (revoked or expired) between authorization and
            // the key reservation: A refuses to reserve or resurrect a key for a
            // dead engagement, so this slow call stops here rather than running.
            StatusCode::UNAUTHORIZED,
            "engagement_closed",
            "the engagement is revoked or expired",
        )),
        Mutation::Fresh(reservation) => {
            let value = run().await?;
            // Record under the reservation token we were handed: a call whose
            // reservation was taken over after its TTL cannot write its result
            // into the newer reservation (A returns `false`, we just warn).
            match relay.external.record_mutation(
                &engagement.id,
                op,
                &scoped,
                reservation,
                &value.to_string(),
            ) {
                Ok(false) => {
                    tracing::warn!("external mutation result dropped: reservation superseded");
                }
                Err(error) => tracing::warn!(%error, "external mutation key not recorded"),
                Ok(true) => {}
            }
            Ok(value)
        }
    }
}

fn mailbox_error(error: &crate::collaboration::CollaborationError) -> Refusal {
    use crate::collaboration::CollaborationError as E;
    let (status, reason) = match error {
        E::NotFound(_) | E::NotParticipant(_) => (StatusCode::NOT_FOUND, "not_found"),
        E::Changed { .. } => (StatusCode::CONFLICT, "stale_generation"),
        E::AlreadyTerminal(_) => (StatusCode::CONFLICT, "already_finished"),
        E::MessageTooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "message_too_large"),
        E::InvalidTaskContract(_) => (StatusCode::BAD_REQUEST, "report_invalid"),
        E::EmptyMessage => (StatusCode::BAD_REQUEST, "message_empty"),
        E::UpdateKeyConflict { .. } => (StatusCode::BAD_REQUEST, "key_conflict"),
        E::HistoryFull => (StatusCode::BAD_REQUEST, "too_many_questions"),
        E::EndpointClosed(_) | E::EndpointExpired(_) => {
            (StatusCode::BAD_REQUEST, "engagement_closed")
        }
        E::Disabled => (StatusCode::BAD_REQUEST, "mailbox_disabled"),
        _ => (StatusCode::BAD_REQUEST, "mailbox_refused"),
    };
    let message = match error {
        E::Changed { .. } => {
            format!("{error}; read it again with ext_get_assignment, then {NEW_KEY}")
        }
        E::InvalidTaskContract(_) | E::MessageTooLarge(_) | E::EmptyMessage => {
            format!("{error}; {NEW_KEY}")
        }
        _ => error.to_string(),
    };
    refuse(status, reason, message)
}

/// The refused call holds its key for a while ([`keyed`]), so the corrected
/// one would conflict under the same key.
const NEW_KEY: &str = "send the corrected call with a new key";

/// Why the mailbox refused this report, as what to change. It only words a
/// refusal the mailbox already made (its checks stay the authority); `None`
/// for one it cannot name.
fn report_refusal(
    request: &CollaborationRequest,
    attempt: &str,
    status: RequestStatus,
    report: &TaskReport,
) -> Option<Refusal> {
    let contract = request.task_contract.as_ref()?;
    let current = request.attempt.as_ref()?;
    let last = contract.acceptance_criteria.len().checked_sub(1)?;
    // A finished request files a late report under looser rules.
    let completed = status == RequestStatus::Completed && !request.status.is_terminal();
    let same_revision = match (&report.basis_revision, &contract.basis_revision) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        _ => false,
    };
    let mut seen = std::collections::HashSet::new();
    let (reason, fix) = if attempt != current.id || report.attempt_id != current.id {
        (
            "attempt_mismatch",
            "attempt and report.attempt_id must both be the attempt.id that ext_get_assignment returns".to_owned(),
        )
    } else if completed && request.status != RequestStatus::Claimed {
        (
            "not_claimed",
            "claim this assignment with ext_claim before a completed result".to_owned(),
        )
    } else if !same_revision {
        (
            "basis_revision_mismatch",
            if contract.basis_revision.is_some() {
                "set report.basis_revision to the attempt.basis_revision that ext_get_assignment returns"
            } else {
                "leave out report.basis_revision: this assignment has none"
            }
            .to_owned(),
        )
    } else if report
        .criteria
        .iter()
        .any(|c| c.criterion > last || !seen.insert(c.criterion))
    {
        (
            "criterion_invalid",
            format!("report.criteria[].criterion is the criterion's index, 0 to {last}, each at most once"),
        )
    } else if completed
        && report
            .criteria
            .iter()
            .any(|c| c.outcome != crate::collaboration::CriterionOutcome::Pass)
    {
        (
            "criterion_not_passed",
            "a completed result needs outcome pass for every criterion; otherwise submit status failed or blocked".to_owned(),
        )
    } else if let Some(bare) = report
        .criteria
        .iter()
        .find(|c| completed && c.evidence.is_empty() && report.evidence.is_empty())
    {
        (
            "evidence_missing",
            format!(
                r#"criterion {} has no evidence; if your summary is the answer, give it {{"kind":"text","locator":"summary"}}"#,
                bare.criterion
            ),
        )
    } else if completed && seen.len() <= last {
        (
            "criterion_missing",
            format!("a completed result reports every criterion, 0 to {last}"),
        )
    } else {
        return None;
    };
    Some(refuse(
        StatusCode::BAD_REQUEST,
        reason,
        format!("{fix}; {NEW_KEY}"),
    ))
}

/// Refuse a report entry that is not a JSON object. serde also reads a
/// struct from an array of its fields in order, which would pass every check
/// here that looks a field up by name.
fn named_fields(entry: &Value) -> Result<(), Refusal> {
    if entry.is_object() {
        return Ok(());
    }
    Err(refuse(
        StatusCode::BAD_REQUEST,
        "report_entry_not_object",
        concat!(
            "every entry of report.criteria and of an evidence list must be a JSON object with named fields, as in ",
            text_report!()
        ),
    ))
}

/// Turn each evidence entry of kind `text` (the submission's own text) into
/// the reference the mailbox stores: an `artifact` whose locator is
/// `submission:summary` or `submission:evidence:N`.
///
/// `text` is not an `EvidenceKind`: reports are stored and cross to other
/// versions, and one that does not know a kind fails to read the whole
/// request. So the kind exists only here, local agents cannot use it, and
/// every stored report keeps the known kinds. It says where the claimed
/// result is, nothing more: like all evidence it is not verified.
fn own_text(report: &mut Value, summary: &str, inline: &[Value]) -> Result<(), Refusal> {
    fn resolve(list: Option<&mut Value>, summary: &str, inline: &[Value]) -> Result<(), Refusal> {
        for item in list.and_then(Value::as_array_mut).into_iter().flatten() {
            named_fields(item)?;
            let locator = item.get("locator").and_then(Value::as_str).unwrap_or("");
            if item.get("kind").and_then(Value::as_str) != Some("text") {
                if locator.trim_start().starts_with(OWN_TEXT_PREFIX) {
                    return Err(refuse(
                        StatusCode::BAD_REQUEST,
                        "evidence_locator_reserved",
                        "a locator cannot start with `submission:`; to point at this submission's own text use kind `text` with locator `summary` or `evidence:N`",
                    ));
                }
                continue;
            }
            let present = match locator.strip_prefix("evidence:") {
                Some(n) => n
                    .parse::<usize>()
                    .ok()
                    .filter(|parsed| parsed.to_string() == n)
                    .and_then(|n| inline.get(n)?.get("text")?.as_str())
                    .is_some_and(|text| !text.trim().is_empty()),
                None => locator == "summary" && !summary.is_empty(),
            };
            if !present {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    "text_evidence_unresolved",
                    "evidence of kind `text` needs locator `summary` with a nonempty summary, or `evidence:N` naming one of this call's inline evidence entries, from 0",
                ));
            }
            if item.get("sha256").is_some() {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    "text_evidence_sha256",
                    "leave out sha256 for evidence of kind `text`",
                ));
            }
            let stored = format!("{OWN_TEXT_PREFIX}{locator}");
            item["kind"] = json!("artifact");
            item["locator"] = json!(stored);
        }
        Ok(())
    }
    resolve(report.get_mut("evidence"), summary, inline)?;
    for criterion in report
        .get_mut("criteria")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        named_fields(criterion)?;
        resolve(criterion.get_mut("evidence"), summary, inline)?;
    }
    Ok(())
}

fn brief(request: &CollaborationRequest) -> Value {
    json!({
        "id": request.id,
        "status": request.status,
        "generation": request.generation(),
        "attempt": request.attempt.as_ref().map(|a| a.id.clone()),
    })
}

#[allow(clippy::too_many_lines)] // one arm per tool, each a check and one keyed op
async fn run(state: &AppState, principal: &ExternalPrincipal, name: &str, args: &Value) -> Outcome {
    let relay = Relay::from_state(state);
    match name {
        "ext_events" => events(&relay, principal, args).await,
        "ext_get_assignment" => {
            let (row, engagement, request) =
                locate(&relay, principal, arg(args, "id")?, &ANY).await?;
            let relayed = relay.store.relayed_answers(&request.id).unwrap_or_default();
            Ok(projection(&row, &engagement, &request, &relayed))
        }
        "ext_claim" => {
            let id = arg(args, "id")?;
            let key = key(args)?;
            let (_, engagement, request) = locate(&relay, principal, id, &RESULT).await?;
            let attempt = request
                .attempt
                .as_ref()
                .map(|a| a.id.clone())
                .ok_or_else(|| {
                    refuse(
                        StatusCode::CONFLICT,
                        "no_attempt",
                        "this request has no attempt to claim",
                    )
                })?;
            let me: Participant = endpoint(&engagement);
            keyed(
                &relay,
                &engagement,
                Action::TextResult,
                "ext_claim",
                key,
                &json!({ "id": id }),
                || async {
                    relay
                        .collaboration
                        .external_claim(&me, id, &attempt, super::engagement_deadline(&engagement))
                        .await
                        .map(|request| brief(&request))
                        .map_err(|e| mailbox_error(&e))
                },
            )
            .await
        }
        "ext_update" => {
            let id = arg(args, "id")?;
            let attempt = arg(args, "attempt")?;
            let key = key(args)?;
            let body = arg(args, "body")?;
            let generation = args
                .get("generation")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    refuse(
                        StatusCode::BAD_REQUEST,
                        "generation_missing",
                        "generation is required (a number, from ext_get_assignment)",
                    )
                })?;
            // The requester nudge is declared, never inferred from prose: only
            // an explicit `question: true` arms the metadata wake for a blocked
            // question. A progress update (default) never wakes anyone.
            let is_question = args
                .get("question")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (_, engagement, _) = locate(&relay, principal, id, &[Action::Converse]).await?;
            fits(
                "the body",
                body.trim(),
                MAX_UPDATE_BYTES,
                "message_too_large",
                "Shorten it, or send it as several updates.",
            )?;
            let me = endpoint(&engagement);
            let payload = json!({ "id": id, "attempt": attempt, "generation": generation, "body": body, "question": is_question });
            keyed(
                &relay,
                &engagement,
                Action::Converse,
                "ext_update",
                key,
                &payload,
                || async {
                    fits_mailbox(
                        "the body",
                        body.trim(),
                        relay.collaboration.max_message_bytes(),
                    )?;
                    relay
                        .collaboration
                        .external_update(
                            &me,
                            id,
                            attempt,
                            generation,
                            body.to_owned(),
                            // The same idempotency key `keyed` dedupes on:
                            // a crash-retry after the row was appended but
                            // before the key was recorded is recognised by B
                            // too, so the update is never appended twice.
                            Some(format!("ext_update:{key}")),
                            is_question,
                            super::engagement_deadline(&engagement),
                        )
                        .await
                        .map(|request| brief(&request))
                        .map_err(|e| mailbox_error(&e))
                },
            )
            .await
        }
        "ext_submit" => Box::pin(submit(&relay, principal, args)).await,
        "ext_message" => {
            let engagement_id = arg(args, "engagement")?;
            let key = key(args)?;
            let body = arg(args, "body")?;
            let engagement = engagement(&relay, principal, engagement_id, &[Action::Converse])?;
            fits(
                "the body",
                body.trim(),
                crate::collaboration::MAX_EXTERNAL_MESSAGE_BYTES,
                "message_too_large",
                "Shorten it, or send it as several messages.",
            )?;
            let key_id = format!("{}:{}:{key}", engagement.id, principal.participant_id);
            keyed(
                &relay,
                &engagement,
                Action::Converse,
                "ext_message",
                key,
                &json!({ "body": body }),
                || async {
                    // Stored behind a label, which the mailbox's cap covers too.
                    let label = endpoint(&engagement)
                        .external
                        .as_ref()
                        .map_or(0, |e| crate::collaboration::external_message_label(e).len());
                    let cap = relay.collaboration.max_message_bytes();
                    fits_mailbox("the body", body.trim(), cap.saturating_sub(label))?;
                    relay
                        .record_message(&engagement, &principal.name, body, &key_id)
                        .await
                        .map(|request| json!({ "id": request.id, "status": request.status }))
                        .map_err(|e| refuse(StatusCode::BAD_REQUEST, "message_refused", e))
                },
            )
            .await
        }
        _ => Err(refuse(
            StatusCode::NOT_FOUND,
            "unknown_tool",
            "unknown tool",
        )),
    }
}

/// Where a caller has read up to: one engagement's `seq`, or each
/// engagement's own. Sequences are per engagement, so no single number can
/// stand for several of them.
enum Cursor {
    Seq(u64),
    Each(serde_json::Map<String, Value>),
}

impl Cursor {
    fn from_args(args: &Value) -> Result<Self, Refusal> {
        let invalid = || {
            refuse(
                StatusCode::BAD_REQUEST,
                "cursor_invalid",
                "after is a whole number, or the `cursor` object of an earlier answer as it was returned",
            )
        };
        match args.get("after") {
            None | Some(Value::Null) => Ok(Self::Seq(0)),
            Some(Value::Object(each)) => each
                .values()
                .all(Value::is_u64)
                .then(|| Self::Each(each.clone()))
                .ok_or_else(invalid),
            Some(value) => value.as_u64().map(Self::Seq).ok_or_else(invalid),
        }
    }

    /// Up to where `engagement` was read; one this cursor does not name has
    /// not been read at all.
    fn of(&self, engagement: &str) -> u64 {
        match self {
            Self::Seq(seq) => *seq,
            Self::Each(each) => each.get(engagement).and_then(Value::as_u64).unwrap_or(0),
        }
    }

    /// What this cursor holds for `open`: nothing else a caller put in it is
    /// ever returned.
    fn kept(&self, open: &[String]) -> serde_json::Map<String, Value> {
        let Self::Each(each) = self else {
            return serde_json::Map::new();
        };
        open.iter()
            .filter_map(|id| Some((id.clone(), json!(each.get(id)?.as_u64()?))))
            .collect()
    }
}

/// The caller's own engagements that are neither revoked nor expired, in a
/// fixed order. Each is still re-checked by [`engagement`] before its feed is
/// read.
fn open_engagements(relay: &Relay, principal: &ExternalPrincipal) -> Vec<String> {
    let at = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut open: Vec<String> = relay
        .external
        .engagements()
        .into_iter()
        .filter(|e| {
            e.participant_id == principal.participant_id
                && e.revoked_at.is_none()
                && e.expires_at > at
        })
        .map(|e| e.id)
        .collect();
    open.sort();
    open
}

/// The cursor to read `feed` from next: the last event's seq, or, when the
/// reader fell behind retention and must re-snapshot, the oldest still
/// retained, so the next poll resumes from live history rather than a gap.
fn next_after(feed: &ExternalFeed, after: u64) -> u64 {
    match feed.events.last() {
        Some(event) => event.seq,
        None if feed.snapshot_needed => feed.oldest_retained.saturating_sub(1),
        None => after,
    }
}

/// `event`, naming its engagement: a seq means nothing without one.
fn named_event(engagement: &str, event: &ExternalEvent) -> Value {
    let mut event = json!(event);
    event["engagement"] = json!(engagement);
    event
}

async fn events(relay: &Relay, principal: &ExternalPrincipal, args: &Value) -> Outcome {
    let after = Cursor::from_args(args)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(64, |l| usize::try_from(l.clamp(1, 256)).unwrap_or(64));
    let open = open_engagements(relay, principal);
    let named = args.get("engagement").and_then(Value::as_str);
    let id = match (named, open.as_slice()) {
        (Some(id), _) => id,
        (None, [one]) => one,
        (None, []) => {
            return Err(refuse(
                StatusCode::CONFLICT,
                "no_open_engagement",
                "you are connected, but have no open engagement: the owner has not given you work yet. Nothing is wrong with your sign-in; the owner opens one in Tend, or an agent there asks for you by @name",
            ))
        }
        (None, many) => return all_events(relay, principal, many, &after, limit).await,
    };
    let engagement = engagement(relay, principal, id, &ANY)?;
    let after_here = after.of(&engagement.id);
    let feed = relay
        .collaboration
        .external_events(&endpoint(&engagement), after_here, limit)
        .await
        .map_err(|e| mailbox_error(&e))?;
    let next = next_after(&feed, after_here);
    let mut cursor = after.kept(&open);
    cursor.insert(engagement.id.clone(), json!(next));
    Ok(json!({
        "engagement": engagement.id,
        "events": feed.events.iter().map(|e| named_event(&engagement.id, e)).collect::<Vec<_>>(),
        "next_after": next,
        // The same position in the form that still works once a second
        // engagement opens.
        "cursor": cursor,
        // The reader's cursor fell behind pruning: some events are gone, so it
        // should re-read current state (ext_get_assignment) rather than trust
        // a contiguous feed. `latest_seq` is where the feed now stands.
        "snapshot_needed": feed.snapshot_needed,
        "latest_seq": feed.latest_seq,
    }))
}

/// `ext_events` over every open engagement of the caller, oldest first.
///
/// Each engagement keeps its own position in `cursor`. Only a prefix of each
/// feed is ever returned, and its position moves only past what was returned
/// here, so nothing is skipped or repeated whatever `limit` cuts, and an
/// engagement that opens later starts at its first event.
async fn all_events(
    relay: &Relay,
    principal: &ExternalPrincipal,
    open: &[String],
    after: &Cursor,
    limit: usize,
) -> Outcome {
    if matches!(after, Cursor::Seq(seq) if *seq > 0) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "cursor_ambiguous",
            format!(
                "you now have several open engagements, and a number is a position in only one of them. Pass the `cursor` object of your last answer as `after`; or `engagement` with the number, one of {}; or leave `after` out to read all of them from the start",
                open.join(", ")
            ),
        ));
    }
    let mut cursor = after.kept(open);
    let mut feeds = Vec::new();
    let mut not_read = Vec::new();
    let mut refused = None;
    for id in open {
        let engagement = match engagement(relay, principal, id, &ANY) {
            Ok(engagement) => engagement,
            // Closed since it was listed: it is no longer the caller's.
            Err(refusal) if matches!(refusal.reason, "engagement_closed" | "not_found") => {
                cursor.remove(id);
                refused = Some(refusal);
                continue;
            }
            // Its position stays, so it resumes there once it can be read.
            Err(refusal) => {
                not_read.push(json!({ "engagement": id, "reason": refusal.reason }));
                refused = Some(refusal);
                continue;
            }
        };
        let from = after.of(id);
        let feed = relay
            .collaboration
            .external_events(&endpoint(&engagement), from, limit)
            .await
            .map_err(|e| mailbox_error(&e))?;
        feeds.push((id, from, feed));
    }
    if let (true, Some(refusal)) = (feeds.is_empty(), refused) {
        return Err(refusal);
    }
    // Merge by time, always taking a feed's first event left, so what is
    // taken from each is a prefix even if a clock went backwards.
    let mut taken = vec![0; feeds.len()];
    let mut events = Vec::new();
    while events.len() < limit {
        let Some((n, event)) = feeds
            .iter()
            .enumerate()
            .filter_map(|(n, (_, _, feed))| Some((n, feed.events.get(taken[n])?)))
            .min_by_key(|(_, event)| event.at)
        else {
            break;
        };
        events.push(named_event(feeds[n].0, event));
        taken[n] += 1;
    }
    let mut engagements = Vec::new();
    for ((id, from, mut feed), taken) in feeds.into_iter().zip(taken) {
        feed.events.truncate(taken);
        let next = next_after(&feed, from);
        cursor.insert(id.clone(), json!(next));
        engagements.push(json!({
            "engagement": id,
            "next_after": next,
            "snapshot_needed": feed.snapshot_needed,
            "latest_seq": feed.latest_seq,
        }));
    }
    let snapshot_needed = engagements.iter().any(|e| e["snapshot_needed"] == true);
    let mut out = json!({
        "events": events,
        "next_after": cursor,
        "cursor": cursor,
        "snapshot_needed": snapshot_needed,
        "engagements": engagements,
    });
    if !not_read.is_empty() {
        out["not_read"] = json!(not_read);
    }
    Ok(out)
}

#[allow(clippy::too_many_lines)] // argument checks, inline evidence, then one keyed op
async fn submit(relay: &Relay, principal: &ExternalPrincipal, args: &Value) -> Outcome {
    let id = arg(args, "id")?;
    let attempt = arg(args, "attempt")?;
    let key = key(args)?;
    let status = match args
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed")
    {
        "completed" => RequestStatus::Completed,
        "failed" => RequestStatus::Failed,
        "blocked" => RequestStatus::Blocked,
        _ => {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "status_invalid",
                "status is completed, failed or blocked",
            ))
        }
    };
    let summary = args
        .get("summary")
        .and_then(Value::as_str)
        .filter(|summary| !summary.trim().is_empty())
        .unwrap_or("");
    // Whitespace around it is not counted: the mailbox limits what is stored.
    fits(
        "the summary",
        summary.trim(),
        MAX_SUMMARY_BYTES,
        "summary_too_large",
        &format!("Shorten it, or put the rest in `evidence` (up to {MAX_EVIDENCE_ITEMS} entries of {MAX_EVIDENCE_BYTES} bytes, {MAX_EVIDENCE_TOTAL} in all)."),
    )?;
    let evidence = args
        .get("evidence")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if evidence.len() > MAX_EVIDENCE_ITEMS {
        return Err(refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            "inline_evidence_too_large",
            format!("at most {MAX_EVIDENCE_ITEMS} inline evidence entries"),
        ));
    }
    let mut body = if summary.is_empty() {
        "Result submitted.".to_owned()
    } else {
        summary.to_owned()
    };
    let mut total = 0;
    // Text already in the body, and what to call it: a client that gives its
    // answer as the summary and again as evidence has the requester read it
    // once. The entry keeps its number and label, which locators point at.
    // The mailbox drops what blanks a reply opens with, so a summary that
    // opens with some is not shown exactly: such an entry is shown in full.
    let mut given = Vec::new();
    if !summary.is_empty() && !summary.starts_with(char::is_whitespace) {
        given.push((summary, "the summary".to_owned()));
    }
    for (n, item) in evidence.iter().enumerate() {
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let text = item.get("text").and_then(Value::as_str).unwrap_or("");
        fits(
            &format!("evidence {n}'s text"),
            text,
            MAX_EVIDENCE_BYTES,
            "inline_evidence_too_large",
            &format!("Split it over more entries (up to {MAX_EVIDENCE_ITEMS}, {MAX_EVIDENCE_TOTAL} bytes in all)."),
        )?;
        if label.is_empty() || text.is_empty() || label.len() > 128 {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "inline_evidence_invalid",
                "evidence entries need a label (≤128 bytes) and text",
            ));
        }
        total += text.len();
        if total > MAX_EVIDENCE_TOTAL {
            return Err(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "inline_evidence_too_large",
                format!("inline evidence is limited to {MAX_EVIDENCE_TOTAL} bytes in all, and entries 0 to {n} have {total}; a Korean, Japanese or Chinese character takes 3 or 4. Shorten it."),
            ));
        }
        let _ = write!(body, "\n\n[inline evidence {n}: {label}]\n");
        if let Some((_, first)) = given.iter().find(|(seen, _)| *seen == text) {
            let _ = write!(body, "(the same text as {first})");
        } else {
            body.push_str(text);
            given.push((text, format!("inline evidence {n}")));
        }
    }
    let mut report = args
        .get("report")
        .filter(|report| report.is_object())
        .cloned()
        .ok_or_else(|| {
            refuse(
                StatusCode::BAD_REQUEST,
                "report_missing",
                concat!("report is required, as a JSON object like ", text_report!()),
            )
        })?;
    own_text(&mut report, summary, &evidence)?;
    let report = TaskReport::from_input(report).map_err(|e| {
        refuse(
            StatusCode::BAD_REQUEST,
            "report_shape",
            format!(
                "report is not a valid report: {e}. It looks like {}",
                text_report!()
            ),
        )
    })?;
    let (_, engagement, request) = locate(relay, principal, id, &[Action::TextResult]).await?;
    // The generation is required and taken as given: the participant must say
    // which generation it worked against, so a report prepared before an
    // intervening answer is fenced out by external_submit rather than silently
    // accepted against the newer thread. No fallback to the current generation.
    let generation = args
        .get("generation")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            refuse(
                StatusCode::BAD_REQUEST,
                "generation_missing",
                "generation is required (the one you worked against, from ext_get_assignment)",
            )
        })?;
    let me = endpoint(&engagement);
    // The key covers the generation the caller named, so a retry replays only
    // when it carries the same generation.
    // Whitespace around the summary does not make a retry another request
    // (docs/REMOTE_MCP.md); the first submission stands as it was shown.
    let payload = json!({
        "id": id, "attempt": attempt, "generation": generation, "status": status,
        "summary": summary.trim(), "report": args.get("report"), "evidence": evidence,
    });
    keyed(
        relay,
        &engagement,
        Action::TextResult,
        "ext_submit",
        key,
        &payload,
        || async {
            // The mailbox caps the answer and its report together.
            fits_mailbox(
                "the summary, evidence and report together",
                &format!("{}{}", body.trim(), json!(report)),
                relay.collaboration.max_message_bytes(),
            )?;
            Box::pin(relay.collaboration.external_submit(
                &me,
                id,
                attempt,
                generation,
                status,
                body,
                report.clone(),
                super::engagement_deadline(&engagement),
            ))
            .await
            .map(|request| brief(&request))
            .map_err(|e| {
                matches!(
                    e,
                    crate::collaboration::CollaborationError::InvalidTaskContract(_)
                )
                .then(|| report_refusal(&request, attempt, status, &report))
                .flatten()
                .unwrap_or_else(|| mailbox_error(&e))
            })
        },
    )
    .await
}

const INVALID: &str = "<invalid>";

/// Whether `text` is `prefix`, then an id as [`uuid`] writes it.
fn is_uuid_id(text: &str, prefix: &str, suffix: &str, simple: bool) -> bool {
    let Some(middle) = text
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
    else {
        return false;
    };
    uuid::Uuid::parse_str(middle).is_ok_and(|id| {
        middle
            == if simple {
                id.simple().to_string()
            } else {
                id.hyphenated().to_string()
            }
    })
}

/// Whether `text` is a counted request id: `req_<nanos>_<n>` or
/// `xreq_<nanos>_<n>_x`, both numbers in hex.
fn is_counted_id(text: &str) -> bool {
    let hex = |part: &str| {
        (1..=16).contains(&part.len())
            && part
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    text.strip_prefix("xreq_")
        .and_then(|rest| rest.strip_suffix("_x"))
        .or_else(|| text.strip_prefix("req_"))
        .and_then(|rest| rest.split_once('_'))
        .is_some_and(|(nanos, n)| hex(nanos) && hex(n))
}

/// Whether `value` has the exact shape Tend gives the ids of `field`.
fn is_issued_id(field: &str, value: &str) -> bool {
    match field {
        "id" => {
            is_uuid_id(value, "xdispatch-", "-x", false)
                || is_uuid_id(value, "dispatch-", "", false)
                || is_counted_id(value)
        }
        "engagement" => is_uuid_id(value, "engagement_", "", true),
        "attempt" => is_uuid_id(value, "", "", false),
        _ => false,
    }
}

/// A client's idempotency key, as the audit line shows it: enough to tell a
/// retry from a new call, never the key, which may be any text.
fn key_fingerprint(principal: &ExternalPrincipal, key: &str) -> String {
    fingerprint(&format!("tend:ext-key:{}:{key}", principal.participant_id))
}

/// A short digest that tells two values apart without holding either.
pub(in crate::dashboard) fn fingerprint(text: &str) -> String {
    let mut hex = super::sha256_hex(text);
    hex.truncate(12);
    hex
}

/// What a call names, for its audit line. A client can put anything
/// anywhere, so only the fields `tool` takes are looked at, an id is kept
/// only in the exact shape Tend issues, the idempotency key only as
/// [`key_fingerprint`], and anything else is a constant.
fn target(principal: &ExternalPrincipal, tool: &Tool, args: &Value) -> Value {
    let schema = (tool.schema)();
    let mut out = serde_json::Map::new();
    for field in ["id", "engagement", "attempt", "key", "generation", "after"] {
        if schema["properties"].get(field).is_none() {
            continue;
        }
        let Some(value) = args.get(field) else {
            continue;
        };
        let shown = match (field, value) {
            // A cursor over several engagements: that it was one, not its keys.
            ("after", Value::Object(_)) => Some(json!("cursor")),
            ("generation" | "after", value) => value.as_u64().map(|n| json!(n)),
            ("key", Value::String(key)) => {
                out.insert(
                    "key_fingerprint".to_owned(),
                    json!(key_fingerprint(principal, key)),
                );
                continue;
            }
            (_, Value::String(id)) if is_issued_id(field, id) => Some(json!(id)),
            _ => None,
        };
        out.insert(field.to_owned(), shown.unwrap_or_else(|| json!(INVALID)));
    }
    Value::Object(out)
}

/// One `mcp_tool` audit line for an external participant. `reason` is why a
/// refused call was refused: a fixed code, never the message (which may
/// quote what the caller sent).
pub(in crate::dashboard) async fn audit(
    state: &AppState,
    principal: &ExternalPrincipal,
    tool: Option<&str>,
    args: &Value,
    status: StatusCode,
    reason: Option<&'static str>,
) {
    // An unknown name is the caller's text, so it is not kept.
    let known = tool.and_then(|name| TOOLS.iter().find(|known| known.name == name));
    let shown = tool.map(|_| known.map_or("<unknown>", |known| known.name));
    let named = known.map_or_else(|| json!({}), |known| target(principal, known, args));
    let mut entry = json!({
        "by": format!("external:{}", principal.name),
        "account": match &principal.via_device {
            Some(device) => json!({
                "credential": "device", "device": device,
                "participant": principal.participant_id,
            }),
            None => json!({ "credential": "external", "participant": principal.participant_id }),
        },
        "action": "mcp_tool", "tool": shown,
        "target": named, "status": status.as_u16(),
    });
    if let Some(reason) = reason {
        entry["reason"] = json!(reason);
    }
    crate::dashboard::devices::audit_entry(state, entry).await;
}

/// Run one `ext_*` tool and audit it; `None` for a tool that does not exist
/// (every device tool included).
pub(in crate::dashboard) async fn call(
    state: &AppState,
    principal: &ExternalPrincipal,
    name: &str,
    args: &Value,
) -> Option<Value> {
    let tool = TOOLS.iter().find(|tool| tool.name == name)?;
    let outcome = if args.is_object() {
        Box::pin(run(state, principal, tool.name, args)).await
    } else {
        Err(refuse(
            StatusCode::BAD_REQUEST,
            "arguments_invalid",
            "arguments must be an object",
        ))
    };
    let (status, reason, value) = match outcome {
        Ok(value) => (StatusCode::OK, None, value),
        Err(Refusal {
            status,
            reason,
            message,
        }) => (
            status,
            Some(reason),
            json!({ "status": status.as_u16(), "error": message }),
        ),
    };
    audit(state, principal, Some(tool.name), args, status, reason).await;
    Some(envelope(&value, reason.is_some()))
}
