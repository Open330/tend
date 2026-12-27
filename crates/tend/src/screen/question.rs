//! The question on a Claude dialog, in one line.
//!
//! A Claude without hooks reports nothing, so a row that only said "claude is
//! waiting" sent the person to the pane to find out what for. The caller has
//! already classified the capture as [`super::ScreenState::Blocked`]; this
//! never decides state.
//!
//! The line travels to lists, notifications and paired devices, so only the
//! question itself is taken: never the command or file body above it, nor an
//! answer below. Anything that is not exactly where a known dialog has it
//! gives `None`, and the row stays generic.

use std::sync::OnceLock;

use regex::Regex;

const MAX_CHARS: usize = 200;
const PERMISSION: &str = "Claude asks for permission. Do you want to proceed?";
const PLAN: &str =
    "Claude has written up a plan and is ready to execute. Would you like to proceed?";
const SUBMIT: &str = "Submit your answers?";

/// A dialog edge: a line of nothing but a horizontal rule.
fn is_rule(line: &str) -> bool {
    line.chars().count() >= 8 && line.chars().all(|c| matches!(c, '─' | '╌' | '▔'))
}

/// `Ask · Topic`, `Ask  Topic  Submit`, `☐ Topic`, `←  ☐ Topic  ✔ Submit  →`.
fn is_header(line: &str) -> bool {
    line.starts_with("Ask ·") || line.starts_with("Ask  ") || line.starts_with(['←', '☐', '☒', '✔'])
}

/// A numbered answer: the column of its number, the number, its text.
fn answer(line: &str) -> Option<(usize, &str, &str)> {
    static ANSWER: OnceLock<Regex> = OnceLock::new();
    let found = ANSWER
        .get_or_init(|| {
            Regex::new(r"^([ \t]*(?:[❯›>][ \t]*)?)([0-9]{1,2})\.[ \t]+(.*)$")
                .expect("static regex is valid")
        })
        .captures(line)?;
    let text = found.get(3)?.as_str().trim_end();
    Some((found[1].chars().count(), found.get(2)?.as_str(), text))
}

