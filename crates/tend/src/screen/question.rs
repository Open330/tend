//! The question on a Claude dialog, in one line.
//!
//! A Claude without hooks reports nothing, so a row that only said "claude is
//! waiting" sent the person to the pane to find out what for. The caller has
//! already classified the capture as [`super::ScreenState::Blocked`]; this
//! never decides state. The command or file body of a permission dialog is
//! left out: the line travels to lists and notifications.

use std::sync::OnceLock;

use regex::Regex;

const MAX_CHARS: usize = 200;
const PLAN: &str =
    "Claude has written up a plan and is ready to execute. Would you like to proceed?";

/// A dialog edge: a line of nothing but a horizontal rule.
fn is_rule(line: &str) -> bool {
    line.chars().count() >= 8 && line.chars().all(|c| matches!(c, '─' | '╌' | '▔'))
}

/// `Ask · Topic`, `Ask  Topic  Submit`, `☐ Topic`, `←  ☐ Topic  ✔ Submit  →`.
fn is_header(line: &str) -> bool {
    line.starts_with("Ask ·") || line.starts_with("Ask  ") || line.starts_with(['←', '☐', '☒', '✔'])
}

/// What the dialog at the end of a prepared Claude capture asks. `None` when
/// the answers or the text above them are not where a known dialog has them.
#[must_use]
pub fn claude_question(text: &str) -> Option<String> {
    static FIRST: OnceLock<Regex> = OnceLock::new();
    let first = FIRST.get_or_init(|| {
        Regex::new(r"^[ \t]*(?:[❯›>][ \t]*)?1\.[ \t]+(.*)$").expect("static regex is valid")
    });
    let lines: Vec<&str> = text.lines().collect();
    // A plan's own numbered steps come before the answers, so the last wins.
    let (at, answer) = lines
        .iter()
        .enumerate()
        .rev()
        .find_map(|(at, line)| Some((at, first.captures(line)?.get(1)?.as_str())))?;
    if answer.starts_with("Submit answers") {
        return Some("Submit your answers?".into());
    }
    // A narrow pane draws a bar beside the question.
    let bare = |line: &&str| line.trim().trim_start_matches('│').trim().to_owned();
    let mut asked: Vec<String> = lines[..at]
        .iter()
        .rev()
        .map(bare)
        .skip_while(String::is_empty)
        .take_while(|line| !line.is_empty() && !is_rule(line) && !is_header(line))
        .collect();
    asked.reverse();
    let mut question = asked.join(" ");
    if question == "Would you like to proceed?" && text.contains("Ready to code?") {
        question = PLAN.into();
    } else if question == "Do you want to proceed?" {
        // The dialog's first line names the tool: "Bash command".
        let title = lines[..at]
            .iter()
            .rposition(|line| line.trim().starts_with("────────"))
            .and_then(|rule| lines[rule + 1..at].iter().map(bare).find(|l| !l.is_empty()))
            .filter(|title| *title != question);
        if let Some(title) = title {
            question = format!("{title} · {question}");
        }
    }
    let question: String = question.chars().filter(|c| !c.is_control()).collect();
    if question.is_empty() {
        return None;
    }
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
                "runbash" => &["Bash command · Do you want to proceed?"],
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

    #[test]
    fn a_long_question_is_cut_and_a_screen_without_answers_has_none() {
        let long = format!(
            "  Ask · Topic\n\n  {}?\n  ❯ 1. Yes\n  esc to cancel",
            "왜 ".repeat(300)
        );
        let cut = claude_question(&long).unwrap();
        assert!(
            cut.ends_with('…') && cut.chars().count() <= MAX_CHARS + 1,
            "{cut}"
        );
        assert_eq!(claude_question("  Which one?\n  esc to cancel"), None);
        assert_eq!(
            claude_question("  Ask · Topic\n  ❯ 1. Yes\n  esc to cancel"),
            None
        );
    }
}
