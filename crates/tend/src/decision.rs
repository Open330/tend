//! Structured decision context: what a person is asked to decide, the
//! choices, the asker's recommendation and the evidence behind it.
//!
//! Review items and human requests carry the same [`Decision`], so a client
//! can render one card for either and the person can decide from the card
//! instead of reading a pane. Every field is optional and every string is
//! declared by the asker: tend records it, it never derives or verifies it.
//! Evidence is a typed pointer (a commit, a PR, a test run); it is printed,
//! not trusted.

use serde::{Deserialize, Serialize};

/// Daemons that store [`Decision`] on review items.
pub const REVIEW_DECISION_CAPABILITY: &str = "review_decision_v1";
/// Daemons that store [`Decision`] on human requests.
pub const HUMAN_DECISION_CAPABILITY: &str = "collaboration_human_decision_v1";

/// Upper bound on [`Decision::options`].
pub const MAX_OPTIONS: usize = 8;
/// Daemon capability: an operator answer and a review disposition take a
/// [`Submission`] and the item's generation over IPC and check both in the
/// store's own transaction. A Fleet relay advertises
/// `fleet_decision_submission_v1` only over a daemon with this.
pub const SUBMISSION_CAPABILITY: &str = "decision_submission_v1";
/// The owning daemon can read a review receipt by exact item id.
pub const SUBMISSION_CHECK_CAPABILITY: &str = "decision_submission_check_v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSubmissionCheck {
    pub id: String,
    pub submission: Submission,
    pub generation: Option<u64>,
}

impl ReviewSubmissionCheck {
    /// Read the disposition directly, including reviews that left Home.
    pub async fn read(
        &self,
        reviews: &crate::review::ReviewStore,
    ) -> Result<serde_json::Value, String> {
        self.read_for(reviews, false).await
    }

    /// [`Self::read`] as a paired device (`device`) reads it: its note is
    /// classified whole ([`receipt_excerpt_for`]).
    pub async fn read_for(
        &self,
        reviews: &crate::review::ReviewStore,
        device: bool,
    ) -> Result<serde_json::Value, String> {
        use serde_json::json;
        if !self.submission.valid() {
            return Err("invalid submission".into());
        }
        let item = match reviews.get(self.id.clone()).await {
            Ok(item) => item,
            Err(crate::review::ReviewError::NotFound(_)) => return Ok(json!({"state": "gone"})),
            Err(error) => return Err(error.to_string()),
        };
        if self.generation.is_some_and(|seen| seen != item.generation) {
            return Ok(json!({"state": "changed", "generation": item.generation}));
        }
        let Some(disposition) = item.disposition else {
            return Ok(json!({"state": "pending", "generation": item.generation}));
        };
        let state = match disposition.submission.as_ref() {
            Some(recorded) if recorded.actor == self.submission.actor => {
                if recorded.key == self.submission.key {
                    return Ok(json!({"state": "recorded", "submission": recorded.key}));
                }
                "recorded_earlier"
            }
            _ => "answered_elsewhere",
        };
        Ok(json!({
            "state": state,
            "outcome": disposition.kind,
            "note": disposition.note.as_deref().map(|note| receipt_excerpt_for(note, device)),
            "at": disposition.at.format(&time::format_description::well_known::Rfc3339).ok(),
            "by": disposition.by.label,
        }))
    }
}

/// A receipt's excerpt of `text` as a paired device (`device`) reads it:
/// one of tend's external wake prompts, classified on the whole text before
/// it is cut, reads [`crate::collaboration::redact::PLACEHOLDER`]; anything
/// else, and everything the operator reads, is [`receipt_excerpt`].
pub(crate) fn receipt_excerpt_for(text: &str, device: bool) -> String {
    if device && crate::collaboration::holds_external_wake(text) {
        crate::collaboration::redact::PLACEHOLDER.to_owned()
    } else {
        receipt_excerpt(text)
    }
}

pub(crate) fn receipt_excerpt(text: &str) -> String {
    match crate::collaboration::redact::cut_chars(text, 280) {
        None => text.to_owned(),
        Some(kept) => format!("{}…", kept.trim_end()),
    }
}

