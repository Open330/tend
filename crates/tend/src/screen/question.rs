//! The question on a Claude dialog, in one line.
//!
//! A Claude without hooks reports nothing, so a row that only said "claude is
//! waiting" sent the person to the pane to find out what for. The caller has
//! already classified the capture as [`super::ScreenState::Blocked`]; this
//! never decides state.
//!
//! The line travels to lists, notifications and paired devices. Only a
//! question Claude put to the person is quoted. A permission or a plan gets a
//! fixed sentence, because the dialog around it shows a command or a file.
//! Anything that is not where a known dialog has it gives `None`, and the row
//! stays generic.

use std::sync::OnceLock;

use regex::Regex;

const MAX_CHARS: usize = 200;

/// How every line from here starts, so that one can be told from a message an
/// agent reported ([`crate::automation`] gives rules the generic wait).
pub const SCREEN_QUESTION: &str = "Claude asks: ";
const PERMISSIONS: [(&str, &str); 5] = [
    ("Do you want to create ", "May I create a file?"),
    ("Do you want to make this edit ", "May I edit a file?"),
    ("Do you want to overwrite ", "May I overwrite a file?"),
    (
        "Do you want to allow Claude to fetch ",
        "May I fetch a page?",
    ),
    ("Do you want to ", "May I go on? (permission)"),
];
const PLAN: &str = "A plan is ready. Would you like to proceed?";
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
    asked(text).map(|question| format!("{SCREEN_QUESTION}{question}"))
}

/// Whether a prepared Claude capture ends in a question with choices, however
/// tall. The rules in `agents/claude.toml` read a bounded number of lines, so
/// the header of a question with long choices is out of their reach. This
/// needs all of it: the edge and header, the choices with the cursor on one,
/// and the hint as the last thing on the screen.
#[must_use]
pub fn claude_asks_on_a_tall_screen(text: &str) -> bool {
    static HINT: OnceLock<Regex> = OnceLock::new();
    static CURSOR: OnceLock<Regex> = OnceLock::new();
    let hint = HINT.get_or_init(|| {
        Regex::new(r"(?m)(?:^|·)[ \t]*[Ee]sc\s+to\s+cancel\s*\z").expect("static regex is valid")
    });
    let cursor = CURSOR.get_or_init(|| {
        Regex::new(r"^[ \t]*[❯›>][ \t]*(?:[0-9]{1,2}\.[ \t]|(?:Next|Submit)[ \t]*$)")
            .expect("static regex is valid")
    });
    if !hint.is_match(text) {
        return false;
    }
    let lines: Vec<&str> = text.lines().collect();
    dialog(&lines).is_some_and(|dialog| {
        dialog.asks
            && lines[dialog.answers..]
                .iter()
                .any(|line| cursor.is_match(line))
    })
}

/// A dialog as read from the screen.
struct Dialog {
    /// Its question under a header, not a permission, a plan or the last step.
    asks: bool,
    /// The line of its first answer.
    answers: usize,
    /// What it asks, when that may be passed on.
    question: Option<String>,
}

fn asked(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    dialog(&lines)?.question
}

