//! One redactor for every response a reader other than the operator gets:
//! every word shaped like an external row's id (`xreq_…`, `xdispatch-…`,
//! [`crate::collaboration::EXTERNAL_ID_PREFIXES`]), whole or cut off at a
//! line's edge, and every external endpoint's identity
//! (`external:<participant>:<engagement>`,
//! [`crate::collaboration::EXTERNAL_SESSION_PREFIX`]), in any string at any
//! depth, becomes [`PLACEHOLDER`]. It
//! reads the shape alone, never the store, so no answer can tell whether a
//! value names a row that exists. It backs up the per-field rules
//! (cards and fields left out, generic titles), so free text that names an
//! external row (a question's `decision.needed`, an answer, a summary, a
//! waiting agent's message) never shows the id, whatever field holds it.

/// `hello` capability: the daemon redacts every device read it answers
/// (decision queue with `external: hide`, history with `hide_external`,
/// Bulk Older for the `ios` surface, review and question receipts, pane
/// captures) with [`redact_value`], and classifies
/// waiting agents' messages, provider approval cards and Older titles for a
/// device ([`crate::fleet::FLEET_DEVICE_REDACTION_CAPABILITY`]).
pub const DEVICE_REDACTION_CAPABILITY: &str = "device_redaction_v3";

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