/// `decision_submission_v1`: the client key a person's decision was sent
/// under, and who sent it, recorded with the decision itself (a question's
/// reply, a review item's disposition). A retry under the same key is the
/// same decision; any other key finds it already decided. Set only by the
/// operator decision routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    /// The client's UUID for this decision.
    pub key: String,
    /// The authenticated sender: `device:<id>`, `oidc:<issuer>#<subject>`
    /// or `web:token`. Compared, never shown.
    pub actor: String,
    /// The sender as shown (`app:phone#ab12cd34`, `web:<email>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

impl Submission {
    /// Bounded: a key and labels a client cannot grow without limit.
    #[must_use]
    pub fn valid(&self) -> bool {
        uuid::Uuid::parse_str(&self.key).is_ok()
            && (1..=512).contains(&self.actor.len())
            && self.by.as_ref().is_none_or(|by| by.len() <= 256)
    }
}
/// Upper bound on [`Decision::evidence`].
pub const MAX_EVIDENCE: usize = 16;
const MAX_NEEDED_BYTES: usize = 1024;
const MAX_OPTION_BYTES: usize = 512;
const MAX_RECOMMENDATION_BYTES: usize = 1024;
const MAX_LOCATOR_BYTES: usize = 2048;
/// Upper bound on a test result tail, after [`clean_tail`].
pub const MAX_TAIL_BYTES: usize = 2048;

/// What the asker wants decided and why. Empty fields are omitted on the
/// wire, so a record without a decision looks exactly as it did before.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    /// The last time the asker can use this decision.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub deadline: Option<time::OffsetDateTime>,
    /// The question, in one or two sentences ("Merge #12 or hold for the
    /// perf run?").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needed: Option<String>,
    /// The choices on offer, one line each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// What the asker would do, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
}

/// A typed pointer to something the person can open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Evidence {
    /// A git commit, optionally with the checkout it lives in.
    Commit {
        sha: String,
        /// Absolute path of a git checkout that has the commit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    /// A pull or merge request URL.
    PullRequest { url: String },
    /// A git revision range (`main..feat/x`, `abc123^..abc123`).
    Diff {
        range: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    /// A test command and, when known, how it ended.
    Test {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passed: Option<bool>,
        /// The last lines of its output, cleaned by [`clean_tail`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tail: Option<String>,
        /// tend itself ran this check (a Work's declared check) rather
        /// than the agent reporting it. Set only by tendd: a client's claim
        /// is cleared on the way in.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        verified: bool,
        /// Whether the check's whole output, classified before its tail was
        /// cut, held one of tend's external wake prompts
        /// ([`crate::collaboration::holds_external_wake`]). Absent (`None`):
        /// never classified, as a record a released build stored, or one a
        /// client sent without it. A paired device reads a `tail` as the
        /// placeholder unless this is `Some(false)`
        /// ([`crate::collaboration::hide_external_wake_value`]); a claim
        /// only ever withholds more.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_output: Option<bool>,
    },
    /// A file or directory.
    Path { path: String },
}

impl Decision {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.deadline.is_none()
            && self.needed.is_none()
            && self.options.is_empty()
            && self.recommendation.is_none()
            && self.evidence.is_empty()
    }

    /// `None` for an empty decision, so callers store nothing rather than
    /// an object with no fields.
    #[must_use]
    pub fn into_option(self) -> Option<Self> {
        (!self.is_empty()).then_some(self)
    }

    /// Refuse what a terminal should never print and what a client should
    /// never have to page through. The message names the offending field.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(needed) = &self.needed {
            check("decision_needed", needed, MAX_NEEDED_BYTES, Text::Prose)?;
        }
        if self.options.len() > MAX_OPTIONS {
            return Err(format!("at most {MAX_OPTIONS} options"));
        }
        for option in &self.options {
            check("option", option, MAX_OPTION_BYTES, Text::Line)?;
        }
        if let Some(recommendation) = &self.recommendation {
            check(
                "recommendation",
                recommendation,
                MAX_RECOMMENDATION_BYTES,
                Text::Prose,
            )?;
        }
        if self.evidence.len() > MAX_EVIDENCE {
            return Err(format!("at most {MAX_EVIDENCE} evidence entries"));
        }
        self.evidence.iter().try_for_each(Evidence::validate)
    }
}