fn dialog(lines: &[&str]) -> Option<Dialog> {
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
    let fixed = |question: &str| Dialog {
        asks: false,
        answers: at,
        question: Some(question.to_owned()),
    };
    if first == "Submit answers" && second == "Cancel" {
        return Some(fixed(SUBMIT));
    }

    // The paragraph above the answers, and the line above that. A narrow
    // pane draws a bar beside the question.
    let bare = |line: &'_ str| line.trim().trim_start_matches('│').trim().to_owned();
    let mut above = lines[..at]
        .iter()
        .rev()
        .skip_while(|line| bare(line).is_empty())
        .peekable();
    let mut asked = Vec::new();
    while let Some(line) = above.next_if(|line| {
        let line = bare(line);
        !line.is_empty() && !is_rule(&line) && !is_header(&line)
    }) {
        let line = bare(line);
        // An answer that wrapped into something like a list.
        if answer(&line).is_some() || line.starts_with(['❯', '›', '>']) {
            return None;
        }
        asked.push(line);
    }
    asked.reverse();
    // Claude's own question sits under a header right below the edge of the
    // dialog, which starts at the first column. A command, a file or an answer
    // is indented, so nothing they show passes for that. A header without
    // that edge, or a question with nothing above it, has its top cut off and
    // could be either: name nothing.
    let mut above = above.filter(|line| !line.trim().is_empty());
    let asks = is_header(above.next()?.trim());
    if asks
        && !above
            .next()
            .is_some_and(|line| line.starts_with('─') && is_rule(line.trim_end()))
    {
        return None;
    }
    let question = asked.join(" ");
    if question.is_empty() {
        return None;
    }
    if !asks {
        if question.ends_with("Would you like to proceed?") {
            return Some(fixed(PLAN));
        }
        return PERMISSIONS
            .iter()
            .find(|(start, _)| question.starts_with(start))
            .map(|(_, says)| fixed(says));
    }
    // An external row's id is hidden from paired devices by its shape, which
    // a wrapped line breaks and joining it back does not restore.
    if ["\n", " ", ""]
        .iter()
        .any(|gap| crate::collaboration::stale_external_text(&asked.join(gap)))
    {
        return Some(Dialog {
            asks,
            answers: at,
            question: None,
        });
    }
    let question: String = question
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    Some(Dialog {
        asks,
        answers: at,
        question: Some(match question.char_indices().nth(MAX_CHARS) {
            Some((cut, _)) => format!("{}…", question[..cut].trim_end()),
            None => question,
        }),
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
            let question = asked(&crate::screen::prepare_capture(screen, 40));
            let expected: &[&str] = match name.split_whitespace().last().unwrap() {
                "twoquestions" => &[
                    "Which database?",
                    "Which checks should run?",
                    "Submit your answers?",
                ],
                "migrate" => &["Drop the old total column now, or keep it for one release?"],
                "runbash" => &["May I go on? (permission)"],
                "writefile" => &["May I create a file?"],
                "fetchpage" => &["May I fetch a page?"],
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
        assert_eq!(asked(&body).as_deref(), Some("May I go on? (permission)"));
        // An answer that names the command and wraps like a list.
        for wrapped in ["      1. more *", "      1. more\n      2. less *"] {
            let answers = screen.replace(
                "for: make migrate-test *",
                &format!("for: echo TOKEN=DEMO\n{wrapped}"),
            );
            assert!(answers.contains("TOKEN"));
            let question = asked(&answers);
            assert!(
                question
                    .as_deref()
                    .is_none_or(|q| q == "May I go on? (permission)"),
                "{question:?}"
            );
        }
        // Text above the question with no blank line between is not part of it.
        let glued = "  export TOKEN=DEMO\n  Do you want to proceed?\n  ❯ 1. Yes\n    2. No\n";
        assert_eq!(asked(glued), None);
        // A whole question and list inside the echoed command, and one glued on.
        for header in ["", "      Ask · Topic\n"] {
            let nested = screen.replace(
                "for: make migrate-test *",
                &format!("for: echo\n      ────────\n{header}      Do you want to print TOKEN=DEMO?\n      1. more\n      2. less *"),
            );
            for nested in [nested.replace("❯ 1. Yes", "❯ 1.Yes"), nested] {
                let question = asked(&nested).unwrap_or_default();
                assert!(!question.contains("TOKEN"), "{question}");
            }
        }
        let two = screen.replace(
            " Do you want to proceed?",
            " Do you want to print TOKEN=DEMO?\n Do you want to proceed?",
        );
        assert_eq!(asked(&two).as_deref(), Some("May I go on? (permission)"));
        // The same dialog with its top scrolled off reads the same.
        let cropped = &screen[screen.find(" make migrate-test\n╌").unwrap()..];
        assert_eq!(asked(cropped).as_deref(), Some("May I go on? (permission)"));
    }

    #[test]
    fn a_question_worded_like_a_permission_is_quoted() {
        for words in ["Would you like to proceed?", "Do you want to proceed?"] {
            let screen = captured("2.1.358 n110 twoquestions\n").replace("Which database?", words);
            assert_eq!(
                claude_question(&screen),
                Some(format!("Claude asks: {words}"))
            );
        }
    }

    #[test]
    fn a_file_name_that_wraps_into_a_header_is_not_quoted() {
        let screen = captured("2.1.358 n110 writefile\n").replace(
            "Do you want to create orders.sql?",
            "Do you want to create\n ✔ Completed reports from last week\n PRIVATE-name.sql?",
        );
        assert!(screen.contains("PRIVATE"));
        assert_eq!(asked(&screen), None);
    }

    #[test]
    fn a_question_whose_top_is_cut_off_is_not_taken_for_a_permission() {
        let screen = captured("2.1.358 n110 twoquestions\n");
        for question in ["Would you like to proceed?", "Do you want to proceed?"] {
            let screen = screen.replace("Which database?", question);
            assert_eq!(asked(&screen).as_deref(), Some(question));
            let header = screen
                .lines()
                .position(|line| is_header(line.trim()))
                .unwrap();
            // From the header, from below it, and from the question itself.
            let at = screen
                .lines()
                .position(|line| line.contains(question))
                .unwrap();
            for from in [header, header + 1, at] {
                let cut: Vec<_> = screen.lines().skip(from).collect();
                assert_eq!(asked(&cut.join("\n")), None);
            }
        }
    }

    #[test]
    fn the_transcript_above_the_dialog_does_not_matter() {
        let screen = captured("2.1.358 n110 twoquestions\n")
            .replace("❯ twoquestions now", "❯ now\n  1. Yesterday\n  1. Yes");
        assert!(screen.contains("Yesterday"));
        assert_eq!(asked(&screen).as_deref(), Some("Which database?"));
    }

    /// A real dialog whose choices have long descriptions, past the 40 lines
    /// the rules read.
    #[test]
    fn a_question_taller_than_the_rules_read_is_still_a_question() {
        for (name, choice) in [
            ("2.1.358 n110 twoquestions\n", "       Already in use\n"),
            ("2.1.358 n44 twoquestions\n", "       Already in use\n"),
            ("2.1.335 o100 twoquestions\n", "     Already in use\n"),
        ] {
            let screen = captured(name);
            assert!(screen.contains(choice), "{name}\n{screen}");
            let tall = screen.replace(choice, &choice.repeat(60));
            assert!(claude_asks_on_a_tall_screen(&tall), "{tall}");
            assert_eq!(asked(&tall).as_deref(), Some("Which database?"), "{name}");
            let below = tall
                .replace("❯ 1.", "  1.")
                .replace("  2. SQLite", "❯ 2. SQLite");
            assert!(claude_asks_on_a_tall_screen(&below), "{below}");

            // No cursor, more below the hint, or the top out of sight.
            assert!(!claude_asks_on_a_tall_screen(&tall.replace("❯ 1.", "  1.")));
            assert!(!claude_asks_on_a_tall_screen(&format!("{tall}\n❯ \n")));
            assert!(!claude_asks_on_a_tall_screen(
                &crate::screen::prepare_capture(&tall, 40)
            ));
        }
        for other in ["runbash", "writefile", "planit"] {
            let screen = captured(&format!("2.1.358 n110 {other}\n"));
            assert!(!claude_asks_on_a_tall_screen(&screen), "{screen}");
        }
        // One naming an external row is a question whose words are kept back.
        let tall = captured("2.1.358 n110 twoquestions\n")
            .replace("Which database?", "Reply to xreq_18e7f3fc81ee47e8_36_x?");
        assert!(claude_asks_on_a_tall_screen(&tall));
        assert_eq!(asked(&tall), None);
    }

    #[test]
    fn only_the_real_submit_step_asks_to_submit() {
        let later =
            captured("2.1.358 n110 twoquestions\n").replace("Postgres", "Submit answers later");
        assert_eq!(asked(&later).as_deref(), Some("Which database?"));
    }

    #[test]
    fn text_that_could_mislead_or_name_an_external_row_is_not_passed_on() {
        let ask = |question: &str| {
            asked(&format!(
                "────────\n  Ask · Topic\n\n  {question}\n  ❯ 1. Yes\n    2. No\n  esc to cancel"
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
            "────────\n  Ask · Topic\n\n  {}?\n  ❯ 1. Yes\n    2. No\n  esc to cancel",
            "왜 ".repeat(300)
        );
        let cut = asked(&long).unwrap();
        assert!(
            cut.ends_with('…') && cut.chars().count() <= MAX_CHARS + 1,
            "{cut}"
        );
        assert_eq!(asked("  Which one?\n  esc to cancel"), None);
        assert_eq!(
            asked("────────\n  Ask · Topic\n  ❯ 1. Yes\n    2. No\n  esc to cancel"),
            None
        );
    }
}
