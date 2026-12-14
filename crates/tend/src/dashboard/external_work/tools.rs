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
//! | `ext_events(after, engagement?)` | a live engagement | `external_events` |
//! | `ext_get_assignment(id)` | a live engagement | read, projected to allowed fields |
//! | `ext_claim(id, key)` | `text_result` or `patch` | `external_claim` |
//! | `ext_update(id, attempt, generation, key, body)` | `converse` | `external_update` |
//! | `ext_submit(id, attempt, key, report, …)` | `text_result` | `external_submit` |
//! | `ext_message(engagement, key, body)` | `converse` | a question to the owner |
//!
//! Mutations take a key: a retry with the same key and payload returns the
//! first result, the same key with another payload is a conflict
//! ([`External::remember_mutation`]). Every call is one audit line with ids
//! and status, never a body.
use super::super::external::{Action, Engagement, EngagementError, ExternalPrincipal, Mutation};
use super::{endpoint, is_local, relay_console, Payload, Relay};
use crate::collaboration::{CollaborationRequest, Participant, RequestStatus, TaskReport};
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
const MAX_KEY_CHARS: usize = 128;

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

const TOOLS: &[Tool] = &[
    Tool {
        name: "ext_events",
        title: "Read your events",
        description: "Your event feed for one engagement (dispatched, claimed, updated, submitted, cancelled, replied), oldest first, after the cursor you pass. Each event names a request id; read it with ext_get_assignment. Poll this; nothing is pushed.",
        read_only: true,
        schema: || json!({ "type": "object", "properties": {
            "after": { "type": "integer", "minimum": 0, "description": "The highest seq you have seen; 0 for everything." },
            "engagement": { "type": "string", "description": "Which engagement; needed only when you have more than one open." },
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
        description: "A progress note or a question on an assignment. Pass the attempt and the generation from ext_get_assignment; an update against an older generation is refused (read again first). Set `question` true when the update asks the requester something that blocks progress — only then is an idle requester nudged; a plain progress note never wakes anyone. The requester's answer arrives as an updated event.",
        read_only: false,
        schema: || json!({ "type": "object", "required": ["id", "attempt", "generation", "key", "body"], "properties": {
            "id": { "type": "string" }, "attempt": { "type": "string" },
            "generation": { "type": "integer", "minimum": 0 }, "key": key_schema(),
            "body": { "type": "string", "minLength": 1, "maxLength": 8192 },
            "question": { "type": "boolean", "default": false, "description": "True if this update is a question that blocks progress." },
        }, "additionalProperties": false }),
    },
    Tool {
        name: "ext_submit",
        title: "Submit a result",
        description: "Your result for an attempt: a status, a short summary, a TaskReport (each acceptance criterion's outcome and evidence) and optional inline evidence (short text log excerpts, at most 8 of 4 KiB, 8 KiB in all). A completed result needs every criterion passed with evidence. Uploads (patches, files) are not available yet.",
        read_only: false,
        schema: || json!({ "type": "object", "required": ["id", "attempt", "key", "generation", "report"], "properties": {
            "id": { "type": "string" }, "attempt": { "type": "string" }, "key": key_schema(),
            "generation": { "type": "integer", "minimum": 0, "description": "The generation you worked against (from ext_get_assignment). A stale generation is refused — read again first." },
            "status": { "enum": ["completed", "failed", "blocked"], "default": "completed" },
            "summary": { "type": "string", "maxLength": MAX_SUMMARY_BYTES },
            "report": crate::collaboration::task_report_schema(),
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
        description: "A message to the person who engaged you, outside any assignment. Their answer arrives as a replied event; read it with ext_get_assignment on the returned id.",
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

type Outcome = Result<Value, (StatusCode, String)>;

fn refuse(status: StatusCode, message: impl Into<String>) -> (StatusCode, String) {
    (status, message.into())
}

fn envelope(content: &Value, error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": content.to_string() }],
        "structuredContent": content,
        "isError": error,
    })
}

fn arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, (StatusCode, String)> {
    args.get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, format!("{name} is required")))
}

fn key(args: &Value) -> Result<&str, (StatusCode, String)> {
    let key = arg(args, "key")?;
    if key.chars().count() > MAX_KEY_CHARS || key.chars().any(char::is_control) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "key must be 1 to 128 characters without control characters",
        ));
    }
    Ok(key)
}

fn engagement_error(error: &EngagementError) -> (StatusCode, String) {
    match error {
        EngagementError::Unknown => {
            refuse(StatusCode::NOT_FOUND, "no such engagement or assignment")
        }
        EngagementError::Closed => refuse(
            StatusCode::UNAUTHORIZED,
            "the engagement is revoked or expired",
        ),
        EngagementError::ActionNotAllowed => refuse(
            StatusCode::FORBIDDEN,
            "the engagement does not allow this action",
        ),
        EngagementError::Unreadable => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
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
) -> Result<Engagement, (StatusCode, String)> {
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
) -> Result<(super::store::Row, Engagement, CollaborationRequest), (StatusCode, String)> {
    let missing = || refuse(StatusCode::NOT_FOUND, "no such engagement or assignment");
    let row = relay
        .store
        .by_request(request_id)
        .map_err(|_| {
            refuse(
                StatusCode::SERVICE_UNAVAILABLE,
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
        .map_err(|error| {
            if mailbox_unavailable(&error) {
                refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the mailbox is unavailable; try again",
                )
            } else {
                missing()
            }
        })?;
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
            // A stored result that does not read is no result to replay.
            let mut value: Value = serde_json::from_str(&result).map_err(|error| {
                tracing::warn!(%error, tool, "a recorded result does not read");
                refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "this call's recorded result cannot be read right now",
                )
            })?;
            value["replayed"] = json!(true);
            Ok(value)
        }
        Mutation::InFlight => Err(refuse(
            StatusCode::CONFLICT,
            "an earlier call with this key is still running; retry shortly",
        )),
        Mutation::Conflict => Err(refuse(
            StatusCode::CONFLICT,
            "that key was already used with other arguments",
        )),
        Mutation::Rejected => Err(refuse(
            StatusCode::BAD_REQUEST,
            "the idempotency key is too long, or this engagement has too many keys",
        )),
        Mutation::Closed => Err(refuse(
            // The engagement died (revoked or expired) between authorization and
            // the key reservation: A refuses to reserve or resurrect a key for a
            // dead engagement, so this slow call stops here rather than running.
            StatusCode::UNAUTHORIZED,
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

/// The mailbox could not be read or written now (retryable), as opposed to
/// a definitive answer about the request.
fn mailbox_unavailable(error: &crate::collaboration::CollaborationError) -> bool {
    use crate::collaboration::CollaborationError as E;
    matches!(
        error,
        E::Unavailable(_)
            | E::Disabled
            | E::Persistence(_)
            | E::InvalidSnapshot(_)
            | E::Database(_)
            | E::UnsupportedSchema(_)
    )
}

fn mailbox_error(error: &crate::collaboration::CollaborationError) -> (StatusCode, String) {
    use crate::collaboration::CollaborationError as E;
    let status = match error {
        _ if mailbox_unavailable(error) => StatusCode::SERVICE_UNAVAILABLE,
        E::NotFound(_) | E::NotParticipant(_) => StatusCode::NOT_FOUND,
        E::Changed { .. } | E::AlreadyTerminal(_) => StatusCode::CONFLICT,
        E::MessageTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::BAD_REQUEST,
    };
    refuse(status, error.to_string())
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
            let relayed = relay.store.relayed_answers(&request.id).map_err(|error| {
                tracing::warn!(%error, request = %request.id, "the relayed answers could not be read");
                refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "this assignment's answers cannot be read right now; try again",
                )
            })?;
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
                    refuse(StatusCode::CONFLICT, "this request has no attempt to claim")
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
                .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "generation is required"))?;
            // The requester nudge is declared, never inferred from prose: only
            // an explicit `question: true` arms the metadata wake for a blocked
            // question. A progress update (default) never wakes anyone.
            let is_question = args
                .get("question")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (_, engagement, _) = locate(&relay, principal, id, &[Action::Converse]).await?;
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
            let key_id = format!("{}:{}:{key}", engagement.id, principal.participant_id);
            keyed(
                &relay,
                &engagement,
                Action::Converse,
                "ext_message",
                key,
                &json!({ "body": body }),
                || async {
                    relay
                        .record_message(&engagement, &principal.name, body, &key_id)
                        .await
                        .map(|request| json!({ "id": request.id, "status": request.status }))
                        .map_err(|e| refuse(StatusCode::BAD_REQUEST, e))
                },
            )
            .await
        }
        _ => Err(refuse(StatusCode::NOT_FOUND, "unknown tool")),
    }
}

