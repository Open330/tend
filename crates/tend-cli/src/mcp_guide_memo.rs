//! Repeat `tend_guide` reads in one conversation return only what changed.
//!
//! The collaboration guide is mostly static (guardrails, transport contract,
//! launch preferences, workflows) around a small live part (`room`,
//! `capabilities`, `next_step`). Long sessions re-read it many times; each
//! copy re-enters the model's context. After the first full copy for a
//! conversation, an identical static part is replaced by a short marker and
//! the live part is still returned. `refresh=true` always returns everything,
//! for a conversation whose context lost the first copy (compaction).
//!
//! Keyed by the caller's conversation id (`_meta` thread/session id), never by
//! the MCP process alone: one Codex app-server process serves many threads,
//! and a Claude process can start a new conversation (`/clear`) without
//! restarting its MCP server. Without a conversation id nothing is memoized.
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

/// Keys of the guide that describe this moment rather than the rules.
const LIVE_KEYS: &[&str] = &["room", "capabilities", "next_step"];

/// Conversations remembered per MCP process; a bound on a long-lived shared
/// app-server, cleared wholesale (the cost is one extra full copy each).
const MAX_CONVERSATIONS: usize = 256;

static DELIVERED: Mutex<Option<HashMap<(String, bool), u64>>> = Mutex::new(None);

fn static_revision(guide: &Value) -> Option<u64> {
    let object = guide.as_object()?;
    let mut hasher = DefaultHasher::new();
    for (key, value) in object {
        if LIVE_KEYS.contains(&key.as_str()) {
            continue;
        }
        key.hash(&mut hasher);
        value.to_string().hash(&mut hasher);
    }
    Some(hasher.finish())
}

/// The guide to return for `conversation`. The first read (or any read after
/// the static part changed, or with `refresh`) is the full guide; a repeat
/// keeps the live keys and replaces the rest with `static_guide`.
pub(crate) fn compact_repeat(
    guide: Value,
    conversation: Option<&str>,
    workflows: bool,
    refresh: bool,
) -> Value {
    let Some(conversation) = conversation.map(str::trim).filter(|id| !id.is_empty()) else {
        return guide;
    };
    let Some(revision) = static_revision(&guide) else {
        return guide;
    };
    let Ok(mut delivered) = DELIVERED.lock() else {
        return guide;
    };
    let delivered = delivered.get_or_insert_with(HashMap::new);
    let key = (conversation.to_string(), workflows);
    if !refresh && delivered.get(&key) == Some(&revision) {
        let mut compact = serde_json::Map::new();
        if let Some(object) = guide.as_object() {
            for live in LIVE_KEYS {
                if let Some(value) = object.get(*live) {
                    compact.insert((*live).to_string(), value.clone());
                }
            }
        }
        compact.insert(
            "static_guide".into(),
            json!({
                "unchanged": true,
                "revision": format!("{revision:016x}"),
                "note": "Guardrails, transport contract and launch preferences are unchanged since this conversation's first tend_guide. If that copy is no longer in your context, call tend_guide(refresh=true)."
            }),
        );
        return Value::Object(compact);
    }
    if delivered.len() >= MAX_CONVERSATIONS && !delivered.contains_key(&key) {
        delivered.clear();
    }
    delivered.insert(key, revision);
    guide
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guide(rule: &str, peers: u32) -> Value {
        json!({
            "room": {"peers": peers},
            "capabilities": {"human_actions": true},
            "next_step": "x",
            "guardrails": [rule],
            "transport_contract": {"timeout": "t"},
        })
    }

    #[test]
    fn repeat_read_keeps_live_state_and_drops_unchanged_rules() {
        let id = "conv-repeat";
        let first = compact_repeat(guide("a", 1), Some(id), false, false);
        assert!(first.get("guardrails").is_some(), "first read is full");
        let second = compact_repeat(guide("a", 2), Some(id), false, false);
        assert!(second.get("guardrails").is_none());
        assert!(second.get("transport_contract").is_none());
        assert_eq!(second["room"]["peers"], 2, "live state is fresh");
        assert_eq!(second["static_guide"]["unchanged"], true);
    }

    #[test]
    fn refresh_changed_rules_and_other_conversations_get_full_guide() {
        let id = "conv-refresh";
        compact_repeat(guide("a", 1), Some(id), false, false);
        let refreshed = compact_repeat(guide("a", 1), Some(id), false, true);
        assert!(
            refreshed.get("guardrails").is_some(),
            "refresh=true is full"
        );
        let changed = compact_repeat(guide("b", 1), Some(id), false, false);
        assert!(
            changed.get("guardrails").is_some(),
            "changed rules are full"
        );
        let other = compact_repeat(guide("b", 1), Some("conv-other"), false, false);
        assert!(other.get("guardrails").is_some(), "per conversation");
        let workflows = compact_repeat(guide("b", 1), Some(id), true, false);
        assert!(workflows.get("guardrails").is_some(), "per workflows flag");
    }

    #[test]
    fn without_a_conversation_id_every_read_is_full() {
        for conversation in [None, Some(" ")] {
            compact_repeat(guide("a", 1), conversation, false, false);
            let again = compact_repeat(guide("a", 1), conversation, false, false);
            assert!(again.get("guardrails").is_some());
        }
    }
}
