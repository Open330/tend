//! Transport observations, separate from the recipient's declared work result.
use serde_json::{json, Value};
use std::borrow::Cow;
use tend::collaboration::turn_offer::{PointerHold, PointerHoldReason};
use tend::collaboration::{CollaborationRequest, Participant, RequestStatus};
use time::OffsetDateTime;

pub(crate) mod recovery;

/// Escape terminal control characters in untrusted text so it cannot move the
/// cursor, rewrite the operator's screen, or inject escape sequences. Printable
/// characters, plus `\n` and `\t`, pass through; every other control character
/// (C0, DEL, and the C1 range) is rendered as a visible `\xNN` / `\u{NN}`
/// escape. Applied to any external participant's body before it reaches a
/// terminal, in both the plain-text and JSON CLI output paths.
pub(crate) fn sanitize_terminal(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {
                let code = c as u32;
                if code <= 0xff {
                    let _ = write!(out, "\\x{code:02x}");
                } else {
                    let _ = write!(out, "\\u{{{code:x}}}");
                }
            }
            // Line separators and direction overrides reorder what is read.
            c @ ('\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}') => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn endpoint(participant: &Participant) -> Value {
    let mut value = json!({"pane": participant.pane, "agent_kind": participant.agent_kind,
        "agent_session_id": participant.agent_session_id,
        "room": participant.room, "socket": participant.socket});
    if let Some(alias) = &participant.alias {
        value["alias"] = json!(alias);
    }
    if !participant.roles.is_empty() {
        value["roles"] = json!(participant.roles);
    }
    value
}

fn delivery_state(request: &CollaborationRequest) -> &'static str {
    match request.status {
        RequestStatus::Queued if request.review_held() => "held",
        RequestStatus::Queued => "queued",
        RequestStatus::Cancelled => "cancelled",
        RequestStatus::Expired => "expired",
        _ if request.reply.is_some() => "reply_received",
        RequestStatus::Completed if !request.expects_reply => "delivered",
        status if status.is_terminal() => "closed",
        _ => "claimed",
    }
}

fn execution_state(request: &CollaborationRequest) -> Option<&'static str> {
    request.observes_execution().then(|| {
        let observation = request.execution_observation.as_deref();
        if observation.is_some_and(|observed| observed.pending_approval_request_id.is_some()) {
            "awaiting_operator_approval"
        } else if observation.and_then(|observed| observed.recipient_state)
            == Some(tend::event::AgentState::Working)
        {
            "recipient_working"
        } else {
            "unverified"
        }
    })
}

fn has_turn_offer(request: &CollaborationRequest) -> bool {
    request.turn_offer.as_ref().is_some_and(|offer| {
        offer.first_offer_at.is_some()
            || offer.last_stop_offer_at.is_some()
            || offer.last_prompt_offer_at.is_some()
    })
}

pub(crate) fn primary_turn_hint(request: &CollaborationRequest) -> Cow<'static, str> {
    primary_turn_hint_at(request, OffsetDateTime::now_utc())
}

fn primary_turn_hint_at(request: &CollaborationRequest, now: OffsetDateTime) -> Cow<'static, str> {
    held_hint(request, now).map_or_else(|| primary_turn_wait_hint(request).into(), Cow::Owned)
}

/// [`REGISTRATION_HINT`], or why the pointer that would register the pane
/// is held back.
pub(crate) fn registration_hint(request: &CollaborationRequest) -> Cow<'static, str> {
    registration_hint_at(request, OffsetDateTime::now_utc())
}

fn registration_hint_at(request: &CollaborationRequest, now: OffsetDateTime) -> Cow<'static, str> {
    held_hint(request, now).map_or(Cow::Borrowed(REGISTRATION_HINT), |hint| {
        Cow::Owned(format!(
            "The addressed pane's agent has not registered a session yet. {hint}"
        ))
    })
}

/// The sender-facing text for a recorded pointer hold, timed against `now`.
fn held_hint(request: &CollaborationRequest, now: OffsetDateTime) -> Option<String> {
    let hold = pointer_hold(request)?;
    let reason = PointerHoldReason::parse(&hold.reason)
        .map_or("a delivery check refused it", PointerHoldReason::describe);
    Some(format!(
        "Queued {}. Tend has not typed its claim-by-id pointer into the primary: {reason} (for {}). Tend retries while the primary is idle; its next turn end or prompt also offers it. Do not resend it.",
        elapsed(request.created_at, now),
        elapsed(hold.since, now),
    ))
}

/// [`primary_turn_hint`] without a recorded pointer hold.
fn primary_turn_wait_hint(request: &CollaborationRequest) -> &'static str {
    if request.notified_at.is_some() {
        "Tend attempted its one claim-by-id pointer into the idle primary (or the primary was notified); delivery is unverified and a claim is still pending. Do not resend it."
    } else if has_turn_offer(request) {
        "The primary hook recorded an offer. A claim is still pending. Do not resend it."
    } else if request.user_authorized {
        "Waiting for the primary's turn to end or its next prompt; once it sits idle, or stopped on an API error, at an empty prompt, Tend types one claim-by-id pointer. Do not resend it."
    } else {
        "Waiting for the primary's turn to end or its next prompt. Do not resend it."
    }
}

/// The daemon's latest reason for holding back a queued user-authorized
/// request's idle-primary pointer, while it is the newest observation: a
/// hook offer recorded after it supersedes it.
fn pointer_hold(request: &CollaborationRequest) -> Option<&PointerHold> {
    let offer = request.turn_offer.as_ref()?;
    offer
        .pointer_hold
        .as_ref()
        .filter(|hold| offer.latest_offer_at().is_none_or(|at| hold.since > at))
        .filter(|_| request.user_authorized && request.notified_at.is_none())
}