async fn events(relay: &Relay, principal: &ExternalPrincipal, args: &Value) -> Outcome {
    let after = args.get("after").and_then(Value::as_u64).unwrap_or(0);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(64, |l| usize::try_from(l.clamp(1, 256)).unwrap_or(64));
    let engagement_id = if let Some(id) = args.get("engagement").and_then(Value::as_str) {
        id.to_owned()
    } else {
        {
            let at = time::OffsetDateTime::now_utc().unix_timestamp();
            let open: Vec<String> = relay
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
            match open.as_slice() {
                [one] => one.clone(),
                [] => {
                    return Err(refuse(
                        StatusCode::UNAUTHORIZED,
                        "you have no open engagement",
                    ))
                }
                many => {
                    return Err(refuse(
                        StatusCode::BAD_REQUEST,
                        format!("name the engagement: one of {}", many.join(", ")),
                    ))
                }
            }
        }
    };
    let engagement = engagement(relay, principal, &engagement_id, &ANY)?;
    let feed = relay
        .collaboration
        .external_events(&endpoint(&engagement), after, limit)
        .await
        .map_err(|e| mailbox_error(&e))?;
    // The cursor to poll from next is the last event's seq, or — when the
    // reader fell behind retention and must re-snapshot — the oldest still
    // retained, so the next poll resumes from live history rather than a gap.
    let next = feed.events.last().map_or_else(
        || {
            if feed.snapshot_needed {
                feed.oldest_retained.saturating_sub(1)
            } else {
                after
            }
        },
        |event| event.seq,
    );
    Ok(json!({
        "engagement": engagement.id,
        "events": feed.events,
        "next_after": next,
        // The reader's cursor fell behind pruning: some events are gone, so it
        // should re-read current state (ext_get_assignment) rather than trust
        // a contiguous feed. `latest_seq` is where the feed now stands.
        "snapshot_needed": feed.snapshot_needed,
        "latest_seq": feed.latest_seq,
    }))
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
                "status is completed, failed or blocked",
            ))
        }
    };
    let report = args
        .get("report")
        .cloned()
        .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "report is required"))
        .and_then(|report| {
            TaskReport::from_input(report).map_err(|e| refuse(StatusCode::BAD_REQUEST, e))
        })?;
    let summary = args
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if summary.len() > MAX_SUMMARY_BYTES {
        return Err(refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("summary is longer than {MAX_SUMMARY_BYTES} bytes"),
        ));
    }
    let evidence = args
        .get("evidence")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if evidence.len() > MAX_EVIDENCE_ITEMS {
        return Err(refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("at most {MAX_EVIDENCE_ITEMS} inline evidence entries"),
        ));
    }
    let mut body = if summary.is_empty() {
        "Result submitted.".to_owned()
    } else {
        summary.to_owned()
    };
    let mut total = 0;
    for (n, item) in evidence.iter().enumerate() {
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let text = item.get("text").and_then(Value::as_str).unwrap_or("");
        if label.is_empty()
            || text.is_empty()
            || label.len() > 128
            || text.len() > MAX_EVIDENCE_BYTES
        {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                format!(
                    "evidence entries need a label (≤128) and text (≤{MAX_EVIDENCE_BYTES} bytes)"
                ),
            ));
        }
        total += text.len();
        if total > MAX_EVIDENCE_TOTAL {
            return Err(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("inline evidence is limited to {MAX_EVIDENCE_TOTAL} bytes in all"),
            ));
        }
        let _ = write!(body, "\n\n[inline evidence {n}: {label}]\n{text}");
    }
    let (_, engagement, _request) = locate(relay, principal, id, &[Action::TextResult]).await?;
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
                "generation is required (the one you worked against, from ext_get_assignment)",
            )
        })?;
    let me = endpoint(&engagement);
    // The key covers the generation the caller named, so a retry replays only
    // when it carries the same generation.
    let payload = json!({
        "id": id, "attempt": attempt, "generation": generation, "status": status,
        "summary": summary, "report": args.get("report"), "evidence": evidence,
    });
    keyed(
        relay,
        &engagement,
        Action::TextResult,
        "ext_submit",
        key,
        &payload,
        || async {
            Box::pin(relay.collaboration.external_submit(
                &me,
                id,
                attempt,
                generation,
                status,
                body,
                report,
                super::engagement_deadline(&engagement),
            ))
            .await
            .map(|request| brief(&request))
            .map_err(|e| mailbox_error(&e))
        },
    )
    .await
}