/// Where in `word` an external row id's shape starts, whole or as its
/// cut-off start, at any position (also after other letters, `_` or `-`:
/// `result-xreq_…`), ASCII case ignored
/// ([`crate::collaboration::external_shape_at`]). The rest of the word from
/// there is the id.
fn external_start(word: &str) -> Option<usize> {
    crate::collaboration::external_shape_at(word)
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

/// The word `external` an external endpoint's identity starts with
/// ([`crate::collaboration::EXTERNAL_SESSION_PREFIX`]).
const SESSION_WORD: &str = "external";

/// Where an external endpoint's identity (`external:<participant>`,
/// `external:<participant>:<engagement>`, every further `:<id>` too) starts
/// and ends in `text`, when the word at `from..to` begins one: the word is
/// `external` (ASCII case ignored), whole or as its last `_`/`-` part
/// (`to-external`), right before a `:` and an id character. The identity
/// runs on through each `:` followed by an id character, so a text cut
/// after its second `:` still loses the first part. `external: text` and a
/// bare `external` are ordinary words.
fn external_session(text: &str, from: usize, to: usize) -> Option<(usize, usize)> {
    let word = &text[from..to];
    let at = word.len().checked_sub(SESSION_WORD.len())?;
    if !word.is_char_boundary(at)
        || !word[at..].eq_ignore_ascii_case(SESSION_WORD)
        || (at > 0 && !matches!(word.as_bytes()[at - 1], b'_' | b'-'))
    {
        return None;
    }
    let segment = |start: usize| -> Option<usize> {
        let rest = text.get(start..)?.strip_prefix(':')?;
        let len = rest.find(|c: char| !id_char(c)).unwrap_or(rest.len());
        (len > 0).then_some(start + 1 + len)
    };
    let mut end = segment(to)?;
    while let Some(next) = segment(end) {
        end = next;
    }
    Some((from + at, end))
}

/// `text` with every word shaped like an external row's id
/// ([`crate::collaboration::EXTERNAL_ID_PREFIXES`]), or its cut-off start,
/// replaced by [`PLACEHOLDER`], and a line's first word that is the cut-off
/// end of one too, and every external endpoint's identity
/// ([`external_session`]). It reads the text alone, never which rows exist, so a
/// value a caller sent and gets back reads the same whether or not such a
/// row exists. `None` when nothing changed.
#[must_use]
pub fn redact_text(text: &str) -> Option<String> {
    let words = words(text);
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut changed = false;
    // The end of an external endpoint's identity already replaced: its
    // segments are not read again as words.
    let mut consumed = 0;
    for (index, &(from, to)) in words.iter().enumerate() {
        if from < consumed {
            continue;
        }
        let word = &text[from..to];
        if let Some((at, end)) = external_session(text, from, to) {
            out.push_str(&text[copied..at]);
            out.push_str(PLACEHOLDER);
            copied = end;
            consumed = end;
            changed = true;
            continue;
        }
        let before = &text[index.checked_sub(1).map_or(0, |i| words[i].1)..from];
        let starts_line = match before.rfind('\n') {
            Some(newline) => cut_filler(&before[newline + 1..]),
            None => index == 0 && cut_filler(before),
        };
        if let Some(at) = external_start(word) {
            out.push_str(&text[copied..from + at]);
            out.push_str(PLACEHOLDER);
            copied = to;
            changed = true;
        } else if starts_line && external_end(word) {
            out.push_str(&text[copied..from]);
            out.push_str(PLACEHOLDER);
            copied = to;
            changed = true;
        }
    }
    out.push_str(&text[copied..]);
    changed.then_some(out)
}

/// Whether `text` holds an external endpoint's identity
/// (`external:<participant>[:<engagement>]`, [`external_session`]).
#[must_use]
pub fn names_external_session(text: &str) -> bool {
    words(text)
        .iter()
        .any(|&(from, to)| external_session(text, from, to).is_some())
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

    /// An external endpoint's identity, `external:<participant>:<engagement>`
    /// ([`crate::collaboration::EXTERNAL_SESSION_PREFIX`]), reads as the
    /// placeholder whole, in any case, after a `_`/`-` part, and cut after
    /// either `:`; the classifier and the row projection take it as they
    /// take a row id. `external` as an ordinary word, before `: ` or
    /// inside a longer word, stays.
    #[test]
    fn an_external_endpoints_identity_becomes_the_placeholder() {
        for (text, redacted) in [
            ("Ask external:p1:e1 next", "Ask [external] next"),
            ("external:p1:e1", "[external]"),
            ("(EXTERNAL:P1:E1)", "([external])"),
            (
                "Ext from External:dots-participant:eng-secret.",
                "Ext from [external].",
            ),
            (
                "to-external:p1:e1 and x_external:p2",
                "to-[external] and x_[external]",
            ),
            ("waiting on external:p1", "waiting on [external]"),
            ("waiting on external:p1:", "waiting on [external]:"),
            ("waiting on external:p1:e…", "waiting on [external]…"),
            ("a external:p1:e1:more b", "a [external] b"),
            (
                "{\"session\":\"external:p1:e1\"}",
                "{\"session\":\"[external]\"}",
            ),
        ] {
            assert_eq!(redact_text(text).as_deref(), Some(redacted), "{text}");
            assert!(names_external_session(text), "{text}");
            assert!(crate::collaboration::stale_external_text(text), "{text}");
        }
        for text in [
            "external: see the doc",
            "an external participant",
            "external",
            "external:",
            "external: p1",
            "myexternal:p1:e1",
            "externals:p1",
            "external;p1",
            "tend:external-outbound",
        ] {
            assert_eq!(redact_text(text), None, "{text}");
            assert!(!names_external_session(text), "{text}");
            assert!(!crate::collaboration::stale_external_text(text), "{text}");
        }
        let mut row = serde_json::json!({
            "agent_session_id": "s1",
            "last_notification": "Reply to external:p1:e1",
            "recap": "plain",
        });
        assert_eq!(
            crate::collaboration::public_omissions(&row),
            vec!["last_notification".to_owned()]
        );
        redact_value(&mut row);
        assert_eq!(row["last_notification"], "Reply to [external]");
    }

    #[test]
    fn an_external_id_inside_a_larger_word_or_in_any_case_is_redacted() {
        assert_eq!(
            redact_text("See result-xreq_18e7f3fc81ee47e8_36_x now").as_deref(),
            Some("See result-[external] now")
        );
        assert_eq!(
            redact_text("foo_xdispatch-1f2e3d4c-aa-x.").as_deref(),
            Some("foo_[external].")
        );
        assert_eq!(
            redact_text("XREQ_18E7F3FC81EE47E8_36_X and Xdispatch-1F2E-X").as_deref(),
            Some("[external] and [external]")
        );
        assert_eq!(
            redact_text("path/to/abcXReq_1_2_x").as_deref(),
            Some("path/to/abc[external]")
        );
        assert!(crate::collaboration::stale_external_text(
            "see result-xreq_18e7f3fc81ee47e8_36_x"
        ));
        assert!(crate::collaboration::external_id_shape("XREQ_1_2_X"));
        // Ordinary ids embedded the same way stay.
        assert_eq!(redact_text("result-req_18e7f3fc81ee47e8_36"), None);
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

    /// The field omission agent records and event frames use reads the
    /// external shape alone (a field cut inside an id at either edge too);
    /// an ordinary or legacy `req_` id in a field leaves it in.
    #[test]
    fn agent_record_fields_naming_an_external_row_are_left_out() {
        let mut row = serde_json::json!({
            "pending_command": "tend msg wait xreq_18e7f3fc8…",
            "last_response": "fc81ee47e8_36_x answered",
            "last_prompt": "about xreq_1_2_x",
            "ai_title": "port the parser",
            "legacy": "tend msg wait req_18e7f3fc81ee47e8_36",
        });
        crate::collaboration::omit_external_mentions(&mut row);
        assert_eq!(
            row,
            serde_json::json!({
                "ai_title": "port the parser",
                "legacy": "tend msg wait req_18e7f3fc81ee47e8_36",
            })
        );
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