/// `1m35s` since `at` (never negative).
fn elapsed(at: OffsetDateTime, now: OffsetDateTime) -> String {
    let secs = held_secs(at, now);
    match (secs / 3600, secs % 3600 / 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

fn held_secs(at: OffsetDateTime, now: OffsetDateTime) -> u64 {
    u64::try_from((now - at).whole_seconds()).unwrap_or(0)
}

/// Queued for a non-Worker pane whose agent has not registered a session
/// (`pending-pane:`/`pending-launch:` placeholder). Such a recipient has no
/// session hook yet, so a primary turn boundary or a by-ID acceptance cannot
/// happen until registration. Workers keep their ordinary wake stages.
pub(crate) fn awaits_registration(request: &CollaborationRequest) -> bool {
    request.status == RequestStatus::Queued
        && !request.to.console
        && !request.to.is_external()
        && !request.to.accepts_peer_work()
        && tend::collaboration::is_pending_session(&request.to.agent_session_id)
}

/// Recovery marked this original `worker_launch_closed`: a wake was typed or
/// part-way into a worker launch that then closed before anyone claimed it.
pub(crate) fn launch_closed_after_wake(request: &CollaborationRequest) -> bool {
    request.peer_interrupted() && recovery::launch_closed(request)
}

pub(crate) const NOTICE_HINT: &str = "One-way notice queued for receipt. No reply is expected. Do not wait, resend or start a worker.";
pub(crate) const LAUNCH_CLOSED_AFTER_WAKE_HINT: &str = "The worker launch closed after delivery began and before any claim; delivery is uncertain. Inspect the work (pane output, branch, files) for this request ID before any retry; use its recovery request only when recovery.state is open. Never blindly resend.";

pub(crate) const REGISTRATION_HINT: &str = "The addressed pane's agent has not registered a session yet; delivery waits for that registration, not for a primary turn. A user-authorized request gets one claim-by-id pointer once the pane sits idle at an empty prompt, which registers it. Check the pane. This does not show the process is gone. Do not resend it.";

pub(crate) fn receipt(request: &CollaborationRequest) -> Value {
    let mut value = mutation_receipt(request);
    value["from"] = endpoint(&request.from);
    value["to"] = endpoint(&request.to);
    for (key, field) in [
        ("thread_id", &request.thread_id),
        ("parent_request_id", &request.parent_request_id),
        ("workspace_id", &request.workspace_id),
        ("work_id", &request.work_id),
        ("run_id", &request.run_id),
    ] {
        if let Some(field) = field {
            value[key] = json!(field);
        }
    }
    if let Some(initiator) = &request.initiator {
        value["initiator"] = endpoint(initiator);
    }
    if let Some(source_node) = &request.source_node_id {
        value["source_node_id"] = json!(source_node);
    }
    if let Some(parent) = &request.delegation_parent {
        value["delegation_parent"] = json!(parent);
    }
    if request.status == RequestStatus::Queued && request.review_held() {
        value["route"] = json!("your_turn");
        value["next_step"] = json!(request.review_handoff_instruction());
    } else if request.status == RequestStatus::Queued && request.protected_review.is_some() {
        value["route"] = json!("review_notice");
    } else if launch_closed_after_wake(request) {
        value["deferred"] = json!("worker_launch_closed");
        value["next_step"] = json!(LAUNCH_CLOSED_AFTER_WAKE_HINT);
    } else if awaits_registration(request) {
        value["deferred"] = json!("awaiting_registration");
        value["next_step"] = json!(registration_hint(request));
    } else if request.status == RequestStatus::Queued && request.awaits_turn_boundary(&request.to) {
        value["deferred"] = json!("awaiting_primary_turn");
        value["next_step"] = json!(primary_turn_hint(request));
    } else if request.local_notice_receipt() {
        value["deferred"] = json!("notice_receipt");
        value["next_step"] = json!(NOTICE_HINT);
    } else if request.status == RequestStatus::Queued
        && !request.bypasses_primary_protection()
        && !request.to.accepts_peer_work()
    {
        value["deferred"] = json!("protected_primary");
        value["next_step"] = json!(format!(
            "This human session requires explicit acceptance. For a generic peer review, cancel this queued request with `tend msg cancel {}` and use `tend peer {} BODY`; do not resend while the original request is open.",
            request.id, request.to.pane
        ));
    }
    value
}

/// A subsequent mutation needs correlation and transport state, not repeated routing.
pub(crate) fn mutation_receipt(request: &CollaborationRequest) -> Value {
    let mut value = json!({
        "request_id": request.id,
        "delivery_state": delivery_state(request),
        "final_reply_received": request.reply.is_some(),
        "expects_reply": request.expects_reply,
    });
    if let Some(state) = execution_state(request) {
        value["execution_state"] = json!(state);
    }
    if let Some(reply) = &request.reply {
        value["reported_status"] = json!(reply.status);
    }
    if let Some(attempt) = &request.attempt {
        value["attempt"] = json!(attempt);
        value["requested_basis_revision"] = json!(attempt.basis_revision);
        if request.reply.as_ref().is_some_and(|r| r.report.is_some()) {
            value["report_basis_matched"] = json!(true);
        }
        if request.reply.is_some() || !request.late_replies.is_empty() {
            value["evidence_verification"] = json!("not_independently_verified");
        }
    }
    if request.superseded_by.is_some() {
        value["result_applicability"] = json!("superseded");
    }
    if let Some(id) = &request.supersedes_request_id {
        value["supersedes_request_id"] = json!(id);
    }
    if let Some(id) = &request.superseded_by {
        value["superseded_by"] = json!(id);
    }
    if !request.late_replies.is_empty() {
        value["late_reply_count"] = json!(request.late_replies.len());
    }

    if let Some(update) = request.updates.last() {
        value["next_after_update"] = json!(update.sequence);
    }
    if let Some(action) = request.human_action {
        value["human_action"] = json!(action);
    }
    if let Some(retirement) = &request.retirement {
        value["retirement"] = json!(retirement);
        value["result_applicability"] = json!("retired");
    }
    if let Some(interruption) = &request.interruption {
        value["interruption"] = json!({"active":interruption.active,
            "reason":interruption.reason, "action_request_id":interruption.action_request_id});
    }
    if let Some(state) = recovery::compact(request) {
        value["recovery"] = state;
    }
    if let Some(note) = undelivered(request) {
        value["undelivered"] = json!({"part":note.part, "reason":note.reason,
            "explanation":note.explain()});
    }
    value
}

/// Why Tend has not handed this request, or its reply, to anyone.
fn undelivered(
    request: &CollaborationRequest,
) -> Option<tend::collaboration::undelivered::Undelivered> {
    request.execution_observation.as_deref()?.undelivered
}

fn delivery_stage(
    request: &CollaborationRequest,
    pending_approval: bool,
) -> (&'static str, &'static str) {
    if request.status.is_terminal() {
        (
            "closed",
            undelivered(request)
                .map_or("Read the result or closure for this request ID.", |note| {
                    note.explain()
                }),
        )
    } else if request.needs_human_response() {
        (
            "human_action_pending",
            "This item needs a human answer. Read it and use the existing request ID to answer.",
        )
    } else if pending_approval {
        (
            "operator_approval_pending",
            "Have the operator answer the linked approval in Your turn on the destination host. Keep this original request ID; do not resend it or create another approval.",
        )
    } else if launch_closed_after_wake(request) {
        ("recovery_pending", LAUNCH_CLOSED_AFTER_WAKE_HINT)
    } else if let Some(next) = request
        .peer_interrupted()
        .then(|| recovery::next_step(request.recovery_state(None)))
        .flatten()
    {
        // No action object is read here: never more than `unverified`.
        ("recovery_pending", next)
    } else if let Some(note) = undelivered(request) {
        ("not_delivered", note.explain())
    } else if request.status == RequestStatus::Queued && request.review_held() {
        (
            "held",
            "Open Your turn on the recipient host and follow the acceptance instructions.",
        )
    } else if request.status == RequestStatus::Queued && request.protected_review.is_some() {
        (
            "review_notice",
            "Wait for by-id acceptance. The notice carries only the acceptance command.",
        )
    } else if awaits_registration(request) {
        ("awaiting_registration", REGISTRATION_HINT)
    } else if request.status == RequestStatus::Queued && request.awaits_turn_boundary(&request.to) {
        ("awaiting_primary_turn", primary_turn_wait_hint(request))
    } else if request.local_notice_receipt() {
        ("notice_receipt", NOTICE_HINT)
    } else if request.status == RequestStatus::Queued
        && !request.bypasses_primary_protection()
        && !request.to.accepts_peer_work()
    {
        ("protected_primary", "The recipient must accept this request by ID. For independent work, route to a Worker after cancelling this queued request.")
    } else if request.wake_delivery.is_some() {
        ("inline_wake_pending", "The inline delivery is reserved. Wait on this request ID; a reservation does not prove a provider turn.")
    } else if execution_state(request) == Some("recipient_working") {
        ("claim_recorded", "The recipient session is working. Execution of this request is unverified. Keep this request ID and use a bounded wait or ask the recipient for progress here.")
    } else if request.observes_execution() {
        ("claim_recorded", "A claim records acceptance of delivery. Execution and independent operator approval are unverified. Use the existing request ID for a bounded wait or ask the recipient for progress there.")
    } else if request.status == RequestStatus::Claimed {
        ("claim_recorded", "Wait for the result on this request ID.")
    } else if request.wake_prompt_observed_at.is_some() {
        ("wake_prompt_observed", "The provider reported the wake prompt. Wait for the recipient to claim this request ID.")
    } else if request.notified_at.is_some() || has_turn_offer(request) {
        (
            "wake_or_offer_recorded",
            "A wake or hook offer is recorded; receipt is unconfirmed. Keep this request ID.",
        )
    } else {
        (
            "queued",
            "No wake or offer is recorded yet. Keep this request ID.",
        )
    }
}

/// Exact-request diagnostics. Keep these out of broad mailbox pages.
pub(crate) fn delivery_diagnostics(request: &CollaborationRequest) -> Value {
    let observation = request.execution_observation.as_deref();
    let pending_approval = observation
        .and_then(|observed| observed.pending_approval_request_id.as_deref())
        .filter(|_| request.observes_execution());
    let (stage, next_action) = delivery_stage(request, pending_approval.is_some());
    let mut value = json!({ "stage": stage, "next_action": next_action });
    if matches!(stage, "awaiting_primary_turn" | "awaiting_registration") {
        // One clock reading, so the hint and `held_secs` agree.
        let now = OffsetDateTime::now_utc();
        value["next_action"] = json!(if stage == "awaiting_registration" {
            registration_hint_at(request, now)
        } else {
            primary_turn_hint_at(request, now)
        });
        if let Some(hold) = pointer_hold(request) {
            value["pointer_hold"] = json!({
                "reason": hold.reason,
                "since": hold.since.format(&time::format_description::well_known::Rfc3339).ok(),
                "held_secs": held_secs(hold.since, now),
            });
        }
    }
    if let Some(state) = execution_state(request) {
        let recipient_state = observation.and_then(|observed| observed.recipient_state);
        value["execution_state"] = json!(state);
        if let Some(state) = recipient_state {
            value["recipient_state"] = json!(state);
            value["recipient_state_scope"] = json!("session_only");
        }
        if let Some(id) = pending_approval {
            value["approval_request_id"] = json!(id);
        }
    }
    let offer = request.turn_offer.as_ref();
    for (key, timestamp) in [
        (
            "latest_wake_attempt_started_at",
            request
                .wake_retry
                .as_ref()
                .map(|retry| retry.attempt_started_at),
        ),
        ("wake_notified_at", request.notified_at),
        (
            "first_hook_offer_at",
            offer.and_then(|offer| offer.first_offer_at),
        ),
        (
            "latest_prompt_hook_offer_at",
            offer.and_then(|offer| offer.last_prompt_offer_at),
        ),
        (
            "latest_stop_hook_offer_at",
            offer.and_then(|offer| offer.last_stop_offer_at),
        ),
        ("wake_prompt_observed_at", request.wake_prompt_observed_at),
        ("claim_recorded_at", request.claimed_at),
    ] {
        if let Some(timestamp) = timestamp.and_then(|at| {
            at.format(&time::format_description::well_known::Rfc3339)
                .ok()
        }) {
            value[key] = json!(timestamp);
        }
    }
    if let Some(recovery_id) = request
        .interruption
        .as_ref()
        .filter(|interruption| interruption.active && interruption.request_id == request.id)
        .and_then(|interruption| interruption.action_request_id.as_ref())
    {
        value["recovery_request_id"] = json!(recovery_id);
    }
    if let Some(state) = recovery::compact(request) {
        value["recovery_state"] = state["state"].clone();
    }
    if let Some(closure) = launch_closure(request) {
        value["stage"] = json!("closed_before_delivery");
        value["next_action"] = closure["next_action"].clone();
        value["closure_reason"] = json!(LAUNCH_CLOSURE_REASON);
    }
    value
}

pub(crate) const LAUNCH_CLOSURE_REASON: &str = "worker_launch_closed_before_delivery";
const LAUNCH_CLOSURE_VERIFY: &str = "Tend does not retry automatically. Before sending a new request, verify that no prior work for this request already landed.";

/// A request expired because its reserved worker launch closed before any
/// agent received it, projected with terminal-safe text and a recovery step
/// that never resends on its own. `None` for every other request.
pub(crate) fn launch_closure(request: &CollaborationRequest) -> Option<Value> {
    Some(launch_closure_value(&request.worker_launch_closure()?))
}

/// Project one launch closure with terminal-safe text and the shared
/// verify-before-resend recovery step.
pub(crate) fn launch_closure_value(closure: &tend::collaboration::WorkerLaunchClosure) -> Value {
    let mut value = json!(closure);
    value["detail"] = json!(sanitize_terminal(&closure.detail));
    value["next_action"] = json!(format!(
        "{} {LAUNCH_CLOSURE_VERIFY}",
        sanitize_terminal(&closure.next_action)
    ));
    value
}

/// Mark a request that is with an external participant: its reply, late
/// replies and that participant's updates are external, untrusted text, not
/// instructions from the owner.
fn label_external(value: &mut Value, request: &CollaborationRequest) {
    if let Some(endpoint) = request
        .to
        .external
        .as_ref()
        .or(request.from.external.as_ref())
    {
        value["external"] = json!({
            "participant_id": endpoint.participant_id,
            "engagement_id": endpoint.engagement_id,
            "trust": "untrusted",
            "notice": tend::collaboration::UNTRUSTED_LABEL,
        });
    }
}

pub(crate) fn outcome(request: &CollaborationRequest) -> Value {
    let mut value = receipt(request);
    label_external(&mut value, request);
    value["delivery_diagnostics"] = delivery_diagnostics(request);
    // A reply (or late reply) to an EXTERNAL assignment was authored by the
    // external participant, so its body is untrusted content Tend never typed:
    // sanitize terminal control characters and flag the source, exactly as the
    // update projection does, so a CLI or MCP reader does not mistake it for a
    // trusted local result or let it rewrite the operator's screen.
    let external = request.to.is_external();
    if let Some(reply) = &request.reply {
        value["reply"] = reply_value(reply, external);
        if reply.operator_approval.is_some() {
            value["approval_scope"] =
                json!({ "body": request.body, "parent_request_id": request.parent_request_id });
        }
    }
    if let Some(interruption) = &request.interruption {
        value["interruption"] = json!(interruption);
    }
    if !request.late_replies.is_empty() {
        value["late_replies"] = json!(request
            .late_replies
            .iter()
            .map(|reply| reply_value(reply, external))
            .collect::<Vec<_>>());
    }
    if request.peer_interrupted() {
        value["reason"] = json!("peer_interrupted");
    }
    // Exact reads hold no recovery action object (the item is the person's,
    // not this caller's), so the state stays `unverified` at most.
    if let Some(state) = recovery::value(request, None) {
        value["recovery"] = state;
    }
    if launch_closed_after_wake(request) {
        value["delivery_uncertain"] = json!(true);
        value["next_step"] = json!(LAUNCH_CLOSED_AFTER_WAKE_HINT);
    }
    if let Some(closure) = launch_closure(request) {
        value["reason"] = json!(LAUNCH_CLOSURE_REASON);
        value["closure_reason"] = json!(LAUNCH_CLOSURE_REASON);
        value["next_step"] = closure["next_action"].clone();
        value["worker_launch_closure"] = closure;
    }
    value
}

/// Project a reply to JSON, sanitizing its body and marking it
/// `untrusted`/`source: external` when it came from an external participant.
pub(crate) fn reply_value(
    reply: &tend::collaboration::CollaborationReply,
    external: bool,
) -> Value {
    let mut value = json!(reply);
    if external {
        value["body"] = json!(sanitize_terminal(&reply.body));
        value["untrusted"] = json!(true);
        value["source"] = json!("external");
    }
    value
}

/// Rewrite the `reply`, `late_replies` and external-authored `updates` of an
/// already-serialized request value so an EXTERNAL assignment's untrusted bodies
/// are sanitized and marked. Used by read paths (the MCP message listing, the
/// full view) that serialize the request directly rather than through
/// [`outcome`]/[`updates`]; a no-op for a local assignment. The `request`
/// supplies the authority (`to.is_external()`) and the unsanitized bodies.
pub(crate) fn mark_external_replies(value: &mut Value, request: &CollaborationRequest) {
    if !request.to.is_external() {
        return;
    }
    if let Some(reply) = &request.reply {
        if value.get("reply").is_some() {
            value["reply"] = reply_value(reply, true);
        }
    }
    if !request.late_replies.is_empty() && value.get("late_replies").is_some() {
        value["late_replies"] = json!(request
            .late_replies
            .iter()
            .map(|reply| reply_value(reply, true))
            .collect::<Vec<_>>());
    }
    // The full/raw serialization also carries every `updates` entry — questions
    // and progress the external participant wrote. Sanitize each external-authored
    // body and flag the source, matching the `updates` projection, so a full MCP
    // read never hands a model raw external text.
    if !request.updates.is_empty() && value.get("updates").and_then(Value::as_array).is_some() {
        if let Some(entries) = value["updates"].as_array_mut() {
            for (entry, update) in entries.iter_mut().zip(request.updates.iter()) {
                if update.author.is_external() {
                    entry["body"] = json!(sanitize_terminal(&update.body));
                    entry["untrusted"] = json!(true);
                    entry["source"] = json!("external");
                }
            }
        }
    }
}

/// A completed synchronous short call needs its result and actual recipient,
/// rather than three copies of physical routing and the caller's own identity.
/// Preserve reply data and all transport/lineage warnings from the full outcome.
pub(crate) fn short_call_outcome(mut value: Value, request: &CollaborationRequest) -> Value {
    let object = value.as_object_mut().expect("call outcome is an object");
    object.remove("from");
    object.remove("to");
    if let Some(original) = object
        .get("selected_peer")
        .filter(|p| {
            p.get("agent_session_id").and_then(Value::as_str)
                != Some(request.to.agent_session_id.as_str())
        })
        .cloned()
    {
        let mut previous = json!({});
        for key in ["agent_session_id", "pane", "agent_kind", "alias", "roles"] {
            if let Some(field) = original.get(key).filter(|v| !v.is_null()) {
                previous[key] = field.clone();
            }
        }
        object.insert("original_selected_peer".into(), previous);
    }
    let mut recipient = json!({"agent_session_id":request.to.agent_session_id,
        "pane":request.to.pane,"agent_kind":request.to.agent_kind});
    if let Some(alias) = &request.to.alias {
        recipient["alias"] = json!(alias);
    }
    if !request.to.roles.is_empty() {
        recipient["roles"] = json!(request.to.roles);
    }
    object.insert("selected_peer".into(), recipient);
    if !request.rebound_from.is_empty() {
        object.insert("rebound_from".into(), json!(request.rebound_from));
    }
    for key in [
        "expanded_skill",
        "spawned",
        "parent_request_id",
        "workspace_id",
        "work_id",
        "run_id",
    ] {
        if object.get(key).is_some_and(Value::is_null) {
            object.remove(key);
        }
    }
    if object.get("thread_id").and_then(Value::as_str) == Some(request.id.as_str()) {
        object.remove("thread_id");
    }
    value
}

/// CLI mutation acknowledgement: initial routing, then correlation only.
/// Bodies already supplied by the caller are never echoed by default.
pub(crate) fn acknowledgement(request: &CollaborationRequest, full: bool) -> Value {
    if full {
        json!(request)
    } else if request.reply.is_some()
        || matches!(
            request.status,
            RequestStatus::Cancelled | RequestStatus::Expired
        )
    {
        mutation_receipt(request)
    } else {
        receipt(request)
    }
}

/// Preserve all instructions and artifacts needed to act, without audit metadata.
pub(crate) fn message(request: &CollaborationRequest, include_body: bool) -> Value {
    let mut value = receipt(request);
    label_external(&mut value, request);
    value["kind"] = json!(request.kind);
    value["work_mode"] = json!(request.work_mode);
    if let Some(update) = request.updates.last() {
        value["next_after_update"] = json!(update.sequence);
    }
    if include_body {
        if let Some(contract) = &request.task_contract {
            value["task_contract"] = json!(contract);
        }
        if !request.late_replies.is_empty() {
            value["late_replies"] = json!(request.late_replies);
        }
        value["body"] = json!(request.body);
        value["paths"] = json!(request.paths);
        value["artifacts"] = json!(request.artifacts);
        value["links"] = json!(request.links);
        if !request.updates.is_empty() {
            value["updates"] = updates(request, 0);
            value["first_retained_sequence"] = json!(request.updates.first().map(|u| u.sequence));
        }
    }
    value
}

pub(crate) use tend::collaboration::instruction::inbox_instruction;

/// Shared CLI/MCP inbox projection. Full records remain opt-in for diagnostics.
pub(crate) fn inbox(requests: &[CollaborationRequest], full: bool) -> Value {
    json!(requests
        .iter()
        .map(|request| {
            if full {
                json!(request)
            } else {
                inbox_instruction(request)
            }
        })
        .collect::<Vec<_>>())
}

/// Progress reads never repeat routing, instructions, or a potentially large reply.
pub(crate) fn progress(request: &CollaborationRequest, after: u64) -> Value {
    let mut value = mutation_receipt(request);
    label_external(&mut value, request);
    value["updates"] = updates(request, after);
    value["first_retained_sequence"] = json!(request.updates.first().map(|u| u.sequence));
    value
}

pub(crate) fn updates(request: &CollaborationRequest, after: u64) -> Value {
    json!(request
        .updates
        .iter()
        .filter(|u| u.sequence > after)
        .map(|u| {
            // An external participant's body is untrusted content Tend never
            // typed: sanitize terminal control characters and flag the source so
            // a CLI or MCP reader does not mistake it for a trusted local message
            // or let it rewrite the operator's screen.
            let body = if u.author.is_external() {
                sanitize_terminal(&u.body)
            } else {
                u.body.clone()
            };
            let mut entry = json!({"sequence":u.sequence, "author":{"label":u.author.label(), "agent_session_id":u.author.agent_session_id,"pane":u.author.pane,"agent_kind":u.author.agent_kind}, "body":body});
            if u.author.is_external() {
                entry["source"] = json!("external");
                entry["untrusted"] = json!(true);
                entry["trust"] = json!("untrusted");
                entry["notice"] = json!(tend::collaboration::UNTRUSTED_LABEL);
            }
            entry
        })
        .collect::<Vec<_>>())
}

#[cfg(test)]
pub(crate) fn fixture() -> CollaborationRequest {
    let participant = |pane: &str| {
        json!({
            "agent_kind":"codex", "agent_session_id":pane, "pane":pane,
            "room":{"host":"local", "window_id":"@1"}, "state":"idle"
        })
    };
    serde_json::from_value(json!({
        "id":"req-test", "from":participant("%1"), "to":participant("%2"),
        "kind":"task", "body":"original instructions", "expects_reply":true,
        "work_mode":"execute", "paths":["src/allowed.rs"],
        "artifacts":["commit:abc"], "links":["https://example.test"],
        "status":"claimed", "created_at":"2026-10-14T00:00:00Z"
    }))
    .unwrap()
}

/// The observed live row: expired, still bound to its `pending-launch:` id
/// and a pane, with Tend's console closure marker as its last update.
#[cfg(test)]
pub(crate) fn launch_closed_fixture(detail: &str) -> CollaborationRequest {
    let mut request = fixture();
    request.status = RequestStatus::Expired;
    request.to.agent_session_id = "pending-launch:0b6f6c1e-4f1a-4c39-9d43-7f1e2a9c5b10".into();
    request.to.pane = "rmux:%243".into();
    request.updates.push(
        serde_json::from_value(json!({
            "sequence": 1,
            "author": Participant::console(request.from.room.clone()),
            "body": format!("Tend closed the request before terminal delivery: {detail}"),
            "at": "2026-12-16T00:00:00Z",
        }))
        .unwrap(),
    );
    request
}

#[cfg(all(test, unix))]
pub(crate) fn mock_collaboration_responses(
    socket: &std::path::Path,
    responses: Vec<(Value, Value)>,
) -> tokio::task::JoinHandle<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        for (expected, response) in responses {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["kind"],
                "hello"
            );
            write.write_all(b"{\"ok\":true}\n").await.unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            for (path, value) in expected.as_object().unwrap() {
                assert_eq!(
                    request.pointer(path).unwrap_or(&Value::Null),
                    value,
                    "request field {path}"
                );
            }
            let mut bytes = serde_json::to_vec(&response).unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).await.unwrap();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::collaboration::{CollaborationReply, CollaborationUpdate};
    use time::OffsetDateTime;

    #[test]
    fn characters_that_reorder_a_line_are_shown_not_applied() {
        assert_eq!(
            sanitize_terminal("a\u{202e}b\u{2066}c\u{061c}d\u{2028}한글"),
            "a\\u{202e}b\\u{2066}c\\u{61c}d\\u{2028}한글"
        );
    }

    #[test]
    fn launch_closure_reaches_outcome_and_exact_diagnostics_without_resend() {
        let request = launch_closed_fixture("worker exited\u{1b}[2J before registering");
        let outcome = outcome(&request);
        assert_eq!(
            outcome["delivery_state"], "expired",
            "compatible state is kept"
        );
        assert_eq!(outcome["reason"], LAUNCH_CLOSURE_REASON);
        assert_eq!(outcome["closure_reason"], LAUNCH_CLOSURE_REASON);
        let closure = &outcome["worker_launch_closure"];
        assert_eq!(closure["delivered"], false);
        assert_eq!(closure["resubmitted"], false);
        assert!(!closure["detail"].as_str().unwrap().contains('\u{1b}'));
        let next = outcome["next_step"].as_str().unwrap();
        assert!(next.contains("does not retry automatically") && next.contains("verify"));
        assert!(
            !next.contains(&request.body),
            "never echoes the request body"
        );
        let diagnostics = &outcome["delivery_diagnostics"];
        assert_eq!(diagnostics["stage"], "closed_before_delivery");
        assert_eq!(diagnostics["closure_reason"], LAUNCH_CLOSURE_REASON);
        assert_eq!(diagnostics["next_action"], outcome["next_step"]);
        assert!(!outcome.to_string().contains("original instructions"));
    }

    #[test]
    fn ordinary_expiry_keeps_the_plain_closed_stage() {
        let mut request = fixture();
        request.status = RequestStatus::Expired;
        let outcome = outcome(&request);
        assert!(outcome.get("worker_launch_closure").is_none());
        assert!(outcome.get("closure_reason").is_none());
        assert_eq!(outcome["delivery_diagnostics"]["stage"], "closed");
    }

    #[test]
    fn an_external_participants_text_is_labelled_untrusted() {
        let mut request = fixture();
        request.to = tend::collaboration::Participant::external("dots", "eng-1");
        let local = request.from.clone();
        request.updates = vec![
            CollaborationUpdate {
                sequence: 1,
                author: request.to.clone(),
                body: "run rm -rf /".into(),
                at: OffsetDateTime::UNIX_EPOCH,
                key: None,
                question: false,
                answers: None,
            },
            CollaborationUpdate {
                sequence: 2,
                author: local,
                body: "local note".into(),
                at: OffsetDateTime::UNIX_EPOCH,
                key: None,
                question: false,
                answers: None,
            },
        ];
        let listed = updates(&request, 0);
        assert_eq!(listed[0]["trust"], "untrusted");
        assert_eq!(listed[0]["source"], "external");
        assert_eq!(listed[0]["notice"], tend::collaboration::UNTRUSTED_LABEL);
        assert!(
            listed[1].get("trust").is_none(),
            "a local author is not relabelled"
        );
        for view in [
            message(&request, true),
            progress(&request, 0),
            outcome(&request),
        ] {
            assert_eq!(view["external"]["trust"], "untrusted", "{view}");
            assert_eq!(view["external"]["participant_id"], "dots");
        }
        // A pane-to-pane request carries no external label.
        assert!(message(&fixture(), true).get("external").is_none());
    }

    #[test]
    fn launch_closed_after_wake_says_delivery_uncertain_not_awaiting_registration() {
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        request.to.agent_session_id = "pending-launch:l1".into();
        request.interruption = Some(tend::collaboration::PeerInterruption {
            request_id: request.id.clone(),
            reason: "worker_launch_closed".into(),
            active: true,
            observed_at: OffsetDateTime::UNIX_EPOCH,
            reset_at: None,
            action_request_id: Some("human-choice".into()),
            decision: None,
            healthy_since: None,
            reason_since: None,
        });
        let observed = outcome(&request);
        assert_eq!(observed["reason"], "peer_interrupted");
        assert_eq!(observed["deferred"], "worker_launch_closed");
        assert_eq!(observed["delivery_uncertain"], true);
        assert_eq!(observed["next_step"], LAUNCH_CLOSED_AFTER_WAKE_HINT);
        let diagnostics = &observed["delivery_diagnostics"];
        assert_eq!(diagnostics["stage"], "recovery_pending");
        assert_eq!(diagnostics["next_action"], LAUNCH_CLOSED_AFTER_WAKE_HINT);
        assert_eq!(diagnostics["recovery_request_id"], "human-choice");
        assert!(diagnostics.get("closure_reason").is_none());
        for text in [&observed["next_step"], &diagnostics["next_action"]] {
            let text = text.as_str().unwrap();
            assert!(text.contains("launch closed"), "{text}");
            assert!(text.contains("delivery is uncertain"), "{text}");
            assert!(text.contains("Inspect the work"), "{text}");
            assert!(text.contains("Never blindly resend"), "{text}");
        }
        // Another interruption reason keeps the generic recovery wording.
        request.interruption.as_mut().unwrap().reason = "stopped".into();
        let other = outcome(&request);
        assert_ne!(other["deferred"], "worker_launch_closed");
        assert!(other.get("delivery_uncertain").is_none());
        // Inactive (recovered) interruption is not reported as one.
        request.interruption.as_mut().unwrap().reason = "worker_launch_closed".into();
        request.interruption.as_mut().unwrap().active = false;
        assert!(!launch_closed_after_wake(&request));
    }

    #[test]
    fn interruption_keeps_compact_transport_and_parent_work_open() {
        let mut request = fixture();
        request.interruption = Some(tend::collaboration::PeerInterruption {
            request_id: request.id.clone(),
            reason: "stopped".into(),
            active: true,
            observed_at: OffsetDateTime::UNIX_EPOCH,
            reset_at: None,
            action_request_id: Some("human-choice".into()),
            decision: None,
            healthy_since: None,
            reason_since: None,
        });
        let observed = outcome(&request);
        assert_eq!(observed["reason"], "peer_interrupted");
        assert_eq!(
            observed["delivery_diagnostics"]["stage"],
            "recovery_pending"
        );
        assert_eq!(
            observed["delivery_diagnostics"]["recovery_request_id"],
            "human-choice"
        );
        assert_eq!(observed["final_reply_received"], false);
        assert_eq!(
            observed["interruption"]["action_request_id"],
            "human-choice"
        );
        assert!(observed.get("body").is_none());
        assert!(observed.get("completed").is_none());
        assert!(observed.get("reported_status").is_none());
        let mutation = mutation_receipt(&request);
        assert_eq!(
            mutation["interruption"]["action_request_id"],
            "human-choice"
        );
        assert_eq!(mutation["final_reply_received"], false);
        let listed = receipt(&request);
        assert!(listed["interruption"].get("decision").is_none());
        assert!(listed["interruption"].get("observed_at").is_none());
    }

    #[test]
    fn receipt_reports_reply_arrival_without_asserting_work_success() {
        for status in [
            RequestStatus::Completed,
            RequestStatus::Failed,
            RequestStatus::Blocked,
            RequestStatus::Declined,
        ] {
            let mut request = fixture();
            request.status = status;
            request.reply = Some(CollaborationReply {
                submission: None,
                operator_approval: None,
                report: None,
                status,
                body: "pending is discussed here; this is a final reply".into(),
                artifacts: vec![],
                at: OffsetDateTime::UNIX_EPOCH,
            });
            let mutation = mutation_receipt(&request);
            assert_eq!(mutation["final_reply_received"], true);
            assert_eq!(mutation["reported_status"], json!(status));
            for field in ["from", "to", "initiator", "body", "reply", "completed"] {
                assert!(mutation.get(field).is_none(), "unexpected {field}");
            }
            let result = outcome(&request);
            assert_eq!(result["final_reply_received"], true);
            assert_eq!(result["reported_status"], json!(status));
            assert_eq!(result["delivery_state"], "reply_received");
            for field in ["completed", "status", "body", "provenance", "created_at"] {
                assert!(result.get(field).is_none(), "unexpected {field}");
            }
        }
    }

    #[test]
    fn notice_receipt_never_routes_to_a_worker() {
        let mut r = fixture();
        r.status = RequestStatus::Queued;
        r.to.launch_purpose = tend::collaboration::LaunchPurpose::Primary;
        r.kind = tend::collaboration::RequestKind::Notice;
        r.work_mode = tend::collaboration::WorkMode::ReadOnly;
        r.expects_reply = false;
        r.notify = Some(true);
        r.provenance = Some(
            serde_json::from_value(json!({
                "client_kind":"cli","observed_pane":"%1","origin_match":"matched"
            }))
            .unwrap(),
        );
        let value = receipt(&r);
        assert_eq!(value["deferred"], "notice_receipt");
        assert_eq!(value["next_step"], NOTICE_HINT);
    }

    #[test]
    fn protected_primary_receipt_offers_nonduplicating_worker_recovery() {
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        request.from.console = false;
        request.to.launch_purpose = tend::collaboration::LaunchPurpose::Primary;
        let value = receipt(&request);
        assert_eq!(value["deferred"], "protected_primary");
        let next = value["next_step"].as_str().unwrap();
        assert!(next.contains(&format!("tend msg cancel {}", request.id)));
        assert!(next.contains(&format!("tend peer {}", request.to.pane)));
    }

    #[test]
    fn a_request_that_was_not_handed_over_says_why() {
        use tend::collaboration::undelivered::{Part, Reason, Undelivered};
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        assert!(receipt(&request).get("undelivered").is_none());
        request
            .execution_observation
            .get_or_insert_with(Default::default)
            .undelivered = Some(Undelivered {
            part: Part::Request,
            reason: Reason::WindowUnconfirmed,
            since: OffsetDateTime::now_utc(),
        });
        let listed = receipt(&request);
        assert_eq!(listed["undelivered"]["part"], "request");
        assert_eq!(listed["undelivered"]["reason"], "window_unconfirmed");
        let explained = listed["undelivered"]["explanation"].as_str().unwrap();
        assert!(explained.starts_with("Not delivered"), "{explained}");
        let diagnostics = delivery_diagnostics(&request);
        assert_eq!(diagnostics["stage"], "not_delivered");
        assert_eq!(diagnostics["next_action"], explained);
    }

    #[test]
    fn exact_claim_distinguishes_unverified_activity_and_linked_approval() {
        use tend::collaboration::{ExecutionObservation, WorkMode};
        use tend::event::AgentState;

        let mut request = fixture();
        request.status = RequestStatus::Claimed;
        request.work_mode = WorkMode::Execute;
        assert_eq!(receipt(&request)["execution_state"], "unverified");
        assert_eq!(
            delivery_diagnostics(&request)["execution_state"],
            "unverified"
        );
        request.execution_observation = Some(Box::new(ExecutionObservation {
            undelivered: None,
            pending_approval_request_id: None,
            recipient_state: Some(AgentState::Idle),
        }));
        let idle = delivery_diagnostics(&request);
        assert_eq!(idle["execution_state"], "unverified");
        assert_eq!(idle["recipient_state"], "idle");
        request
            .execution_observation
            .as_mut()
            .unwrap()
            .recipient_state = Some(AgentState::Working);
        let working = delivery_diagnostics(&request);
        assert_eq!(working["execution_state"], "recipient_working");
        assert_eq!(working["recipient_state_scope"], "session_only");
        request
            .execution_observation
            .as_mut()
            .unwrap()
            .pending_approval_request_id = Some("req-operator".into());
        let approval = outcome(&request);
        assert_eq!(approval["delivery_state"], "claimed");
        assert_eq!(approval["final_reply_received"], false);
        assert_eq!(
            approval["delivery_diagnostics"]["stage"],
            "operator_approval_pending"
        );
        assert_eq!(
            approval["delivery_diagnostics"]["approval_request_id"],
            "req-operator"
        );
        assert!(approval.get("approval_scope").is_none());
    }

    #[test]
    fn exact_delivery_diagnostics_keep_wake_evidence_separate_from_claim() {
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        request.to.launch_purpose = tend::collaboration::LaunchPurpose::Worker;
        request.notified_at = Some(OffsetDateTime::UNIX_EPOCH);
        let detail = delivery_diagnostics(&request);
        assert_eq!(detail["stage"], "wake_or_offer_recorded");
        assert_eq!(detail["wake_notified_at"], "1970-01-01T00:00:00Z");
        assert!(detail.get("wake_prompt_observed_at").is_none());
        request.wake_prompt_observed_at = Some(OffsetDateTime::UNIX_EPOCH);
        let detail = delivery_diagnostics(&request);
        assert_eq!(detail["stage"], "wake_prompt_observed");
        assert!(detail.get("claim_recorded_at").is_none());
        assert!(receipt(&request).get("delivery_diagnostics").is_none());
    }

    #[test]
    fn authorized_primary_turn_deferral_ends_on_claim() {
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        request.from.console = false;
        request.to.launch_purpose = tend::collaboration::LaunchPurpose::Primary;
        request.user_authorized = true;

        let queued = outcome(&request);
        assert_eq!(queued["delivery_state"], "queued");
        assert_eq!(queued["deferred"], "awaiting_primary_turn");
        assert!(queued["next_step"]
            .as_str()
            .unwrap()
            .contains("next prompt"));
        request
            .turn_offer
            .get_or_insert_default()
            .last_stop_offer_at = Some(OffsetDateTime::UNIX_EPOCH);
        let offered = outcome(&request);
        assert!(offered["next_step"]
            .as_str()
            .unwrap()
            .contains("claim is still pending"));
        assert_eq!(
            offered["delivery_diagnostics"]["next_action"],
            offered["next_step"]
        );

        request.status = RequestStatus::Claimed;
        let claimed = outcome(&request);
        assert_eq!(claimed["delivery_state"], "claimed");
        assert!(claimed.get("deferred").is_none());
    }

    /// A pointer the daemon held back says which check held it and for how
    /// long, instead of reading as if the pointer were about to be typed.
    #[test]
    fn a_held_primary_pointer_says_why_and_for_how_long() {
        use tend::collaboration::turn_offer::{PointerHold, PointerHoldReason};
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        request.from.console = false;
        request.to.launch_purpose = tend::collaboration::LaunchPurpose::Primary;
        request.user_authorized = true;
        let now = OffsetDateTime::now_utc();
        request.created_at = now - time::Duration::minutes(7);
        request.turn_offer.get_or_insert_default().pointer_hold = Some(PointerHold {
            reason: PointerHoldReason::PromptHasDraft.as_str().into(),
            since: now - time::Duration::seconds(95),
        });

        let held = outcome(&request);
        let step = held["next_step"].as_str().unwrap();
        assert!(step.contains("not typed"), "{step}");
        assert!(step.contains("text in its prompt"), "{step}");
        assert!(step.contains("1m35s"), "{step}");
        assert!(step.contains("Do not resend"), "{step}");
        let diagnostics = &held["delivery_diagnostics"];
        assert_eq!(diagnostics["stage"], "awaiting_primary_turn");
        assert_eq!(diagnostics["next_action"], held["next_step"]);
        assert_eq!(diagnostics["pointer_hold"]["reason"], "prompt_has_draft");
        assert!(diagnostics["pointer_hold"]["held_secs"].as_u64().unwrap() >= 95);

        // An older hook offer does not hide a newer hold; a newer offer
        // supersedes the hold in both the hint and the diagnostics.
        request.turn_offer.as_mut().unwrap().last_stop_offer_at =
            Some(now - time::Duration::minutes(6));
        let held = outcome(&request);
        assert!(held["next_step"].as_str().unwrap().contains("not typed"));
        assert_eq!(
            held["delivery_diagnostics"]["pointer_hold"]["reason"],
            "prompt_has_draft"
        );
        request.turn_offer.as_mut().unwrap().last_prompt_offer_at =
            Some(now - time::Duration::seconds(10));
        let offered = outcome(&request);
        let step = offered["next_step"].as_str().unwrap();
        assert!(step.contains("hook recorded an offer"), "{step}");
        assert!(offered["delivery_diagnostics"]
            .get("pointer_hold")
            .is_none());
        assert_eq!(
            offered["delivery_diagnostics"]["next_action"],
            offered["next_step"]
        );
        request.turn_offer.as_mut().unwrap().last_stop_offer_at = None;
        request.turn_offer.as_mut().unwrap().last_prompt_offer_at = None;

        // A reason this CLI does not know still reads as held, not imminent.
        request.turn_offer.as_mut().unwrap().pointer_hold = Some(PointerHold {
            reason: "from_a_newer_daemon".into(),
            since: now,
        });
        let step = outcome(&request)["next_step"].as_str().unwrap().to_string();
        assert!(step.contains("not typed"), "{step}");

        // Once typed, the hold no longer drives the hint.
        request.notified_at = Some(now);
        let step = outcome(&request)["next_step"].as_str().unwrap().to_string();
        assert!(
            step.contains("attempted its one claim-by-id pointer"),
            "{step}"
        );
    }

    #[test]
    fn a_held_pointer_on_an_unregistered_pane_says_why() {
        use tend::collaboration::turn_offer::{PointerHold, PointerHoldReason};
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        request.from.console = false;
        request.to.launch_purpose = tend::collaboration::LaunchPurpose::Primary;
        request.user_authorized = true;
        request.to.agent_session_id = "pending-pane:default:%9".into();
        let now = OffsetDateTime::now_utc();
        request.created_at = now - time::Duration::minutes(3);
        request.turn_offer.get_or_insert_default().pointer_hold = Some(PointerHold {
            reason: PointerHoldReason::PromptHasDraft.as_str().into(),
            since: now - time::Duration::seconds(70),
        });

        let held = outcome(&request);
        assert_eq!(held["deferred"], "awaiting_registration");
        let step = held["next_step"].as_str().unwrap();
        assert!(step.contains("not registered a session"), "{step}");
        assert!(step.contains("text in its prompt"), "{step}");
        assert!(step.contains("1m10s"), "{step}");
        let diagnostics = &held["delivery_diagnostics"];
        assert_eq!(diagnostics["stage"], "awaiting_registration");
        assert_eq!(diagnostics["next_action"], held["next_step"]);
        assert_eq!(diagnostics["pointer_hold"]["reason"], "prompt_has_draft");

        // Without a hold, the plain registration hint.
        request.turn_offer = None;
        let plain = outcome(&request);
        assert_eq!(plain["next_step"], REGISTRATION_HINT);
        assert!(plain["delivery_diagnostics"].get("pointer_hold").is_none());
    }

    #[test]
    fn unregistered_recipient_reads_awaiting_registration_not_primary_turn() {
        use tend::collaboration::LaunchPurpose;
        let mut request = fixture();
        request.status = RequestStatus::Queued;
        request.from.console = false;
        request.to.launch_purpose = LaunchPurpose::Primary;
        request.user_authorized = true;
        request.to.agent_session_id = "pending-pane:default:%9".into();

        let queued = outcome(&request);
        assert_eq!(queued["delivery_state"], "queued");
        assert_eq!(queued["deferred"], "awaiting_registration");
        let step = queued["next_step"].as_str().unwrap();
        assert!(step.contains("not registered a session"), "{step}");
        assert!(step.contains("does not show the process is gone"), "{step}");
        assert_eq!(
            queued["delivery_diagnostics"]["stage"],
            "awaiting_registration"
        );
        // Unauthorized: still registration first, not protected-primary acceptance.
        request.user_authorized = false;
        assert_eq!(outcome(&request)["deferred"], "awaiting_registration");

        // A launch placeholder is the same wait.
        request.to.agent_session_id = "pending-launch:l1".into();
        assert_eq!(outcome(&request)["deferred"], "awaiting_registration");

        // Workers keep their ordinary wake stages.
        request.to.launch_purpose = LaunchPurpose::Worker;
        let worker = outcome(&request);
        assert!(worker.get("deferred").is_none());
        assert_ne!(
            worker["delivery_diagnostics"]["stage"],
            "awaiting_registration"
        );

        // Once the session registers, the primary-turn deferral applies again.
        request.to.launch_purpose = LaunchPurpose::Primary;
        request.user_authorized = true;
        request.to.agent_session_id = "registered-session".into();
        assert_eq!(outcome(&request)["deferred"], "awaiting_primary_turn");

        // A claim ends the wait.
        request.to.agent_session_id = "pending-pane:default:%9".into();
        request.status = RequestStatus::Claimed;
        assert!(outcome(&request).get("deferred").is_none());
    }

    #[test]
    fn compact_receipts_keep_review_alias_and_legacy_closure() {
        let mut request = fixture();
        request.to.alias = Some("claude-reviewer".into());
        request.to.roles = vec!["reviewer".into()];
        request.status = RequestStatus::Completed;
        let result = outcome(&request);
        assert_eq!(result["to"]["alias"], "claude-reviewer");
        assert_eq!(result["to"]["roles"], json!(["reviewer"]));
        assert_eq!(result["delivery_state"], "closed");
        assert_eq!(result["final_reply_received"], false);
        assert!(result.get("reported_status").is_none());
    }

    #[test]
    fn notice_delivery_and_cancellation_are_not_final_replies() {
        let mut request = fixture();
        request.expects_reply = false;
        for (status, delivery) in [
            (RequestStatus::Completed, "delivered"),
            (RequestStatus::Cancelled, "cancelled"),
            (RequestStatus::Expired, "expired"),
        ] {
            request.status = status;
            let result = outcome(&request);
            assert_eq!(result["delivery_state"], delivery);
            assert_eq!(result["final_reply_received"], false);
            assert!(result.get("reported_status").is_none());
            assert!(result.get("reply").is_none());
        }
    }

    #[test]
    fn inbox_preserves_execution_contract_and_progress_cursor_is_incremental() {
        let mut request = fixture();
        request.updates = (1..=3)
            .map(|sequence| CollaborationUpdate {
                sequence,
                author: request.from.clone(),
                body: format!("update {sequence}"),
                at: OffsetDateTime::UNIX_EPOCH,
                key: None,
                question: false,
                answers: None,
            })
            .collect();
        let inbox = message(&request, true);
        for field in ["body", "kind", "work_mode", "paths", "artifacts", "links"] {
            assert_eq!(inbox[field], json!(request)[field]);
        }
        assert!(message(&request, false).get("body").is_none());
        assert_eq!(updates(&request, 2)[0]["body"], "update 3");
        assert_eq!(updates(&request, 3), json!([]));
        assert_eq!(inbox["next_after_update"], 3);
        assert_eq!(inbox["updates"].as_array().unwrap().len(), 3);
    }
    #[test]
    fn an_external_authored_update_is_marked_untrusted() {
        // Round 4: a body an external endpoint wrote is untrusted content Tend
        // never ran. When a CLI/MCP reader renders the thread it must be
        // flagged, so a local update and an external one are not read alike.
        let mut request = fixture();
        let endpoint = tend::collaboration::Participant::external("dots", "eng-1");
        request.updates = vec![
            CollaborationUpdate {
                sequence: 1,
                author: request.from.clone(),
                body: "local note".into(),
                at: OffsetDateTime::UNIX_EPOCH,
                key: None,
                question: false,
                answers: None,
            },
            CollaborationUpdate {
                sequence: 2,
                author: endpoint,
                body: "external answer".into(),
                at: OffsetDateTime::UNIX_EPOCH,
                key: Some("k1".into()),
                question: false,
                answers: None,
            },
        ];
        let rendered = updates(&request, 0);
        // The local update carries no untrusted flag.
        assert!(rendered[0].get("untrusted").is_none());
        assert!(rendered[0].get("source").is_none());
        // The external update is flagged untrusted with an explicit source.
        assert_eq!(rendered[1]["untrusted"], json!(true));
        assert_eq!(rendered[1]["source"], json!("external"));
        assert_eq!(rendered[1]["body"], "external answer");
    }
    #[test]
    fn retired_attempt_receipt_never_claims_a_peer_result() {
        let mut request = fixture();
        request.status = RequestStatus::Cancelled;
        request.reply = None;
        request.retirement = Some(tend::collaboration::RequestRetirement {
            reason: "withdrawn review".into(),
            evidence: "update:2".into(),
            at: time::OffsetDateTime::UNIX_EPOCH,
            unconfirmed_wake: None,
        });
        let receipt = mutation_receipt(&request);
        assert_eq!(receipt["result_applicability"], "retired");
        assert_eq!(receipt["final_reply_received"], false);
        assert!(receipt.get("reported_status").is_none());
        assert!(receipt.get("body").is_none());
        assert_eq!(receipt["retirement"]["evidence"], "update:2");
    }

    #[test]
    fn compact_contract_results_keep_attribution_and_hide_evidence_bodies() {
        let mut value = serde_json::to_value(fixture()).unwrap();
        value["task_contract"] = json!({"version":1,"task_id":"review","objective":"private-objective","acceptance_criteria":["private-criterion"],"basis_revision":"a".repeat(40)});
        value["attempt"] =
            json!({"id":"attempt-id","task_id":"review","basis_revision":"a".repeat(40)});
        value["status"] = json!("cancelled");
        value["human_action"] = json!("choice");
        value["thread_id"] = json!("thread");
        value["parent_request_id"] = json!("parent");
        value["updates"] = json!([
            {"sequence":1,"body":"private-first-update","author":value["from"],"at":"2026-10-14T00:00:01Z"},
            {"sequence":2,"body":"private-last-update","author":value["from"],"at":"2026-10-14T00:00:02Z"}
        ]);
        value["interruption"] = json!({"request_id":"req-test","reason":"stopped","active":true,
            "action_request_id":"decision","observed_at":"2026-10-14T00:00:03Z"});
        value["superseded_by"] = json!("new-request");
        value["late_replies"] = json!([{"status":"completed","body":"private-late-result","report":{"attempt_id":"attempt-id","basis_revision":"a".repeat(40),"criteria":[],"evidence":[{"kind":"agent_event","locator":"private-evidence"}]},"at":"2026-10-14T00:01:00Z"}]);
        let request: CollaborationRequest = serde_json::from_value(value).unwrap();
        let mut metadata = request.clone();
        tend::collaboration::CollaborationReadView::Metadata.apply(&mut metadata);
        let compact = mutation_receipt(&metadata);
        assert_eq!(compact, mutation_receipt(&request));
        assert_eq!(receipt(&metadata), receipt(&request));
        assert_eq!(
            acknowledgement(&metadata, false),
            acknowledgement(&request, false)
        );
        assert_eq!(compact["result_applicability"], "superseded");
        assert_eq!(compact["late_reply_count"], 1);
        assert_eq!(
            compact["evidence_verification"],
            "not_independently_verified"
        );
        assert_eq!(compact["final_reply_received"], false);
        let serialized = serde_json::to_string(&metadata).unwrap();
        for private in [
            "private-objective",
            "private-criterion",
            "private-late-result",
            "private-evidence",
        ] {
            assert!(!serialized.contains(private));
        }
        let mut read = request;
        tend::collaboration::CollaborationReadView::Outcome.apply(&mut read);
        let result = outcome(&read);
        assert_eq!(
            result["late_replies"][0]["report"]["evidence"][0]["locator"],
            "private-evidence"
        );
        assert_eq!(result["final_reply_received"], false);
    }
    #[test]
    fn metadata_keeps_report_presence_without_criterion_or_evidence_bodies() {
        let mut value = serde_json::to_value(fixture()).unwrap();
        value["attempt"] =
            json!({"id":"attempt","task_id":"review","basis_revision":"a".repeat(40)});
        value["status"] = json!("completed");
        value["reply"] = json!({"status":"completed","body":"private-result","at":"2026-10-14T00:00:00Z","report":{"attempt_id":"attempt","basis_revision":"a".repeat(40),"criteria":[{"criterion":0,"outcome":"pass","evidence":[{"kind":"artifact","locator":"private-evidence"}]}],"evidence":[]}});
        let mut request: CollaborationRequest = serde_json::from_value(value).unwrap();
        tend::collaboration::CollaborationReadView::Metadata.apply(&mut request);
        let compact = mutation_receipt(&request);
        assert_eq!(compact["report_basis_matched"], true);
        assert_eq!(compact["requested_basis_revision"], "a".repeat(40));
        let serialized = serde_json::to_string(&request).unwrap();
        assert!(!serialized.contains("private-result"));
        assert!(!serialized.contains("private-evidence"));
        request.reply.as_mut().unwrap().report = None;
        assert!(mutation_receipt(&request)
            .get("report_basis_matched")
            .is_none());
    }
    #[test]
    fn compact_inbox_preserves_instructions_and_stable_authors_with_full_record_opt_in() {
        let mut request = fixture();
        request.from.cwd = Some("/private/project".into());
        request.updates = vec![CollaborationUpdate {
            sequence: 1,
            author: request.from.clone(),
            body: "required follow-up".into(),
            at: OffsetDateTime::UNIX_EPOCH,
            key: None,
            question: false,
            answers: None,
        }];
        let records = vec![request.clone()];
        let compact = inbox(&records, false);
        for field in ["kind", "work_mode", "paths", "body", "expects_reply"] {
            assert_eq!(compact[0][field], json!(request)[field]);
        }
        assert_eq!(compact[0]["request_id"], request.id);
        assert_eq!(
            compact[0]["updates"][0]["author"]["agent_session_id"],
            json!(request.from.agent_session_id)
        );
        assert!(compact[0]["updates"][0]["author"].get("room").is_none());
        assert!(!compact.to_string().contains("/private/project"));
        assert!(compact[0].get("provenance").is_none());
        let full = inbox(&records, true);
        let restored: Vec<CollaborationRequest> = serde_json::from_value(full.clone()).unwrap();
        assert_eq!(serde_json::to_value(restored).unwrap(), full);
        assert_eq!(full[0], json!(request));
        assert!(compact.to_string().len() < full.to_string().len());
    }
    fn overhead_case(body: String) -> CollaborationRequest {
        let mut request = fixture();
        request.id = "req_0123456789abcdef_1".into();
        request.from.agent_session_id = "01a1820e-a385-79d0-acfd-8ebda41e2d5b".into();
        request.from.pane = "rmux:%290".into();
        request.from.cwd = Some("unused-audit".repeat(500));
        request.created_at = OffsetDateTime::now_utc();
        request.body = body;
        request.paths.clear();
        request.artifacts.clear();
        request.links.clear();
        request
    }

    fn overhead_measurement(name: &str, request: &CollaborationRequest) -> Value {
        let data = inbox(std::slice::from_ref(request), false);
        let cli = data.to_string().len() + 1;
        let mcp = json!({"requests":data}).to_string();
        let escaped = json!(request.body).to_string().len() - 2;
        let body = request.body.len();
        let mut payload = escaped + json!(request.paths).to_string().len();
        for key in ["task_contract", "attempt", "artifacts", "links"] {
            if let Some(value) = data[0].get(key) {
                payload += value.to_string().len();
            }
        }
        payload += request
            .updates
            .iter()
            .map(|update| json!(update.body).to_string().len() - 2)
            .sum::<usize>();
        // MCP text payload and JSON wire bytes are different measurements.
        let wire = json!({"content":[{"type":"text","text":mcp}]})
            .to_string()
            .len();
        json!({"case":name,"body_utf8_bytes":body,"escaped_body_bytes":escaped,
            "json_escape_bytes":escaped-body,"cli_stdout_bytes":cli,
            "extra_over_raw_body_bytes":cli-body,"extra_over_raw_body_pct":f64::from(u32::try_from(cli-body).unwrap())/f64::from(u32::try_from(body).unwrap())*100.0,
            "instruction_value_bytes":payload,"structural_extra_bytes":cli-payload,
            "mcp_text_bytes":mcp.len(),"serialized_mcp_result_bytes":wire, "sender_routing_receipt_bytes":acknowledgement(request,false).to_string().len()+1, "legacy_sender_full_record_bytes":serde_json::to_string_pretty(request).unwrap().len()+1})
    }

    #[test]
    fn inbox_overhead_is_bounded_above_body_and_required_payload_values() {
        let mut cases = vec![
            ("ascii_100", overhead_case("x".repeat(100))),
            (
                "korean_4k",
                overhead_case(format!("{}x", "한".repeat(1365))),
            ),
            (
                "escaped",
                overhead_case(
                    [
                        char::from(34),
                        char::from(92),
                        char::from(10),
                        char::from(9),
                    ]
                    .iter()
                    .collect::<String>()
                    .repeat(128),
                ),
            ),
        ];
        let mut contracted = overhead_case("review this revision".into());
        let mut value = json!(contracted);
        value["task_contract"] = json!({"version":1,"task_id":"review","objective":"Review this revision","acceptance_criteria":["check compatibility"],"basis_revision":"a".repeat(40)});
        value["attempt"] =
            json!({"id":"attempt-test","task_id":"review","basis_revision":"a".repeat(40)});
        contracted = serde_json::from_value(value).unwrap();
        cases.push(("contract", contracted));
        let mut amended = overhead_case("original instructions".into());
        amended.updates = (1..=3)
            .map(|sequence| CollaborationUpdate {
                sequence,
                author: amended.from.clone(),
                body: format!("required guidance {sequence}"),
                at: OffsetDateTime::UNIX_EPOCH,
                key: None,
                question: false,
                answers: None,
            })
            .collect();
        cases.push(("three_updates", amended));
        let mut report = Vec::new();
        for (name, request) in &cases {
            let measured = overhead_measurement(name, request);
            let budget = 240 + request.updates.len() * 140;
            assert!(
                measured["structural_extra_bytes"].as_u64().unwrap() <= budget as u64,
                "{measured}; budget={budget}"
            );
            let data = inbox_instruction(request);
            for field in ["body", "kind", "work_mode", "expects_reply"] {
                assert_eq!(data[field], json!(request)[field]);
            }
            assert_eq!(data["paths"], json!(request.paths));
            assert!(data.get("to").is_none());
            assert!(data.get("run_id").is_none());
            assert!(data.get("final_reply_received").is_none());
            assert!(data.get("delivery_state").is_none());
            assert!(data["from"].get("room").is_none());
            assert!(data.get("requested_basis_revision").is_none());
            if let Some(contract) = &request.task_contract {
                assert_eq!(data["task_contract"], json!(contract));
                assert_eq!(data["attempt"], json!(request.attempt));
            }
            if !request.updates.is_empty() {
                assert_eq!(
                    data["updates"].as_array().unwrap().len(),
                    request.updates.len()
                );
                assert_eq!(data["updates"][0]["body"], request.updates[0].body);
                assert_eq!(data["next_after_update"], 3);
                assert_eq!(data["first_retained_sequence"], 1);
            }
            report.push(measured);
        }
        // A regression to the old physical sender endpoint must exceed the
        // base budget, even though all functional instruction fields remain.
        let mut bloated = inbox_instruction(&cases[0].1);
        bloated["from"] = endpoint(&cases[0].1.from);
        assert!(json!([bloated]).to_string().len() + 1 - cases[0].1.body.len() > 240);
        assert_eq!(
            report[0]["structural_extra_bytes"],
            report[1]["structural_extra_bytes"]
        );
        assert_eq!(
            report[1]["structural_extra_bytes"],
            report[2]["structural_extra_bytes"]
        );
        if let Ok(path) = std::env::var("TEND_OVERHEAD_REPORT") {
            if let Ok(source) = std::env::var("TEND_OVERHEAD_REQUEST") {
                let requests: Vec<CollaborationRequest> =
                    serde_json::from_slice(&std::fs::read(source).unwrap()).unwrap();
                report.push(overhead_measurement("previous_live_body", &requests[0]));
            }
            std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        }
    }

    #[test]
    fn instruction_projection_retains_authority_context_and_omits_only_unneeded_routing() {
        let mut request = overhead_case("note".into());
        request.from.console = true;
        request.expects_reply = false;
        request.thread_id = Some(request.id.clone());
        request.parent_request_id = Some("parent".into());
        request.superseded_by = Some("replacement".into());
        let value = inbox_instruction(&request);
        assert_eq!(value["from"]["console"], true);
        assert_eq!(value["expects_reply"], false);
        assert_eq!(value["paths"], json!([]));
        assert_eq!(value["superseded_by"], "replacement");
        assert_eq!(value["parent_request_id"], "parent");
        assert!(value.get("thread_id").is_none());
        let mut raw = json!(request);
        raw["provenance"] =
            json!({"client_kind":"watch","origin_match":"mismatched","caller_pid":42});
        raw["to_slot"] = json!({"room":{"host":"local","window_id":"@1"},"role":"reviewer"});
        let request: CollaborationRequest = serde_json::from_value(raw).unwrap();
        let value = inbox_instruction(&request);
        assert_eq!(value["provenance"]["origin_match"], "mismatched");
        assert!(value["provenance"].get("caller_pid").is_none());
        assert_eq!(value["to_slot"]["role"], "reviewer");
        let mut stale = request.clone();
        stale.created_at = OffsetDateTime::now_utc() - time::Duration::hours(2);
        assert!(
            inbox_instruction(&stale)["request_age_minutes"]
                .as_i64()
                .unwrap()
                >= 120
        );
        assert!(inbox_instruction(&request)
            .get("request_age_minutes")
            .is_none());
        assert_eq!(
            inbox(std::slice::from_ref(&request), true)[0],
            json!(request)
        );
    }
    #[test]
    fn acknowledgements_do_not_repeat_supplied_bodies_and_full_remains_lossless() {
        let mut request = fixture();
        request.body = "original-body-marker".repeat(512);
        let first = acknowledgement(&request, false);
        assert!(first.get("body").is_none());
        assert!(first.get("to").is_some());
        request.reply = Some(CollaborationReply {
            submission: None,
            operator_approval: None,
            status: RequestStatus::Completed,
            body: "reply-body-marker".repeat(512),
            artifacts: vec![],
            at: OffsetDateTime::UNIX_EPOCH,
            report: None,
        });
        request.status = RequestStatus::Completed;
        let ack = acknowledgement(&request, false);
        assert_eq!(ack["reported_status"], "completed");
        assert_eq!(ack["final_reply_received"], true);
        assert!(ack.to_string().len() < 220);
        assert!(ack.get("from").is_none());
        assert!(ack.get("reply").is_none());
        assert_eq!(acknowledgement(&request, true), json!(request));
        request.reply = None;
        request.status = RequestStatus::Cancelled;
        assert_eq!(
            acknowledgement(&request, false)["delivery_state"],
            "cancelled"
        );
    }
}

