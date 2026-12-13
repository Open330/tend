//! One redactor for every response a reader other than the operator gets:
//! every word shaped like an external row's id (`xreq_…`, `xdispatch-…`,
//! [`crate::collaboration::EXTERNAL_ID_PREFIXES`]), whole or cut off at a
//! line's edge, in any string at any depth, becomes [`PLACEHOLDER`]. It
//! reads the shape alone, never the store, so no answer can tell whether a
//! value names a row that exists. It backs up the per-field rules
//! (cards and fields left out, generic titles), so free text that names an
//! external row (a question's `decision.needed`, an answer, a summary, a
//! waiting agent's message) never shows the id, whatever field holds it.

use std::collections::HashSet;
use std::hash::BuildHasher;

/// `hello` capability: the daemon redacts every device read it answers
/// (decision queue with `external: hide`, history with `hide_external`,
/// Bulk Older for the `ios` surface, review and question receipts, pane
/// captures) with [`redact_value`], and classifies
/// waiting agents' messages, provider approval cards and Older titles for a
/// device ([`crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY`]).
pub const DEVICE_REDACTION_CAPABILITY: &str = "device_redaction_v2";

/// What an external row's id reads as for a reader other than the operator.
pub const PLACEHOLDER: &str = "[external]";

/// A cut-off word shorter than this is never taken for part of an id
/// (`req`, `dispatch` alone are ordinary words).
const MIN_PARTIAL: usize = 6;

fn id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// Only what a shortened text adds at a cut: blanks and an ellipsis.
fn cut_filler(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_whitespace() || matches!(c, '…' | '.'))
}

/// Whether `word`, ending a line, is the cut-off start of a known id: long
/// enough, past an id's separator, and a proper prefix.
fn partial_prefix<S: BuildHasher>(word: &str, ids: &HashSet<String, S>) -> bool {
    word.len() >= MIN_PARTIAL
        && word[..word.len() - 1].contains(['_', '-'])
        && ids
            .iter()
            .any(|id| id.len() > word.len() && id.starts_with(word))
}

/// Whether `word`, starting a line, is the cut-off end of a known id (a
/// tail cut at the front, a wrapped terminal line): long enough, with a
/// digit, and a proper suffix.
fn partial_suffix<S: BuildHasher>(word: &str, ids: &HashSet<String, S>) -> bool {
    word.len() >= MIN_PARTIAL
        && word.bytes().any(|b| b.is_ascii_digit())
        && ids
            .iter()
            .any(|id| id.len() > word.len() && id.ends_with(word))
}

/// Whether `text` names one of `ids`, whole or cut off at a line's edge:
/// the row-level reading agent records and event frames use to leave a
/// field out ([`crate::collaboration::omit_external_mentions`]). Not used
/// to rewrite any answer: that is [`redact_text`], by shape alone.
#[must_use]
pub fn names_known_id<S: BuildHasher>(text: &str, ids: &HashSet<String, S>) -> bool {
    known_id_redaction(text, ids).is_some()
}

fn known_id_redaction<S: BuildHasher>(text: &str, ids: &HashSet<String, S>) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let mut words = Vec::new();
    let mut start = None;
    for (at, c) in text.char_indices() {
        if id_char(c) {
            start.get_or_insert(at);
        } else if let Some(from) = start.take() {
            words.push((from, at));
        }
    }
    if let Some(from) = start {
        words.push((from, text.len()));
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut changed = false;
    // Each word looks only at the gap to its neighbours: linear in `text`.
    for (index, &(from, to)) in words.iter().enumerate() {
        let word = &text[from..to];
        let after = &text[to..words.get(index + 1).map_or(text.len(), |w| w.0)];
        let ends_line = match after.find('\n') {
            Some(newline) => cut_filler(&after[..newline]),
            None => index + 1 == words.len() && cut_filler(after),
        };
        let before = &text[index.checked_sub(1).map_or(0, |i| words[i].1)..from];
        let starts_line = match before.rfind('\n') {
            Some(newline) => cut_filler(&before[newline + 1..]),
            None => index == 0 && cut_filler(before),
        };
        let hidden = ids.contains(word)
            || (ends_line && partial_prefix(word, ids))
            || (starts_line && partial_suffix(word, ids));
        if hidden {
            out.push_str(&text[copied..from]);
            out.push_str(PLACEHOLDER);
            copied = to;
            changed = true;
        }
    }
    out.push_str(&text[copied..]);
    changed.then_some(out)
}

