//! Token-lean MCP reply reads.
//!
//! Bodies are omitted only for a call that names its conversation
//! (Codex `_meta.threadId`, or a session id the host sends); a pane or a
//! long-lived `tend mcp` process is not a conversation.
//!
//! A peer's reply body is most of what a report or wait result carries, and
//! agents read the same reply again and again: `tend_wait` and then
//! `tend_inbox(view=report)`, or a report read two to four times while they
//! work. Every copy stays in the model's context for the rest of the
//! conversation. This module remembers, per calling session, which reply
//! bodies this `tend mcp` process has already returned, and replaces a repeat
//! with a short note that says how to read the body again
//! (`include_body=true`). A reply that changed since (new body, status, late
//! reply) is returned in full.
//!
//! It also drops the envelope a requester never needs in these results: its
//! own `from` endpoint, the room/socket copies inside endpoints, and the
//! delivery diagnostics of a request that is closed with a reply.
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{LazyLock, Mutex};

use serde_json::{json, Value};
use tend::collaboration::CollaborationRequest;

/// Replies remembered per caller; older ones are returned in full again.
const PER_CALLER: usize = 256;
/// Callers remembered per process (one per agent, more under a shared
/// Codex app-server).
const CALLERS: usize = 64;

#[derive(Default)]
struct Ledger {
    callers: HashMap<String, VecDeque<(String, u64, String)>>,
    order: VecDeque<String>,
}

static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(Mutex::default);

/// Whether the caller asked to see the body again.
pub(crate) fn wants_body(args: &Value) -> bool {
    ["include_body", "full"]
        .iter()
        .any(|key| args.get(key).and_then(Value::as_bool) == Some(true))
}

fn fingerprint(request: &CollaborationRequest) -> Option<u64> {
    let reply = request.reply.as_ref()?;
    let mut hasher = DefaultHasher::new();
    request.id.hash(&mut hasher);
    reply.body.hash(&mut hasher);
    serde_json::to_string(&reply.status)
        .unwrap_or_default()
        .hash(&mut hasher);
    reply.at.unix_timestamp_nanos().hash(&mut hasher);
    serde_json::to_string(&reply.report)
        .unwrap_or_default()
        .hash(&mut hasher);
    request.late_replies.len().hash(&mut hasher);
    Some(hasher.finish())
}

/// When this caller was already given this exact reply, the time it was;
/// otherwise returns `None` and, when `record`, records it as given now.
fn seen_before(caller: &str, request: &CollaborationRequest, record: bool) -> Option<String> {
    let print = fingerprint(request)?;
    let mut ledger = LEDGER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entries) = ledger.callers.get(caller) {
        if let Some((_, _, at)) = entries
            .iter()
            .find(|(id, seen, _)| *id == request.id && *seen == print)
        {
            return Some(at.clone());
        }
    }
    if !record {
        return None;
    }
    if !ledger.callers.contains_key(caller) {
        if ledger.order.len() >= CALLERS {
            if let Some(oldest) = ledger.order.pop_front() {
                ledger.callers.remove(&oldest);
            }
        }
        ledger.order.push_back(caller.to_owned());
    }
    let entries = ledger.callers.entry(caller.to_owned()).or_default();
    entries.retain(|(id, _, _)| *id != request.id);
    if entries.len() >= PER_CALLER {
        entries.pop_front();
    }
    let now = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    entries.push_back((request.id.clone(), print, now));
    None
}