/// What the dialog at the end of a prepared Claude capture asks.
#[must_use]
pub fn claude_question(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    // A plan's own numbered steps come before the answers, so the last list
    // that starts at 1 and goes on to 2 in the same column wins.
    let (at, first, second) = (0..lines.len()).rev().find_map(|at| {
        let (column, number, first) = answer(lines[at])?;
        if number != "1" {
            return None;
        }
        let (next, number, second) = lines[at + 1..].iter().find_map(|line| answer(line))?;
        (next == column && number == "2").then_some((at, first, second))
    })?;
    if first == "Submit answers" && second == "Cancel" {
        return Some(SUBMIT.into());
    }

    // The paragraph above the answers, and the line above that. A narrow
    // pane draws a bar beside the question.
    let mut above = lines[..at]
        .iter()
        .rev()
        .map(|line| line.trim().trim_start_matches('│').trim())
        .skip_while(|line| line.is_empty())
        .peekable();
    let mut asked = Vec::new();
    while let Some(line) =
        above.next_if(|line| !line.is_empty() && !is_rule(line) && !is_header(line))
    {
        // An answer that wrapped into something like a list.
        if answer(line).is_some() || line.starts_with(['❯', '›', '>']) {
            return None;
        }
        asked.push(line);
    }
    asked.reverse();
    let asks = above.find(|line| !line.is_empty()).is_some_and(is_header);
    let question = asked.join(" ");
    let question = match question.as_str() {
        "" => return None,
        "Do you want to proceed?" => return Some(PERMISSION.into()),
        "Would you like to proceed?" | PLAN => return Some(PLAN.into()),
        permission if permission.starts_with("Do you want to ") && permission.ends_with('?') => {
            question
        }
        _ if asks => question,
        _ => return None,
    };
    // An external row's id is hidden from paired devices by its shape, which
    // a wrapped line breaks and joining it back does not restore.
    if ["\n", " ", ""]
        .iter()
        .any(|gap| crate::collaboration::stale_external_text(&asked.join(gap)))
    {
        return None;
    }
    let question: String = question
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    Some(match question.char_indices().nth(MAX_CHARS) {
        Some((cut, _)) => format!("{}…", question[..cut].trim_end()),
        None => question,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every dialog captured from a real session reads as the same sentence at
    /// every width, version and cursor position.
    #[test]
    fn every_captured_dialog_names_its_question() {
        let mut seen = std::collections::BTreeSet::new();
        for screen in include_str!("fixtures/claude-dialogs.txt")
            .split("=== ")
            .skip(1)
        {
            let (name, screen) = screen.split_once('\n').unwrap();
            let question = claude_question(&crate::screen::prepare_capture(screen, 40));
            let expected: &[&str] = match name.split_whitespace().last().unwrap() {
                "twoquestions" => &[
                    "Which database?",
                    "Which checks should run?",
                    "Submit your answers?",
                ],
                "migrate" => &["Drop the old total column now, or keep it for one release?"],
                "runbash" => &[PERMISSION],
                "writefile" => &["Do you want to create orders.sql?"],
                "fetchpage" => &["Do you want to allow Claude to fetch this content?"],
                "planit" => &[PLAN],
                other => panic!("a new dialog needs its question here: {other}"),
            };
            let question = question.unwrap_or_else(|| panic!("{name}\n{screen}"));
            assert!(
                expected.contains(&question.as_str()),
                "{name}: {question}\n{screen}"
            );
            assert!(
                !question.contains("migrate-test"),
                "no command text: {question}"
            );
            seen.insert(question);
        }
        assert_eq!(seen.len(), 8, "{seen:?}");
    }

    fn captured(name: &str) -> String {
        include_str!("fixtures/claude-dialogs.txt")
            .split("=== ")
            .find_map(|screen| screen.strip_prefix(name))
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_permission_never_carries_the_command_or_an_answer() {
        let screen = captured("2.1.358 n110 runbash\n");
        let body = screen.replace(
            " make migrate-test\n╌",
            " cat <<X\n ────────────\n export TOKEN=DEMO\n╌",
        );
        assert!(body.contains("TOKEN"));
        assert_eq!(claude_question(&body).as_deref(), Some(PERMISSION));
        // An answer that names the command and wraps like a list.
        for wrapped in ["      1. more *", "      1. more\n      2. less *"] {
            let answers = screen.replace(
                "for: make migrate-test *",
                &format!("for: echo TOKEN=DEMO\n{wrapped}"),
            );
            assert!(answers.contains("TOKEN"));
            let question = claude_question(&answers);
            assert!(
                question.as_deref().is_none_or(|q| q == PERMISSION),
                "{question:?}"
            );
        }
        // Text above the question with no blank line between is not part of it.
        let glued = "  export TOKEN=DEMO\n  Do you want to proceed?\n  ❯ 1. Yes\n    2. No\n";
        assert_eq!(claude_question(glued), None);
        // The same dialog with its top scrolled off reads the same.
        let cropped = &screen[screen.find(" make migrate-test\n╌").unwrap()..];
        assert_eq!(claude_question(cropped).as_deref(), Some(PERMISSION));
    }

    #[test]
    fn only_the_real_submit_step_asks_to_submit() {
        let later =
            captured("2.1.358 n110 twoquestions\n").replace("Postgres", "Submit answers later");
        assert_eq!(claude_question(&later).as_deref(), Some("Which database?"));
    }

    #[test]
    fn text_that_could_mislead_or_name_an_external_row_is_not_passed_on() {
        let ask = |question: &str| {
            claude_question(&format!(
                "  Ask · Topic\n\n  {question}\n  ❯ 1. Yes\n    2. No\n  esc to cancel"
            ))
        };
        assert_eq!(
            ask("Approve report\u{202e}txt.exe\u{202c}?").as_deref(),
            Some("Approve reporttxt.exe?")
        );
        assert_eq!(ask("Reply to xreq_18e7f3fc81ee47e8_36_x?"), None);
        assert_eq!(ask("Reply to xre\n  q_18e7f3fc81ee47e8_36_x?"), None);
    }

    #[test]
    fn a_long_question_is_cut_and_a_screen_without_answers_has_none() {
        let long = format!(
            "  Ask · Topic\n\n  {}?\n  ❯ 1. Yes\n    2. No\n  esc to cancel",
            "왜 ".repeat(300)
        );
        let cut = claude_question(&long).unwrap();
        assert!(
            cut.ends_with('…') && cut.chars().count() <= MAX_CHARS + 1,
            "{cut}"
        );
        assert_eq!(claude_question("  Which one?\n  esc to cancel"), None);
        assert_eq!(
            claude_question("  Ask · Topic\n  ❯ 1. Yes\n    2. No\n  esc to cancel"),
            None
        );
    }
}