/// Whether `word` has an external row id's shape, whole or as its
/// cut-off start ([`crate::collaboration::EXTERNAL_ID_PREFIXES`]).
fn external_start(word: &str) -> bool {
    crate::collaboration::external_id_shape(word)
}

/// Whether `word`, starting a line, is the cut-off end of an external id
/// (a tail cut at the front, a wrapped terminal line): long enough, ending
/// as every external id ends (`_x`, `-x`), and before that either holding a
/// digit or made only of an id tail's characters (lowercase hex, `_`, `-`).
fn external_end(word: &str) -> bool {
    let Some(rest) = word.strip_suffix("_x").or_else(|| word.strip_suffix("-x")) else {
        return false;
    };
    word.len() >= MIN_PARTIAL
        && (rest.bytes().any(|b| b.is_ascii_digit())
            || rest.bytes().all(|b| matches!(b, b'a'..=b'f' | b'_' | b'-')))
}

/// `text` with every word shaped like an external row's id
/// ([`crate::collaboration::EXTERNAL_ID_PREFIXES`]), or its cut-off start,
/// replaced by [`PLACEHOLDER`], and a line's first word that is the cut-off
/// end of one too. It reads the text alone, never which rows exist, so a
/// value a caller sent and gets back reads the same whether or not such a
/// row exists. `None` when nothing changed.
#[must_use]
pub fn redact_text(text: &str) -> Option<String> {
    let words = words(text);
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut changed = false;
    for (index, &(from, to)) in words.iter().enumerate() {
        let word = &text[from..to];
        let before = &text[index.checked_sub(1).map_or(0, |i| words[i].1)..from];
        let starts_line = match before.rfind('\n') {
            Some(newline) => cut_filler(&before[newline + 1..]),
            None => index == 0 && cut_filler(before),
        };
        if external_start(word) || (starts_line && external_end(word)) {
            out.push_str(&text[copied..from]);
            out.push_str(PLACEHOLDER);
            copied = to;
            changed = true;
        }
    }
    out.push_str(&text[copied..]);
    changed.then_some(out)
}

fn words(text: &str) -> Vec<(usize, usize)> {
    let mut words = Vec::new();
    let mut start = None;
    for (at, c) in text.char_indices() {
        if id_char(c) {
            start.get_or_insert(at);
        } else if let Some(from) = start.take() {
            words.push((from, at));
        }
    }
    if let Some(from) = start {
        words.push((from, text.len()));
    }
    words
}