/// Replaces a reply body this conversation already received with a note,
/// unless `force_body`. Records a first delivery. `value` must carry `reply`
/// at its top level (outcome projections do).
///
/// `conversation` must identify one model conversation (a host-supplied
/// thread/session id on this call). A pane or process outlives its
/// conversation (`/clear`, a new TUI session in the same pane), so without
/// such an id the body is always returned and nothing is recorded.
///
/// `record` is false when the host may have stopped waiting for this result
/// (a long-blocking call the person interrupted, or one past the host's tool
/// timeout): the server cannot tell whether the model ever saw it, and
/// `notifications/cancelled` is not honoured, so such a result never makes a
/// later read omit the body. It still omits a body recorded earlier.
pub(crate) fn dedupe_reply(
    conversation: Option<&str>,
    request: &CollaborationRequest,
    value: &mut Value,
    force_body: bool,
    record: bool,
) {
    let Some(caller) = conversation.map(str::trim).filter(|id| !id.is_empty()) else {
        return;
    };
    let caller = &format!("conversation:{caller}");
    if request.reply.is_none() || value.get("reply").is_none() {
        return;
    }
    if force_body {
        // A forced read is a delivery too: a later plain read is a repeat.
        let _ = seen_before(caller, request, record);
        return;
    }
    let Some(first) = seen_before(caller, request, record) else {
        return;
    };
    let Some(reply) = value.get_mut("reply").and_then(Value::as_object_mut) else {
        return;
    };
    let had_report = reply
        .remove("report")
        .is_some_and(|report| !report.is_null());
    if reply.remove("body").is_none() && !had_report {
        return;
    }
    reply.insert(
        "body_omitted".into(),
        json!(format!(
            "unchanged; this reply was already returned to this session at {first}. \
             If it is no longer in your context, read it again with \
             tend_inbox(view=report, request_id={:?}, include_body=true).",
            request.id
        )),
    );
    if let Some(late) = value.get_mut("late_replies").and_then(Value::as_array_mut) {
        for entry in late {
            if let Some(entry) = entry.as_object_mut() {
                entry.remove("body");
            }
        }
    }
}

/// An endpoint without the copies of where its room lives.
pub(crate) fn compact_endpoint(endpoint: &mut Value) {
    if let Some(object) = endpoint.as_object_mut() {
        object.remove("room");
        object.remove("socket");
        object.retain(|_, value| !value.is_null());
    }
}

/// A requester's view of its own request's outcome: no `from` (the caller),
/// a compact `to`, no `thread_id` equal to the request id, and no delivery
/// diagnostics once the request is closed with its reply.
pub(crate) fn compact_outcome(value: &mut Value, request: &CollaborationRequest) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object.remove("from");
    if let Some(to) = object.get_mut("to") {
        compact_endpoint(to);
    }
    if object.get("thread_id").and_then(Value::as_str) == Some(request.id.as_str()) {
        object.remove("thread_id");
    }
    if request.status.is_terminal()
        && request.reply.is_some()
        && !request.peer_interrupted()
        && request.interruption.is_none()
    {
        object.remove("delivery_diagnostics");
    }
    object.retain(|_, value| !value.is_null());
}