impl Evidence {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Commit { sha, repo } => {
                if !(4..=64).contains(&sha.len()) || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(format!(
                        "commit {sha:?} must be 4-64 hexadecimal characters"
                    ));
                }
                repo.as_deref().map_or(Ok(()), check_repo)
            }
            Self::PullRequest { url } => {
                check("pull request url", url, MAX_LOCATOR_BYTES, Text::Line)?;
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    return Err("pull request url must start with https://".into());
                }
                Ok(())
            }
            Self::Diff { range, repo } => {
                check("diff range", range, MAX_LOCATOR_BYTES, Text::Line)?;
                // A range is later handed to git as one argument; never let
                // it read as an option, and keep it to revision syntax.
                let revision = |c: char| c.is_ascii_alphanumeric() || "._/~^@{}-".contains(c);
                if range.starts_with('-') || !range.chars().all(revision) {
                    return Err(format!("diff range {range:?} is not a git revision range"));
                }
                repo.as_deref().map_or(Ok(()), check_repo)
            }
            Self::Test { command, tail, .. } => {
                check("test command", command, MAX_LOCATOR_BYTES, Text::Line)?;
                tail.as_deref().map_or(Ok(()), |t| {
                    check("test tail", t, MAX_TAIL_BYTES, Text::Prose)
                })
            }
            Self::Path { path } => check("path", path, MAX_LOCATOR_BYTES, Text::Line),
        }
    }

    /// Parse the CLI shorthand: `commit:SHA`, `pr:URL` (or a bare
    /// `https://` URL), `diff:RANGE`, `test:COMMAND`, `test-pass:COMMAND`,
    /// `test-fail:COMMAND`, `path:PATH`. `repo` fills commit and diff
    /// entries. The result is validated.
    pub fn parse(spec: &str, repo: Option<&str>) -> Result<Self, String> {
        let repo = repo.map(str::to_owned);
        let evidence = if spec.starts_with("https://") || spec.starts_with("http://") {
            Self::PullRequest { url: spec.into() }
        } else {
            let Some((kind, value)) = spec.split_once(':') else {
                return Err(format!(
                    "evidence {spec:?} needs a kind: commit:, pr:, diff:, test:, test-pass:, test-fail: or path:"
                ));
            };
            let value = value.trim().to_owned();
            match kind.trim() {
                "commit" => Self::Commit { sha: value, repo },
                "pr" => Self::PullRequest { url: value },
                "diff" => Self::Diff { range: value, repo },
                "test" | "test-pass" | "test-fail" => Self::Test {
                    command: value,
                    passed: match kind.trim() {
                        "test-pass" => Some(true),
                        "test-fail" => Some(false),
                        _ => None,
                    },
                    tail: None,
                    verified: false,
                    external_output: None,
                },
                "path" => Self::Path { path: value },
                other => return Err(format!("unknown evidence kind {other:?}")),
            }
        };
        evidence.validate()?;
        Ok(evidence)
    }

    /// Read a review anchor (`commit:SHA`, a URL) as evidence when it
    /// parses as one. Anchors predate typed evidence and stay free-form.
    #[must_use]
    pub fn from_anchor(anchor: &str) -> Option<Self> {
        Self::parse(anchor.trim(), None).ok()
    }

    /// One line for terminal output.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Commit { sha, repo } => match repo {
                Some(repo) => format!("commit {sha} in {repo}"),
                None => format!("commit {sha}"),
            },
            Self::PullRequest { url } => format!("pr {url}"),
            Self::Diff { range, repo } => match repo {
                Some(repo) => format!("diff {range} in {repo}"),
                None => format!("diff {range}"),
            },
            Self::Test {
                command,
                passed,
                verified,
                ..
            } => {
                let by = if *verified {
                    "check (run by tend)"
                } else {
                    "test"
                };
                match passed {
                    Some(true) => format!("{by} passed: {command}"),
                    Some(false) => format!("{by} FAILED: {command}"),
                    None => format!("{by}: {command}"),
                }
            }
            Self::Path { path } => format!("path {path}"),
        }
    }
}