/// [`redact_text`] over every string of `value`, at any depth. An object
/// entry whose key has the shape is left out.
pub fn redact_value(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => {
            if let Some(redacted) = redact_text(text) {
                *text = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_value(item);
            }
        }
        Value::Object(fields) => {
            fields.retain(|key, _| redact_text(key).is_none());
            for field in fields.values_mut() {
                redact_value(field);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// [`redact_value`] over a typed response, through its JSON form. A value
/// that does not read back after redaction (it never should: only strings
/// change) is replaced by its default, so nothing unredacted is returned.
pub fn redact_typed<T>(typed: &mut T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + Default,
{
    let redacted = serde_json::to_value(&*typed).ok().and_then(|mut value| {
        redact_value(&mut value);
        serde_json::from_value(value).ok()
    });
    *typed = redacted.unwrap_or_else(|| {
        tracing::warn!("a redacted response did not read back; sending it empty");
        T::default()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> HashSet<String> {
        ["req_18e7f3fc81ee47e8_36", "dispatch-1f2e3d4c"]
            .into_iter()
            .map(String::from)
            .collect()
    }

    #[test]
    fn external_shaped_ids_become_the_placeholder_wherever_they_are() {
        assert_eq!(
            redact_text("Can I proceed with xreq_18e7f3fc81ee47e8_36_x?").as_deref(),
            Some("Can I proceed with [external]?")
        );
        assert_eq!(
            redact_text("[tend:xreq_18e7f3fc81ee47e8_36_x] and request:xdispatch-1f2e3d4c-aa-x")
                .as_deref(),
            Some("[tend:[external]] and request:[external]")
        );
        // A made-up id of the shape reads exactly as a real one: the
        // redactor never asks which rows exist.
        assert_eq!(redact_text("xreq_0000_0_x").as_deref(), Some("[external]"));
        // Ordinary ids and text are left alone.
        assert_eq!(
            redact_text("req_18e7f3fc81ee47e8_36 and dispatch-1f2e3d4c"),
            None
        );
        assert_eq!(redact_text("cargo test — 한국어도"), None);
    }

    #[test]
    fn a_text_cut_inside_an_external_id_loses_either_cut_off_part() {
        assert_eq!(
            redact_text("Run tend msg wait xreq_18e7f3fc8…").as_deref(),
            Some("Run tend msg wait [external]…")
        );
        assert_eq!(
            redact_text("waiting on xdispatch-1f2e").as_deref(),
            Some("waiting on [external]")
        );
        // A tail cut at the front, or a wrapped line, leaves an id's end.
        assert_eq!(
            redact_text("3fc81ee47e8_36_x is waiting").as_deref(),
            Some("[external] is waiting")
        );
        assert_eq!(
            redact_text("wait xreq_18e7f3\nfc81ee47e8_36_x now").as_deref(),
            Some("wait [external]\n[external] now")
        );
        // A tail of hex letters alone is an id's end too.
        assert_eq!(redact_text("deadbeef-x").as_deref(), Some("[external]"));
        // An end-shaped word elsewhere, short, or of other letters, stays.
        assert_eq!(redact_text("then 3fc81ee47e8_36_x"), None);
        assert_eq!(redact_text("a1_x is fine"), None);
        assert_eq!(redact_text("pos_x is fine"), None);
        assert_eq!(redact_text("prefix_x is fine"), None);
    }

    /// The field omission agent records and event frames use reads this
    /// host's known ids (a field cut off inside one, at either end, is left
    /// out) as well as the external shape.
    #[test]
    fn agent_record_fields_naming_an_external_row_are_left_out() {
        let ids = ids();
        let mut row = serde_json::json!({
            "pending_command": "tend msg wait req_18e7f3fc8…",
            "last_response": "fc81ee47e8_36 answered",
            "last_prompt": "about xreq_1_2_x",
            "ai_title": "port the parser",
        });
        crate::collaboration::omit_external_mentions(&mut row, &ids);
        assert_eq!(row, serde_json::json!({"ai_title": "port the parser"}));
    }

    #[test]
    fn values_are_redacted_at_any_depth_and_keys_of_the_shape_go() {
        let mut value = serde_json::json!({
            "decision": {"needed": "Can I proceed with xreq_18e7f3fc81ee47e8_36_x?"},
            "items": ["xdispatch-1f2e3d4c-x", "plain", "req_1_2"],
            "xreq_18e7f3fc81ee47e8_36_x": ["x"],
            "count": 3,
        });
        redact_value(&mut value);
        assert_eq!(
            value,
            serde_json::json!({
                "decision": {"needed": "Can I proceed with [external]?"},
                "items": ["[external]", "plain", "req_1_2"],
                "count": 3,
            })
        );
    }
}
