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
pub const DEVICE_REDACTION_CAPABILITY: &str = "device_redaction_v1";

/// What an external row's id reads as for a reader other than the operator.
pub const PLACEHOLDER: &str = "[external]";

/// A shortened text's last word shorter than this is never taken for the
/// cut-off start of an id (`req`, `dispatch` alone are ordinary words).
const MIN_PARTIAL: usize = 6;

fn id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// Whether `word` (the last word of a text, maybe cut short) is the start of
/// a known id: long enough, past an id's separator, and a proper prefix.
fn partial_id<S: BuildHasher>(word: &str, ids: &HashSet<String, S>) -> bool {
    word.len() >= MIN_PARTIAL
        && word[..word.len() - 1].contains(['_', '-'])
        && ids
            .iter()
            .any(|id| id.len() > word.len() && id.starts_with(word))
}

/// `text` with every whole-token occurrence of an id in `ids` replaced by
/// [`PLACEHOLDER`], and a last word that is the cut-off start of one (a text
/// shortened inside an id, with or without a trailing `…`/`...`) replaced as
/// well. `None` when nothing changed.
#[must_use]
pub fn redact_text<S: BuildHasher>(text: &str, ids: &HashSet<String, S>) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    let body_end = text
        .strip_suffix('…')
        .or_else(|| text.strip_suffix("..."))
        .map_or(text.len(), str::len);
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut word_start = None;
    let flush = |out: &mut String, start: usize, end: usize, changed: &mut bool| {
        let word = &text[start..end];
        if ids.contains(word) || (end == body_end && partial_id(word, ids)) {
            out.push_str(PLACEHOLDER);
            *changed = true;
        } else {
            out.push_str(word);
        }
    };
    for (at, c) in text.char_indices() {
        if id_char(c) && at < body_end {
            word_start.get_or_insert(at);
            continue;
        }
        if let Some(start) = word_start.take() {
            flush(&mut out, start, at, &mut changed);
        }
        out.push(c);
    }
    if let Some(start) = word_start {
        flush(&mut out, start, text.len().min(body_end), &mut changed);
    }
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
        // Only the last word counts as cut short.
        assert_eq!(redact_text("dispatch-1f2e then more", &ids), None);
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
