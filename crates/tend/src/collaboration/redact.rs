//! One redactor for every response a reader other than the operator gets:
//! every whole-token occurrence of a known external row's id, in any string
//! at any depth, becomes [`PLACEHOLDER`]. It backs up the per-field rules
//! (cards and fields left out, generic titles), so free text that names an
//! external row (a question's `decision.needed`, an answer, a summary, a
//! waiting agent's message) never shows the id, whatever field holds it.

use std::collections::HashSet;
use std::hash::BuildHasher;

/// `hello` capability: the daemon redacts every device read it answers
/// (decision queue with `external: hide`, history with `hide_external`,
/// Bulk Older for the `ios` surface) with [`redact_value`], and classifies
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

/// `text` with every whole-token occurrence of an id in `ids` replaced by
/// [`PLACEHOLDER`]; and, at a line's end, a word that is the cut-off start
/// of one (followed only by blanks or an ellipsis), and at a line's start
/// a word that is the cut-off end of one (preceded only by those), replaced
/// as well. `None` when nothing changed.
#[must_use]
pub fn redact_text<S: BuildHasher>(text: &str, ids: &HashSet<String, S>) -> Option<String> {
    redact_text_keeping(text, ids, &|_| false)
}

/// [`redact_text`], leaving every word the caller itself sent as it is:
/// a word that occurs within any of `sent` (the caller's own decoded words,
/// whole or cut) is never replaced, whether it is a whole id, a cut-off
/// start or a cut-off end. So an echo of the caller's input reads the same
/// whether or not it matches a known id; only text the caller did not send
/// is redacted.
#[must_use]
pub fn redact_text_echoing<S: BuildHasher, T: BuildHasher>(
    text: &str,
    ids: &HashSet<String, S>,
    sent: &HashSet<String, T>,
) -> Option<String> {
    redact_text_keeping(text, ids, &|word| {
        sent.iter().any(|mine| mine.contains(word))
    })
}