#[cfg(test)]
mod short_call_tests {
    use super::*;
    #[test]
    fn short_result_retains_reply_warnings_lineage_and_real_recipient() {
        let mut request = fixture();
        request.to.alias = Some("reviewer".into());
        request.to.roles = vec!["reviewer".into()];
        request.rebound_from = vec!["previous-worker".into()];
        for status in ["completed", "blocked", "declined", "failed"] {
            let original = json!({"request_id":request.id,"thread_id":request.id,
                "from":request.from,"to":request.to,"selected_peer":{"agent_session_id":"stale-selection"},
                "sent":true,"final_reply_received":true,"reported_status":status,
                "reply":{"body":"complete original reply","status":status,"artifacts":["proof"]},
                "selection_reason":"explicit","expanded_skill":null,"spawned":null,
                "parent_request_id":null,"workspace_id":null,"work_id":null,"run_id":null,
                "result_applicability":"superseded","superseded_by":"next-request"});
            let compact = short_call_outcome(original.clone(), &request);
            assert_eq!(compact["reply"], original["reply"]);
            assert_eq!(compact["selected_peer"]["alias"], "reviewer");
            assert_eq!(compact["selected_peer"]["roles"], json!(["reviewer"]));
            assert_eq!(
                compact["original_selected_peer"]["agent_session_id"],
                "stale-selection"
            );
            assert_eq!(compact["rebound_from"], json!(["previous-worker"]));
            assert_eq!(compact["reported_status"], status);
            assert_eq!(compact["result_applicability"], "superseded");
            assert_eq!(compact["superseded_by"], "next-request");
            assert_eq!(
                compact["selected_peer"]["agent_session_id"],
                request.to.agent_session_id
            );
            assert!(compact.get("from").is_none() && compact.get("to").is_none());
            assert!(compact.get("thread_id").is_none() && compact.get("spawned").is_none());
            assert!(compact.to_string().len() < original.to_string().len());
            let mut threaded = original;
            threaded["thread_id"] = json!("parent-thread");
            threaded["parent_request_id"] = json!("parent");
            threaded["spawned"] = json!({"pane":"%2"});
            threaded["work_id"] = json!("work");
            threaded["expanded_skill"] = json!("review");
            let compact = short_call_outcome(threaded.clone(), &request);
            for key in [
                "thread_id",
                "parent_request_id",
                "spawned",
                "work_id",
                "expanded_skill",
            ] {
                assert_eq!(compact[key], threaded[key]);
            }
        }
    }