fn check_repo(repo: &str) -> Result<(), String> {
    check("repo", repo, MAX_LOCATOR_BYTES, Text::Line)?;
    if !std::path::Path::new(repo).is_absolute() {
        return Err(format!("repo {repo:?} must be an absolute path"));
    }
    Ok(())
}

/// Make captured command output safe to store and print: drop ANSI escape
/// sequences and every control character but newline and tab, trim, and
/// keep the last [`MAX_TAIL_BYTES`] bytes on a line boundary when possible.
#[must_use]
pub fn clean_tail(raw: &str) -> String {
    let out = clean_output(raw);
    let trimmed = out.trim();
    if trimmed.len() <= MAX_TAIL_BYTES {
        return trimmed.to_owned();
    }
    let mut start = trimmed.len() - MAX_TAIL_BYTES;
    while !trimmed.is_char_boundary(start) {
        start += 1;
    }
    // Never inside an external id: a reader other than the operator reads
    // the stored tail redacted, and an id's last hex digits left at the cut
    // are no shape the redactor knows.
    let start = crate::collaboration::redact::shape_safe_start(trimmed, start);
    let tail = &trimmed[start..];
    // Prefer starting on a whole line.
    match tail.find('\n') {
        Some(newline) if newline + 1 < tail.len() => tail[newline + 1..].to_owned(),
        _ => tail.to_owned(),
    }
}

/// `raw` without ANSI escape sequences and without any control character
/// but newline and tab, whole ([`clean_tail`] then keeps its end).
#[must_use]
pub fn clean_output(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI (`ESC [ … final`) and OSC (`ESC ] … BEL|ST`) sequences;
            // any other escape drops just the next character.
            match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if c == '\r' {
            continue;
        }
        if !c.is_control() || c == '\n' || c == '\t' {
            out.push(c);
        }
    }
    out
}

/// What a text field may contain besides printable characters.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Text {
    /// Identifiers, labels, locators: no control characters at all.
    Line,
    /// Summaries and notes: newlines and tabs allowed, nothing else.
    Prose,
}