/// [`redact_value`] with [`redact_text_echoing`].
pub fn redact_value_echoing<S: BuildHasher, T: BuildHasher>(
    value: &mut serde_json::Value,
    ids: &HashSet<String, S>,
    sent: &HashSet<String, T>,
) {
    use serde_json::Value;
    if ids.is_empty() {
        return;
    }
    match value {
        Value::String(text) => {
            if let Some(redacted) = redact_text_echoing(text, ids, sent) {
                *text = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_value_echoing(item, ids, sent);
            }
        }
        Value::Object(fields) => {
            fields.retain(|key, _| redact_text_echoing(key, ids, sent).is_none());
            for field in fields.values_mut() {
                redact_value_echoing(field, ids, sent);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// [`redact_text`], except that a word `keep` accepts is never replaced
/// (asked only of a word that would be).
fn redact_text_keeping<S: BuildHasher>(
    text: &str,
    ids: &HashSet<String, S>,
    keep: &dyn Fn(&str) -> bool,
) -> Option<String> {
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
        let hidden = (ids.contains(word)
            || (ends_line && partial_prefix(word, ids))
            || (starts_line && partial_suffix(word, ids)))
            && !keep(word);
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

/// [`redact_text`] over every string of `value`, at any depth. An object
/// entry whose key names an id is left out.
pub fn redact_value<S: BuildHasher>(value: &mut serde_json::Value, ids: &HashSet<String, S>) {
    use serde_json::Value;
    if ids.is_empty() {
        return;
    }
    match value {
        Value::String(text) => {
            if let Some(redacted) = redact_text(text, ids) {
                *text = redacted;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_value(item, ids);
            }
        }
        Value::Object(fields) => {
            fields.retain(|key, _| redact_text(key, ids).is_none());
            for field in fields.values_mut() {
                redact_value(field, ids);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// [`redact_value`] over a typed response, through its JSON form. A value
/// that does not read back after redaction (it never should: only strings
/// change) is replaced by its default, so nothing unredacted is returned.
pub fn redact_typed<T, S>(typed: &mut T, ids: &HashSet<String, S>)
where
    T: serde::Serialize + serde::de::DeserializeOwned + Default,
    S: BuildHasher,
{
    if ids.is_empty() {
        return;
    }
    let redacted = serde_json::to_value(&*typed).ok().and_then(|mut value| {
        redact_value(&mut value, ids);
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

    #[test]
    fn a_word_the_caller_sent_is_never_replaced() {
        let ids = ids();
        let sent: HashSet<String> = ["req_18e7f3", "x47e8_36"]
            .into_iter()
            .map(String::from)
            .collect();
        // The caller's own cut-off start, at a line's end: kept.
        assert_eq!(
            redact_text_echoing("not found: req_18e7f3", &ids, &sent),
            None
        );
        // A part of a word the caller sent: kept.
        assert!(redact_text("47e8_36\nmore", &ids).is_some());
        assert_eq!(redact_text_echoing("47e8_36\nmore", &ids, &sent), None);
        // Text the caller did not send is still redacted.
        assert_eq!(
            redact_text_echoing("ends req_18e7f3fc81", &ids, &sent).as_deref(),
            Some("ends [external]")
        );
        assert_eq!(
            redact_text_echoing("see req_18e7f3fc81ee47e8_36 here", &ids, &sent).as_deref(),
            Some("see [external] here")
        );
    }

    fn ids() -> HashSet<String> {
        ["req_18e7f3fc81ee47e8_36", "dispatch-1f2e3d4c"]
            .into_iter()
            .map(String::from)
            .collect()
    }

    #[test]
    fn whole_ids_become_the_placeholder_wherever_they_are() {
        let ids = ids();
        assert_eq!(
            redact_text("Can I proceed with req_18e7f3fc81ee47e8_36?", &ids).as_deref(),
            Some("Can I proceed with [external]?")
        );
        assert_eq!(
            redact_text(
                "[tend:req_18e7f3fc81ee47e8_36] and request:dispatch-1f2e3d4c",
                &ids
            )
            .as_deref(),
            Some("[tend:[external]] and request:[external]")
        );
        // A longer id, or an ordinary text, is left alone.
        assert_eq!(redact_text("req_18e7f3fc81ee47e8_361", &ids), None);
        assert_eq!(redact_text("cargo test — 한국어도", &ids), None);
    }

    #[test]
    fn a_text_cut_inside_an_id_loses_the_cut_off_start() {
        let ids = ids();
        assert_eq!(
            redact_text("Run tend msg wait req_18e7f3fc8…", &ids).as_deref(),
            Some("Run tend msg wait [external]…")
        );
        assert_eq!(
            redact_text("waiting on dispatch-1f2e", &ids).as_deref(),
            Some("waiting on [external]")
        );
        // Short or separator-less last words stay.
        assert_eq!(redact_text("look at the req", &ids), None);
        assert_eq!(redact_text("ends with dispatch", &ids), None);
        // Only a line's last word counts as cut short at its end.
        assert_eq!(redact_text("dispatch-1f2e then more", &ids), None);
        // A tail cut at the front, or a wrapped line, leaves an id's end.
        assert_eq!(
            redact_text("3fc81ee47e8_36 is waiting", &ids).as_deref(),
            Some("[external] is waiting")
        );
        assert_eq!(
            redact_text("wait req_18e7f3\nfc81ee47e8_36 now", &ids).as_deref(),
            Some("wait [external]\n[external] now")
        );
        // A line-start word that ends no id, or has no digit, stays.
        assert_eq!(redact_text("parser is fine", &ids), None);
    }

    /// The field omission agent records and event frames use reads ids the
    /// same way: a field cut off inside an id, at either end, is left out.
    #[test]
    fn agent_record_fields_cut_inside_an_id_are_left_out() {
        let ids = ids();
        let mut row = serde_json::json!({
            "pending_command": "tend msg wait req_18e7f3fc8…",
            "last_response": "fc81ee47e8_36 answered",
            "ai_title": "port the parser",
        });
        crate::collaboration::omit_external_mentions(&mut row, &ids);
        assert_eq!(row, serde_json::json!({"ai_title": "port the parser"}));
    }

    #[test]
    fn values_are_redacted_at_any_depth_and_keys_naming_an_id_go() {
        let ids = ids();
        let mut value = serde_json::json!({
            "decision": {"needed": "Can I proceed with req_18e7f3fc81ee47e8_36?"},
            "items": ["dispatch-1f2e3d4c", "plain"],
            "req_18e7f3fc81ee47e8_36": ["x"],
            "count": 3,
        });
        redact_value(&mut value, &ids);
        assert_eq!(
            value,
            serde_json::json!({
                "decision": {"needed": "Can I proceed with [external]?"},
                "items": ["[external]", "plain"],
                "count": 3,
            })
        );
    }
}