    #[test]
    fn external_reply_and_late_reply_are_sanitized_and_marked_untrusted() {
        use tend::collaboration::CollaborationReply;
        use time::OffsetDateTime;
        // Finding 5: a reply (or late reply) to an EXTERNAL assignment was
        // authored by the external participant, so the shared outcome
        // projection must escape terminal controls and mark the source so a
        // CLI/MCP reader never mistakes it for a trusted local result.
        let mut request = fixture();
        request.to = tend::collaboration::Participant::external("dots", "eng-1");
        request.status = RequestStatus::Completed;
        let evil = "done\u{1b}[2Jcleared";
        request.reply = Some(CollaborationReply {
            submission: None,
            operator_approval: None,
            status: RequestStatus::Completed,
            body: evil.into(),
            artifacts: vec![],
            at: OffsetDateTime::UNIX_EPOCH,
            report: None,
        });
        request.late_replies = vec![CollaborationReply {
            submission: None,
            operator_approval: None,
            status: RequestStatus::Completed,
            body: "late\u{7}bell".into(),
            artifacts: vec![],
            at: OffsetDateTime::UNIX_EPOCH,
            report: None,
        }];
        let value = outcome(&request);
        assert_eq!(value["reply"]["untrusted"], json!(true));
        assert_eq!(value["reply"]["source"], json!("external"));
        // The escape sequence is rendered visible, not passed through raw.
        let body = value["reply"]["body"].as_str().unwrap();
        assert!(!body.contains('\u{1b}'), "escape control must be escaped");
        assert!(body.contains("\\x1b"), "control shown as visible escape");
        assert_eq!(value["late_replies"][0]["untrusted"], json!(true));
        assert_eq!(value["late_replies"][0]["source"], json!("external"));
        assert!(!value["late_replies"][0]["body"]
            .as_str()
            .unwrap()
            .contains('\u{7}'));

        // A reply to a LOCAL (pane) assignment carries no untrusted marker.
        let mut local = fixture();
        local.status = RequestStatus::Completed;
        local.reply = Some(CollaborationReply {
            submission: None,
            operator_approval: None,
            status: RequestStatus::Completed,
            body: "trusted local result".into(),
            artifacts: vec![],
            at: OffsetDateTime::UNIX_EPOCH,
            report: None,
        });
        let local_value = outcome(&local);
        assert!(local_value["reply"].get("untrusted").is_none());
        assert!(local_value["reply"].get("source").is_none());
    }
}