/// Every stored string is printed by the CLI and status surfaces, so control
/// characters (terminal escapes, NUL) are refused at the boundary.
pub(crate) fn check(name: &str, value: &str, max: usize, text: Text) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{name} must not be blank"));
    }
    if value.len() > max {
        return Err(format!("{name} exceeds {max} bytes"));
    }
    let allowed = |c: char| text == Text::Prose && (c == '\n' || c == '\t');
    if value.chars().any(|c| c.is_control() && !allowed(c)) {
        return Err(format!("{name} must not contain control characters"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The stored tail's front cut never starts inside an external id: the
    /// plain cut would keep only its last hex digits, which a reader other
    /// than the operator could not have redacted.
    #[test]
    fn a_stored_tail_never_starts_inside_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let id = &identity["external:".len()..identity.rfind(':').unwrap()];
        let raw = format!("my{id} {}", "w".repeat(super::MAX_TAIL_BYTES - 21));
        let tail = super::clean_tail(&raw);
        assert!(tail.len() <= super::MAX_TAIL_BYTES);
        assert!(!tail.contains(&id[id.len() - 12..]), "{}", &tail[..40]);
        assert!(tail.ends_with("www"));
    }

    use super::*;

    /// A receipt's 280-character excerpt never ends inside an external
    /// endpoint's generated id.
    #[test]
    fn a_receipt_excerpt_never_splits_an_external_id() {
        let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
        let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
        let excerpt = receipt_excerpt(&format!("{} {participant} done", "w".repeat(280 - 13)));
        assert!(!excerpt.contains("external_"), "{excerpt}");
        assert!(excerpt.ends_with("w…"), "{excerpt}");
    }

    #[test]
    fn shorthand_parses_each_kind() {
        let repo_path = crate::test_paths::abs("/src/tend");
        let repo = Some(repo_path.as_str());
        assert_eq!(
            Evidence::parse("commit:1a2b3c", repo).unwrap(),
            Evidence::Commit {
                sha: "1a2b3c".into(),
                repo: Some(repo_path.clone())
            }
        );
        assert_eq!(
            Evidence::parse("https://github.com/o/r/pull/1", None).unwrap(),
            Evidence::PullRequest {
                url: "https://github.com/o/r/pull/1".into()
            }
        );
        assert!(matches!(
            Evidence::parse("test-fail:cargo test -p tend", None).unwrap(),
            Evidence::Test {
                passed: Some(false),
                ..
            }
        ));
        assert!(matches!(
            Evidence::parse("diff:main..feat/x", None).unwrap(),
            Evidence::Diff { .. }
        ));
        assert!(matches!(
            Evidence::parse("path:docs/REVIEW.md", None).unwrap(),
            Evidence::Path { .. }
        ));
    }

    #[test]
    fn shorthand_refuses_what_git_or_a_terminal_would_misread() {
        assert!(Evidence::parse("commit:--exec=sh", None).is_err());
        assert!(Evidence::parse("commit:xyz", None).is_err());
        assert!(Evidence::parse("diff:--output=/tmp/x", None).is_err());
        assert!(Evidence::parse("diff:a..b;rm", None).is_err());
        assert!(Evidence::parse("pr:file:///etc/passwd", None).is_err());
        assert!(Evidence::parse("commit:abcd", Some("relative/repo")).is_err());
        assert!(Evidence::parse("path:a\u{1b}[31mb", None).is_err());
        assert!(Evidence::parse("nokind", None).is_err());
        assert!(Evidence::parse("blob:abc", None).is_err());
    }

    #[test]
    fn decision_bounds_are_enforced() {
        let mut decision = Decision {
            options: vec!["a".into(); MAX_OPTIONS + 1],
            ..Decision::default()
        };
        assert!(decision.validate().is_err());
        decision.options.truncate(2);
        assert!(decision.validate().is_ok());
        decision.recommendation = Some("take a\n\nbecause".into());
        assert!(decision.validate().is_ok());
        decision.options[0] = "two\nlines".into();
        assert!(decision.validate().is_err());
    }

    #[test]
    fn empty_decision_is_omitted() {
        assert!(Decision::default().into_option().is_none());
        assert_eq!(serde_json::to_string(&Decision::default()).unwrap(), "{}");
    }

    #[test]
    fn tail_drops_escapes_and_keeps_the_end() {
        let raw = "\u{1b}[32mok\u{1b}[0m 3 passed\r\n\u{1b}]0;title\u{7}done\u{0}\n";
        assert_eq!(clean_tail(raw), "ok 3 passed\ndone");
        let long = (0..1000)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tail = clean_tail(&long);
        assert!(tail.len() <= MAX_TAIL_BYTES);
        assert!(tail.ends_with("line 999"));
        assert!(
            tail.starts_with("line "),
            "starts on a whole line: {tail:.20}"
        );
        assert!(check("tail", &tail, MAX_TAIL_BYTES, Text::Prose).is_ok());
    }

    /// A review decision's recorded note puts the chosen option first: a
    /// wake in the option or in the person's words is classified on that
    /// part's whole text, so a device's receipt and history read it
    /// generic; an ordinary note reads as it is.
    #[test]
    fn a_wake_in_either_part_of_a_decision_note_reads_generic_on_a_device() {
        let wake = "[tend] a question from an external participant: which repo?";
        let placeholder = crate::collaboration::redact::PLACEHOLDER;
        for note in [
            crate::review::decision_note(Some(wake), Some("fine")),
            crate::review::decision_note(Some(wake), None),
            crate::review::decision_note(Some("Approve"), Some(wake)),
        ] {
            let note = note.unwrap();
            assert!(crate::collaboration::external_wake_prompt(&note), "{note}");
            assert_eq!(receipt_excerpt_for(&note, true), placeholder, "{note}");
            let mut value = serde_json::json!({ "note": note });
            crate::collaboration::hide_external_wake_value(&mut value);
            assert_eq!(value["note"], placeholder);
            assert_eq!(receipt_excerpt_for(&note, false), receipt_excerpt(&note));
        }
        let ordinary = crate::review::decision_note(Some("Approve"), Some("looks right")).unwrap();
        assert!(!crate::collaboration::external_wake_prompt(&ordinary));
        assert_eq!(receipt_excerpt_for(&ordinary, true), ordinary);
    }
}
