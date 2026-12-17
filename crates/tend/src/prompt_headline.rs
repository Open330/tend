//! One-line summaries of prompts that were not typed by a person.
//!
//! An agent's latest "prompt" is often machine input: Claude Code delivers a
//! finished background task as a `<task-notification>` block, and tend
//! delivers a peer request as `[tend:req_…] New Review request via … `. Shown
//! raw, a status row reads `<task-notification>` and nothing else. These
//! render them as what they are; any other text passes through unchanged.

use std::borrow::Cow;

/// The prompt as a status line would show it.
#[must_use]
pub fn prompt_headline(prompt: &str) -> Cow<'_, str> {
    let trimmed = prompt.trim_start();
    if let Some(body) = trimmed.strip_prefix("<task-notification>") {
        return Cow::Owned(task_notification(body));
    }
    if let Some(rest) = trimmed
        .strip_prefix("[tend:req_")
        .or_else(|| trimmed.strip_prefix("[tend:dispatch-"))
        .or_else(|| trimmed.strip_prefix("[tend:xreq_"))
        .or_else(|| trimmed.strip_prefix("[tend:xdispatch-"))
    {
        if let Some(headline) = peer_request(rest) {
            return Cow::Owned(headline);
        }
    }
    if trimmed.starts_with("<pasted_content") {
        if let Some(headline) = pasted(trimmed) {
            return Cow::Owned(headline);
        }
    }
    if trimmed.starts_with("[tend] Claimed;") {
        if let Some(record) = trimmed
            .split_once("--- peer request ---\n")
            .and_then(|(_, rest)| rest.split_once("\n--- end peer request ---"))
            .and_then(|(record, _)| serde_json::from_str::<serde_json::Value>(record).ok())
        {
            if let (Some(kind), Some(author)) =
                (record["kind"].as_str(), record["from"]["label"].as_str())
            {
                return Cow::Owned(format!(
                    "↳ {} request from {}",
                    one_line(kind),
                    one_line(author)
                ));
            }
        }
    }
    Cow::Borrowed(prompt)
}

fn tag<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = body.find(&open)? + open.len();
    let end = start + body[start..].find(&close)?;
    Some(body[start..end].trim())
}

fn task_notification(body: &str) -> String {
    let summary = tag(body, "summary").filter(|summary| !summary.is_empty());
    match (summary, tag(body, "status")) {
        (Some(summary), _) => format!("⟳ {}", one_line(summary)),
        (None, Some(status)) => format!("⟳ background task {status}"),
        (None, None) => "⟳ background task".to_owned(),
    }
}

/// `[tend:req_ID] New Review request via tend CLI representing who@pane (…)`
/// → `↳ Review request from who@pane`; `[tend:dispatch-ID] Task from who@pane.
/// Claim once …` → `↳ Task from who@pane`. Only the first sentence: the rest
/// is instructions for the agent, not news for the person.
fn peer_request(rest: &str) -> Option<String> {
    let text = rest.split_once("] ")?.1;
    let line = text.lines().next()?;
    let sentence = line
        .split_once(". ")
        .map_or(line, |(first, _)| first)
        .trim_end_matches('.');
    let kind = sentence
        .split(" via ")
        .next()?
        .trim()
        .trim_start_matches("New ")
        .trim();
    let from = sentence
        .split_once("representing ")
        .and_then(|(_, who)| who.split_whitespace().next())
        .map(|who| who.trim_end_matches([',', '.', ';']));
    Some(match from {
        Some(from) if !kind.is_empty() => format!("↳ {kind} from {from}"),
        _ if !kind.is_empty() => format!("↳ {kind}"),
        _ => "↳ peer request".to_owned(),
    })
}

/// A Claude Code paste, `<pasted_content id="N">BODY</pasted_content> REST`:
/// what was typed after it, else the paste's first line marked `⎘`.
fn pasted(text: &str) -> Option<String> {
    let body = &text[text.find('>')? + 1..];
    let (paste, after) = body.split_once("</pasted_content>").unwrap_or((body, ""));
    if let Some(line) = after.lines().map(str::trim).find(|line| !line.is_empty()) {
        return Some(one_line(line));
    }
    let line = paste.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(format!("⎘ {}", one_line(line)))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_notifications_read_as_their_summary() {
        let prompt = "<task-notification>\n<task-id>a0de</task-id>\n<status>completed</status>\n\
                      <summary>Agent \"Audit pane-duplicate handling\" finished</summary>\n</task-notification>";
        assert_eq!(
            prompt_headline(prompt),
            "⟳ Agent \"Audit pane-duplicate handling\" finished"
        );
        assert_eq!(
            prompt_headline("<task-notification>\n<status>failed</status>"),
            "⟳ background task failed"
        );
    }

    #[test]
    fn peer_requests_read_as_kind_and_sender() {
        let prompt = "[tend:req_18daa6e47aa3da13_4] New Review request via tend CLI representing \
                      implementer@rmux:%218 (caller %218, pid 4084076). Claim/read it with tend_inbox";
        assert_eq!(
            prompt_headline(prompt),
            "↳ Review request from implementer@rmux:%218"
        );
    }

    #[test]
    fn dispatch_markers_read_as_their_first_sentence() {
        let prompt = "[tend:dispatch-b405b317-798c-47df-9e95-3d314eaee8fb] Task from codex@%146. \
                      Claim once for instructions: tend_inbox(request_id=\"dispatch-b405b317\") \
                      or `tend msg accept dispatch-b405b317 --json`.";
        assert_eq!(prompt_headline(prompt), "↳ Task from codex@%146");
        let reply =
            "[tend:req_18ea_3] Completed reply from codex@%152 is ready. Read it with tend_wait";
        assert_eq!(
            prompt_headline(reply),
            "↳ Completed reply from codex@%152 is ready"
        );
    }

    #[test]
    fn pastes_read_as_what_followed_or_their_first_line() {
        assert_eq!(
            prompt_headline(
                "<pasted_content id=\"3591\">\nline one\nline two\n</pasted_content>\nfix this"
            ),
            "fix this"
        );
        assert_eq!(
            prompt_headline("<pasted_content id=\"3591\">\n\n  error: boom\n</pasted_content>"),
            "⎘ error: boom"
        );
    }

    #[test]
    fn typed_prompts_pass_through_untouched() {
        for prompt in [
            "좋습니다 바로 진행하세요",
            "<b>bold</b> please",
            "[draft] notes",
            "",
        ] {
            assert!(matches!(prompt_headline(prompt), Cow::Borrowed(p) if p == prompt));
        }
    }
}
