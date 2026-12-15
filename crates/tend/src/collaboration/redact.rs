//! One redactor for every response a reader other than the operator gets:
//! every word shaped like an external row's id (`xreq_…`, `xdispatch-…`,
//! [`crate::collaboration::EXTERNAL_ID_PREFIXES`]), whole or cut off at a
//! line's edge, and every external endpoint's identity in the format the
//! registry generates (`external:external_<hex>:engagement_<hex>`, or one
//! of those ids alone, [`IDENTITY_PARTS`]), in any string at any depth,
//! becomes [`PLACEHOLDER`]. It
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

/// How the dashboard's registry names an external participant and an
/// engagement (`new_id("external_")`, `new_id("engagement_")`, and
/// `engagement_<uuid>` for a keyed one: the prefix, then a UUID's 32
/// lowercase hex digits). An endpoint's identity is
/// `external:<participant>:<engagement>`
/// ([`crate::collaboration::Participant::external`]).
const IDENTITY_PARTS: [&str; 2] = ["external_", "engagement_"];

/// A generated id's hex digits: a UUID's 32.
const IDENTITY_HEX: usize = 32;

/// An endpoint identity as the registry generates it, for tests.
#[cfg(test)]
pub(crate) const SAMPLE_IDENTITY: &str =
    "external:external_3f2a9c1e5b7d4f60a8e2c4b6d1f3a5c7:engagement_9b8a7c6d5e4f30211a2b3c4d5e6f7a8b";

/// Fewer hex digits than this after a part's prefix are never taken for a
/// cut-off generated id (`external_cafe` is an ordinary word).
const MIN_IDENTITY_HEX: usize = 8;

/// Whether `word` starts with one of [`IDENTITY_PARTS`] and a generated id:
/// the prefix and all [`IDENTITY_HEX`] hex digits, whatever follows
/// (`external_<32 hex>-report` names the id whole), or the prefix and fewer
/// hex digits, at least `min`, up to the word's end (an id cut off there;
/// ASCII case ignored).
fn identity_part(word: &str, min: usize) -> bool {
    IDENTITY_PARTS.iter().any(|prefix| {
        word.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            && word.get(prefix.len()..).is_some_and(|rest| {
                let hex = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
                hex >= IDENTITY_HEX || (hex == rest.len() && hex >= min)
            })
    })
}

/// Whether `rest` starts with a whole generated id: one of
/// [`IDENTITY_PARTS`] and all [`IDENTITY_HEX`] hex digits (ASCII case
/// ignored), whatever follows.
fn whole_identity(rest: &str) -> bool {
    IDENTITY_PARTS.iter().any(|prefix| {
        rest.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            && rest[prefix.len()..]
                .bytes()
                .take_while(u8::is_ascii_hexdigit)
                .count()
                >= IDENTITY_HEX
    })
}

/// Where in `word` a generated participant or engagement id
/// ([`IDENTITY_PARTS`]) starts: a whole one anywhere in it, glued to
/// letters before and after or not (`myexternal_<32 hex>x`); one cut off at
/// the word's end after at least [`MIN_IDENTITY_HEX`] hex digits only at
/// the word's start or right after a `_`/`-` in it.
fn identity_part_at(word: &str) -> Option<usize> {
    let starts = std::iter::once(0).chain(
        word.bytes()
            .enumerate()
            .filter(|&(_, b)| matches!(b, b'_' | b'-'))
            .map(|(at, _)| at + 1),
    );
    let bounded = starts
        .filter(|&at| word.is_char_boundary(at))
        .find(|&at| identity_part(&word[at..], MIN_IDENTITY_HEX));
    let whole = (0..word.len())
        .filter(|&at| word.is_char_boundary(at))
        .find(|&at| whole_identity(&word[at..]));
    match (bounded, whole) {
        (Some(bounded), Some(whole)) => Some(bounded.min(whole)),
        (bounded, whole) => bounded.or(whole),
    }
}

/// Where an external endpoint's identity starts and ends in `text`, when
/// the word at `from..to` begins one: the word is `external` (ASCII case
/// ignored), whole or as its last `_`/`-` part (`to-external`), right before
/// `:` and a generated participant id ([`IDENTITY_PARTS`], cut off, whole,
/// or whole with more word characters after it, all taken), then
/// optionally `:` and a generated engagement id the same way. Only that
/// generated format: `external:true`, `external: text` and a bare
/// `external` are ordinary words.
fn external_session(text: &str, from: usize, to: usize) -> Option<(usize, usize)> {
    let word = &text[from..to];
    let at = word.len().checked_sub(SESSION_WORD.len())?;
    if !word.is_char_boundary(at)
        || !word[at..].eq_ignore_ascii_case(SESSION_WORD)
        || (at > 0 && !matches!(word.as_bytes()[at - 1], b'_' | b'-'))
    {
        return None;
    }
    let segment = |start: usize, prefix: &str| -> Option<usize> {
        let rest = text.get(start..)?.strip_prefix(':')?;
        let len = rest.find(|c: char| !id_char(c)).unwrap_or(rest.len());
        let id = &rest[..len];
        (id.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            && identity_part(id, 0))
        .then_some(start + 1 + len)
    };
    let participant = segment(to, IDENTITY_PARTS[0])?;
    let end = segment(participant, IDENTITY_PARTS[1]).unwrap_or(participant);
    Some((from + at, end))
}