/// The identifiers a call names, for its audit line: only these keys,
/// bounded, never a body.
fn target(args: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ["id", "engagement", "attempt", "key", "generation", "after"] {
        let Some(value) = args.get(key) else { continue };
        let shown = match value {
            Value::String(text)
                if text.chars().count() <= 200 && !text.chars().any(char::is_control) =>
            {
                json!(text)
            }
            Value::Number(n) => json!(n),
            _ => json!("<invalid>"),
        };
        out.insert(key.to_owned(), shown);
    }
    Value::Object(out)
}

/// One `mcp_tool` audit line for an external participant.
pub(in crate::dashboard) async fn audit(
    state: &AppState,
    principal: &ExternalPrincipal,
    tool: Option<&str>,
    args: &Value,
    status: StatusCode,
) {
    let tool = tool.map(|name| {
        if name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            name.to_owned()
        } else {
            "<invalid>".to_owned()
        }
    });
    crate::dashboard::devices::audit_entry(
        state,
        json!({
            "by": format!("external:{}", principal.name),
            "account": match &principal.via_device {
                Some(device) => json!({
                    "credential": "device", "device": device,
                    "participant": principal.participant_id,
                }),
                None => json!({ "credential": "external", "participant": principal.participant_id }),
            },
            "action": "mcp_tool", "tool": tool,
            "target": target(args), "status": status.as_u16(),
        }),
    )
    .await;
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
            "arguments must be an object",
        ))
    };
    let (status, value, error) = match outcome {
        Ok(value) => (StatusCode::OK, value, false),
        Err((status, message)) => (
            status,
            json!({ "status": status.as_u16(), "error": message }),
            true,
        ),
    };
    audit(state, principal, Some(tool.name), args, status).await;
    Some(envelope(&value, error))
}