/// A listed message: endpoints without room/socket copies.
pub(crate) fn compact_message(value: &mut Value) {
    for key in ["from", "to", "initiator"] {
        if let Some(endpoint) = value.get_mut(key) {
            compact_endpoint(endpoint);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::collaboration::{CollaborationReply, RequestStatus};

    fn completed(id: &str, body: &str) -> CollaborationRequest {
        let mut request = crate::collaboration_output::fixture();
        request.id = id.into();
        request.thread_id = Some(id.into());
        request.status = RequestStatus::Completed;
        request.reply = Some(CollaborationReply {
            submission: None,
            operator_approval: None,
            report: None,
            status: RequestStatus::Completed,
            body: body.into(),
            artifacts: vec![],
            at: time::OffsetDateTime::UNIX_EPOCH,
        });
        request
    }

    fn bytes(value: &Value) -> usize {
        serde_json::to_string(value).unwrap().len()
    }

    #[test]
    fn a_repeated_read_of_the_same_reply_omits_its_body() {
        let caller = Some("ledger-repeat");
        let request = completed("req_ledger_repeat_1", &"검토 결과 ".repeat(800));
        let mut first = crate::collaboration_output::outcome(&request);
        dedupe_reply(caller, &request, &mut first, false, true);
        assert_eq!(first["reply"]["body"], request.reply.as_ref().unwrap().body);

        let mut again = crate::collaboration_output::outcome(&request);
        let before = bytes(&again);
        dedupe_reply(caller, &request, &mut again, false, true);
        assert!(again["reply"].get("body").is_none());
        assert!(again["reply"]["body_omitted"]
            .as_str()
            .unwrap()
            .contains("include_body=true"));
        assert_eq!(again["reply"]["status"], "completed");
        assert_eq!(again["reported_status"], "completed");
        let after = bytes(&again);
        eprintln!("repeat_report_bytes: before={before}, after={after}");
        assert!(after * 10 < before, "{after} vs {before}");

        // Asked for explicitly: the body comes back.
        let mut forced = crate::collaboration_output::outcome(&request);
        dedupe_reply(caller, &request, &mut forced, true, true);
        assert_eq!(
            forced["reply"]["body"],
            request.reply.as_ref().unwrap().body
        );
    }

    #[test]
    fn without_a_conversation_id_the_body_is_returned_every_time() {
        let request = completed("req_ledger_anonymous_1", &"본문 ".repeat(200));
        for id in [None, Some(""), Some("  "), None] {
            let mut value = crate::collaboration_output::outcome(&request);
            dedupe_reply(id, &request, &mut value, false, true);
            assert_eq!(value["reply"]["body"], request.reply.as_ref().unwrap().body);
            assert!(value["reply"].get("body_omitted").is_none());
        }
        // An anonymous read records nothing a later named read could match.
        let mut named = crate::collaboration_output::outcome(&request);
        dedupe_reply(Some("ledger-anonymous"), &request, &mut named, false, true);
        assert_eq!(named["reply"]["body"], request.reply.as_ref().unwrap().body);
    }

    #[test]
    fn a_changed_reply_or_another_session_gets_the_body() {
        let caller = Some("ledger-changed");
        let mut request = completed("req_ledger_changed_1", "first answer");
        let mut value = crate::collaboration_output::outcome(&request);
        dedupe_reply(caller, &request, &mut value, false, true);

        let mut other = crate::collaboration_output::outcome(&request);
        dedupe_reply(Some("ledger-other"), &request, &mut other, false, true);
        assert_eq!(other["reply"]["body"], "first answer");

        request.reply.as_mut().unwrap().body = "corrected answer".into();
        let mut changed = crate::collaboration_output::outcome(&request);
        dedupe_reply(caller, &request, &mut changed, false, true);
        assert_eq!(changed["reply"]["body"], "corrected answer");
    }

    #[test]
    fn a_result_the_host_may_have_abandoned_never_hides_a_later_body() {
        let caller = Some("ledger-abandoned");
        let request = completed("req_ledger_abandoned_1", "reply nobody saw");
        // A long wait the person interrupted: returned, but not recorded.
        let mut abandoned = crate::collaboration_output::outcome(&request);
        dedupe_reply(caller, &request, &mut abandoned, false, false);
        assert_eq!(abandoned["reply"]["body"], "reply nobody saw");
        let mut next = crate::collaboration_output::outcome(&request);
        dedupe_reply(caller, &request, &mut next, false, true);
        assert_eq!(next["reply"]["body"], "reply nobody saw");
        // Once recorded by a prompt read, an unrecorded read still omits.
        let mut repeat = crate::collaboration_output::outcome(&request);
        dedupe_reply(caller, &request, &mut repeat, false, false);
        assert!(repeat["reply"].get("body").is_none());
    }

    #[test]
    fn a_requester_outcome_drops_its_own_endpoint_and_closed_diagnostics() {
        let request = completed("req_ledger_envelope_1", "ok");
        let full = crate::collaboration_output::outcome(&request);
        let mut compact = full.clone();
        compact_outcome(&mut compact, &request);
        for key in ["from", "delivery_diagnostics", "thread_id"] {
            assert!(full.get(key).is_some(), "fixture lacks {key}");
            assert!(compact.get(key).is_none(), "kept {key}");
        }
        assert!(compact["to"].get("room").is_none());
        assert!(compact["to"].get("socket").is_none());
        assert_eq!(compact["to"]["pane"], full["to"]["pane"]);
        assert_eq!(compact["reply"], full["reply"]);
        assert_eq!(compact["delivery_state"], "reply_received");
        eprintln!(
            "report_envelope_bytes: before={}, after={}",
            bytes(&full),
            bytes(&compact)
        );
        assert!(bytes(&compact) + 300 < bytes(&full));

        // An open request keeps the diagnostics that say what to do next.
        let mut open = crate::collaboration_output::fixture();
        open.status = RequestStatus::Claimed;
        let mut value = crate::collaboration_output::outcome(&open);
        compact_outcome(&mut value, &open);
        assert!(value.get("delivery_diagnostics").is_some());
    }

    #[test]
    fn listed_messages_keep_identity_without_room_copies() {
        let request = crate::collaboration_output::fixture();
        let full = crate::collaboration_output::message(&request, false);
        let mut compact = full.clone();
        compact_message(&mut compact);
        for side in ["from", "to"] {
            assert_eq!(compact[side]["pane"], full[side]["pane"]);
            assert_eq!(compact[side]["agent_kind"], full[side]["agent_kind"]);
            assert!(compact[side].get("room").is_none());
        }
        assert!(bytes(&compact) < bytes(&full));
    }
}