/// `text` with every word shaped like an external row's id
/// ([`crate::collaboration::EXTERNAL_ID_PREFIXES`]), or its cut-off start,
/// replaced by [`PLACEHOLDER`], and a line's first word that is the cut-off
/// end of one too, and every external endpoint's identity
/// ([`external_session`]). It reads the text alone, never which rows exist, so a
/// value a caller sent and gets back reads the same whether or not such a
/// row exists. `None` when nothing changed.
///
/// A word is replaced from the earliest place any shape starts in it to its
/// end, so every id in it goes, whatever their order; the pass then runs
/// again on its own result until nothing more changes.
#[must_use]
pub fn redact_text(text: &str) -> Option<String> {
    let mut out = redact_once(text)?;
    // Each pass replaces what it finds with the placeholder, which no shape
    // matches: one more pass finds nothing, and the bound is only a guard.
    for _ in 0..8 {
        match redact_once(&out) {
            Some(again) => out = again,
            None => break,
        }
    }
    Some(out)
}

/// One pass of [`redact_text`].
fn redact_once(text: &str) -> Option<String> {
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
        // The earliest place any shape starts in the word.
        let earliest = match (external_start(word), identity_part_at(word)) {
            (Some(row), Some(identity)) => Some(row.min(identity)),
            (row, identity) => row.or(identity),
        };
        if let Some(at) = earliest {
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
/// (`external:<participant>[:<engagement>]`, [`external_session`]) or one
/// of its generated ids ([`IDENTITY_PARTS`]).
#[must_use]
pub fn names_external_session(text: &str) -> bool {
    words(text).iter().any(|&(from, to)| {
        external_session(text, from, to).is_some() || identity_part_at(&text[from..to]).is_some()
    })
}

/// The word (a run of id characters) a cut at byte `at` of `text` would
/// split: one with id characters on both sides of `at`.
fn word_across(text: &str, at: usize) -> Option<(usize, usize)> {
    let before = text.get(..at)?.chars().next_back()?;
    let after = text.get(at..)?.chars().next()?;
    if !id_char(before) || !id_char(after) {
        return None;
    }
    let from = text[..at]
        .char_indices()
        .rev()
        .find(|&(_, c)| !id_char(c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let to = text[at..]
        .find(|c: char| !id_char(c))
        .map_or(text.len(), |i| at + i);
    Some((from, to))
}

/// Where a shortened text that keeps `text[..end]` ends: `end`, or the
/// start of the word `end` would split when that word, whole, names an
/// external shape ([`redact_text`]: an external row's id, an endpoint's
/// generated id). Every cut of free text a reader other than the operator
/// may get goes through here or [`shape_safe_start`], so a cut never
/// leaves part of an id the redactor no longer recognises (a few hex
/// digits, a bare tail): the id is kept whole, for the redactor, or left
/// out whole.
#[must_use]
pub fn shape_safe_end(text: &str, end: usize) -> usize {
    match word_across(text, end) {
        Some((from, to)) if redact_text(&text[from..to]).is_some() => from,
        _ => end,
    }
}

/// [`shape_safe_end`] for a cut that keeps `text[start..]` (a tail): `start`,
/// or the end of the word it would split when that word names an external
/// shape.
#[must_use]
pub fn shape_safe_start(text: &str, start: usize) -> usize {
    match word_across(text, start) {
        Some((from, to)) if redact_text(&text[from..to]).is_some() => to,
        _ => start,
    }
}

/// The first `max` characters of `text` at a [`shape_safe_end`], or `None`
/// when it is no longer than that.
#[must_use]
pub fn cut_chars(text: &str, max: usize) -> Option<&str> {
    let (end, _) = text.char_indices().nth(max)?;
    Some(&text[..shape_safe_end(text, end)])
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

    /// An external endpoint's identity in the format the registry generates
    /// (`external:external_<32 hex>:engagement_<32 hex>`), whole, in any
    /// case, after a `_`/`-` part, cut after either `:` or inside an id, and
    /// either generated id alone, reads as the placeholder; the classifier
    /// and the row projection take it as they take a row id. Any other
    /// `external:<word>` (`external:true`, a hand-named endpoint), `external`
    /// as an ordinary word and a short `external_<hex>` stay.
    #[test]
    fn an_external_endpoints_identity_becomes_the_placeholder() {
        let id = SAMPLE_IDENTITY;
        let participant = &id["external:".len()..id.rfind(':').unwrap()];
        let engagement = &id[id.rfind(':').unwrap() + 1..];
        let upper = id.to_ascii_uppercase();
        let cut_inside = &id[..id.len() - 20];
        let after_first = &id[..=id.rfind(':').unwrap()];
        for (text, redacted) in [
            (format!("Ask {id} next"), "Ask [external] next".to_owned()),
            (id.to_owned(), "[external]".to_owned()),
            (format!("({upper})"), "([external])".to_owned()),
            (
                format!("to-{id} and x_{id}"),
                "to-[external] and x_[external]".to_owned(),
            ),
            (
                format!("waiting on {after_first}"),
                "waiting on [external]:".to_owned(),
            ),
            (
                format!("waiting on {cut_inside}…"),
                "waiting on [external]…".to_owned(),
            ),
            (
                format!("{{\"session\":\"{id}\"}}"),
                "{\"session\":\"[external]\"}".to_owned(),
            ),
            (
                format!("…al:{participant}:{engagement}"),
                "…al:[external]:[external]".to_owned(),
            ),
            (format!("nal:{participant}"), "nal:[external]".to_owned()),
            (
                format!("engagement {engagement}."),
                "engagement [external].".to_owned(),
            ),
        ] {
            assert_eq!(
                redact_text(&text).as_deref(),
                Some(redacted.as_str()),
                "{text}"
            );
            assert!(names_external_session(&text), "{text}");
            assert!(crate::collaboration::stale_external_text(&text), "{text}");
        }
        for text in [
            "external: see the doc",
            "an external participant",
            "external",
            "external:",
            "external:true",
            "use external:true in the config",
            "EXTERNAL:dots-participant:eng-secret",
            "external:p1:e1",
            "external:external_api",
            "external_cafe and engagement_beef",
            "myexternal:p1:e1",
            "tend:external-outbound",
        ] {
            assert_eq!(redact_text(text), None, "{text}");
            assert!(!names_external_session(text), "{text}");
            assert!(!crate::collaboration::stale_external_text(text), "{text}");
        }
        let mut row = serde_json::json!({
            "agent_session_id": "s1",
            "last_notification": format!("Reply to {id}"),
            "recap": "plain",
        });
        assert_eq!(
            crate::collaboration::public_omissions(&row),
            vec!["last_notification".to_owned()]
        );
        redact_value(&mut row);
        assert_eq!(row["last_notification"], "Reply to [external]");
    }

    /// A whole generated id with more after it (`-report`, `_v2`, `.log`,
    /// letters or digits run on) still names the id: the id and the rest
    /// of its word read as the placeholder, alone, after a `_`/`-` part,
    /// and inside an endpoint's identity. A cut-off id is taken only where
    /// the cut ends its word, and an id must start a word or a `_`/`-` part.
    /// An endpoint's generated id and an external row's id in one word,
    /// in either order, and three in one word: the word is replaced from
    /// the earliest of them, so none is left, after one call.
    #[test]
    fn every_id_in_one_word_goes_whatever_their_order() {
        let id = SAMPLE_IDENTITY;
        let participant = &id["external:".len()..id.rfind(':').unwrap()];
        let engagement = &id[id.rfind(':').unwrap() + 1..];
        let row = "xreq_18f16a13f0f4cec8_6_x";
        // What the first pass leaves of a word can be a shape of its own:
        // the cut-off end of an external id starting a line, before an id.
        let prefix = "18f16a13f0_x";
        let once = redact_once(&format!("{prefix}{participant}")).unwrap();
        assert_eq!(once, format!("{prefix}[external]"));
        assert_eq!(
            redact_text(&format!("{prefix}{participant}")).as_deref(),
            Some("[external][external]")
        );
        for (text, redacted) in [
            (format!("{participant}-{row}"), "[external]".to_owned()),
            (format!("{row}-{participant}"), "[external]".to_owned()),
            (
                format!("see {engagement}_{row} now"),
                "see [external] now".to_owned(),
            ),
            (format!("my{participant}-{row}"), "my[external]".to_owned()),
            (
                format!("{participant}-{row}-{engagement}"),
                "[external]".to_owned(),
            ),
            (
                format!("out/{row}_{engagement}x{participant}.log"),
                "out/[external].log".to_owned(),
            ),
        ] {
            let once = redact_text(&text);
            assert_eq!(once.as_deref(), Some(redacted.as_str()), "{text}");
            assert_eq!(redact_text(&redacted), None, "{redacted}");
            for hex in ["3f2a9c1e", "9b8a7c6d", "18f16a13"] {
                assert!(!redacted.contains(hex));
            }
        }
    }

    #[test]
    fn a_whole_generated_id_with_a_suffix_becomes_the_placeholder() {
        let id = SAMPLE_IDENTITY;
        let participant = &id["external:".len()..id.rfind(':').unwrap()];
        let engagement = &id[id.rfind(':').unwrap() + 1..];
        for part in [participant, engagement] {
            for (text, redacted) in [
                (format!("{part}-report"), "[external]".to_owned()),
                (
                    format!("see {part}_v2 now"),
                    "see [external] now".to_owned(),
                ),
                (format!("{part}.log"), "[external].log".to_owned()),
                (format!("{part}report"), "[external]".to_owned()),
                (format!("{part}0"), "[external]".to_owned()),
                (format!("{part}abc"), "[external]".to_owned()),
                (format!("{part}Z9"), "[external]".to_owned()),
                (
                    format!("out/run-{part}-report.txt"),
                    "out/run-[external].txt".to_owned(),
                ),
                (format!("x_{part}_y"), "x_[external]".to_owned()),
                // Glued to a word before it, after it, or both.
                (format!("my{part}"), "my[external]".to_owned()),
                (format!("run{part}-report"), "run[external]".to_owned()),
                (
                    format!("see x{part}y now"),
                    "see x[external] now".to_owned(),
                ),
                (
                    format!("build/my{part}.log"),
                    "build/my[external].log".to_owned(),
                ),
                (
                    format!("MY{}", part.to_uppercase()),
                    "MY[external]".to_owned(),
                ),
            ] {
                assert_eq!(
                    redact_text(&text).as_deref(),
                    Some(redacted.as_str()),
                    "{text}"
                );
                assert!(names_external_session(&text), "{text}");
                assert!(crate::collaboration::stale_external_text(&text), "{text}");
            }
        }
        for (text, redacted) in [
            (format!("{id}-report"), "[external]".to_owned()),
            (format!("{id}.log"), "[external].log".to_owned()),
            (format!("{id}x2 done"), "[external] done".to_owned()),
            (
                format!("external:{participant}-old:{engagement}"),
                "[external]".to_owned(),
            ),
            (
                format!("external:{participant}_v2:{engagement}_v3 ok"),
                "[external] ok".to_owned(),
            ),
        ] {
            assert_eq!(
                redact_text(&text).as_deref(),
                Some(redacted.as_str()),
                "{text}"
            );
            assert!(names_external_session(&text), "{text}");
            assert!(crate::collaboration::stale_external_text(&text), "{text}");
        }
        for text in [
            "external:true",
            "external:true-report",
            "external_cafe-report",
            "external_3f2a9c1e5b7d-report",
            "engagement_9b8a7c6d5e4f3021_v2",
            "myexternal_3f2a9c1e5b7d",
            "xengagement_9b8a7c6d5e4f3021-report",
            "notexternal_true",
        ] {
            assert_eq!(redact_text(text), None, "{text}");
            assert!(!names_external_session(text), "{text}");
            assert!(!crate::collaboration::stale_external_text(text), "{text}");
        }
    }

    /// A cut that would split a word naming an external shape (an
    /// endpoint's generated id, an external row's id) moves to that word's
    /// edge, so the kept text holds the id whole or not at all; any other
    /// word is cut where it falls.
    #[test]
    fn a_cut_never_splits_an_external_id() {
        let id = SAMPLE_IDENTITY;
        let participant = &id["external:".len()..id.rfind(':').unwrap()];
        let text = format!("ab {participant} cd");
        let inside = 3 + "external_3f2".len();
        assert_eq!(shape_safe_end(&text, inside), 3);
        assert_eq!(shape_safe_start(&text, inside), 3 + participant.len());
        assert_eq!(cut_chars(&text, inside), Some("ab "));
        // At a word's edge, or inside an ordinary word: where it falls.
        assert_eq!(shape_safe_end(&text, 3), 3);
        assert_eq!(shape_safe_start(&text, 3), 3);
        assert_eq!(
            cut_chars(&text, 4 + participant.len()),
            Some(&text[..4 + participant.len()])
        );
        assert_eq!(cut_chars("ab cdefgh", 5), Some("ab cd"));
        assert_eq!(shape_safe_start("ab cdefgh", 5), 5);
        assert_eq!(cut_chars("ab", 5), None);
        // An external row's id and a whole endpoint identity's segment.
        let row = "see xreq_18e7f3fc81ee47e8_36_x now";
        assert_eq!(cut_chars(row, 10), Some("see "));
        assert_eq!(
            shape_safe_start(row, 10),
            "see xreq_18e7f3fc81ee47e8_36_x".len()
        );
        let whole = format!("to {id}");
        let cut = cut_chars(&whole, whole.len() - 20).unwrap();
        assert_eq!(redact_text(cut).as_deref(), Some("to [external]:"));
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
