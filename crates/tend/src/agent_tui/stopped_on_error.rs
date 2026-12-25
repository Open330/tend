//! Whether Claude's screen shows a turn that ended on an API error and an
//! empty composer waiting for the next message.
//!
//! The registry's `Error` alone does not say so: it outlives later tool
//! activity, and no hook reports a draft or an open menu. Fails closed: any
//! screen not read as this one is not it.

/// The line Claude leaves for a turn that gave up on an API error. While it
/// still retries, a spinner (`✻ … · retrying in 25s · attempt 7/10`) stands
/// there instead, and its own messages open with another mark.
const ERROR_LINE: &str = "∷ API Error";

/// Non-blank lines Claude draws under its composer: status line, mode footer
/// and its list of background agents. More means the composer is old.
const BELOW_COMPOSER: usize = 14;

/// What a screen shows of a turn that ended on an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoppedOnError {
    /// The error is the last thing in the transcript, above an empty composer.
    Empty,
    /// The same, but something is typed into the composer.
    Draft,
    /// Anything else: a retry, a running turn, a dialog, a queued prompt, or
    /// a screen this module does not recognise.
    No,
}

/// Read `raw`, a capture with its colour escapes: they are what tells the
/// composer's dim hint (`Send a message to try again`) from typed text.
pub(crate) fn stopped_on_error(raw: &str) -> StoppedOnError {
    let styled: Vec<&str> = raw.lines().collect();
    let plain: Vec<String> = styled
        .iter()
        .map(|line| crate::screen::strip_ansi(line).trim_end().to_owned())
        .collect();
    let screen = plain.join("\n");
    if super::turn_running(&screen) || super::open_question(&screen).is_some() {
        return StoppedOnError::No;
    }
    let rules: Vec<usize> = (0..plain.len()).filter(|&at| is_rule(&plain[at])).collect();
    let [.., top, bottom] = rules[..] else {
        return StoppedOnError::No;
    };
    let below: Vec<&str> = plain[bottom + 1..]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    if below.len() > BELOW_COMPOSER || below.iter().any(|line| offers_escape_or_option(line)) {
        return StoppedOnError::No;
    }
    // Wrapped lines, tips and notices under a block are indented; the next
    // block (a queued prompt, a spinner, a task notice) opens in column 0.
    let last_block = plain[..top]
        .iter()
        .rfind(|line| !line.is_empty() && !line.starts_with([' ', '\t']));
    if !last_block.is_some_and(|line| line.starts_with(ERROR_LINE)) {
        return StoppedOnError::No;
    }
    let Some(first) = plain.get(top + 1).filter(|_| top + 1 < bottom) else {
        return StoppedOnError::No;
    };
    let Some(typed) = first.strip_prefix('❯') else {
        return StoppedOnError::No;
    };
    let one_row = top + 2 == bottom;
    if one_row && (typed.trim().is_empty() || is_hint(styled[top + 1])) {
        StoppedOnError::Empty
    } else {
        StoppedOnError::Draft
    }
}

fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.chars().count() >= 5 && line.chars().all(|c| c == '─')
}

/// `… · esc to interrupt`, whole or cut at the pane's edge, or a numbered
/// menu row.
fn offers_escape_or_option(line: &str) -> bool {
    let row = line.trim_start_matches(['❯', '›', '>']).trim_start();
    let digits = row.chars().take_while(char::is_ascii_digit).count();
    (digits > 0 && row[digits..].starts_with(". "))
        || line
            .split('·')
            .any(|part| part.trim_start().to_lowercase().starts_with("esc"))
}

/// Whether the composer row holds only Claude's own hint: every character
/// drawn dim, bar the first when the cursor stands on it. Typed text is
/// never dim, even the hint's own words.
fn is_hint(styled: &str) -> bool {
    let Some((_, text)) = styled.split_once('❯') else {
        return false;
    };
    let (mut dim, mut inverse) = (false, false);
    let mut shown = 0;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() != Some('[') {
                return false;
            }
            let mut params = String::new();
            loop {
                match chars.next() {
                    Some('m') => break,
                    Some(c) if c.is_ascii_digit() || c == ';' => params.push(c),
                    _ => return false,
                }
            }
            let mut codes = params.split(';');
            while let Some(code) = codes.next() {
                match code {
                    "" | "0" => (dim, inverse) = (false, false),
                    "2" => dim = true,
                    "7" => inverse = true,
                    "22" => dim = false,
                    "27" => inverse = false,
                    // A colour's own numbers are not styles.
                    "38" | "48" | "58" => {
                        let skip = if codes.next() == Some("5") { 1 } else { 3 };
                        for _ in 0..skip {
                            codes.next();
                        }
                    }
                    _ => {}
                }
            }
        } else if !c.is_whitespace() {
            shown += 1;
            if !(dim || (shown == 1 && inverse)) {
                return false;
            }
        }
    }
    // One character under the cursor could as well be a draft.
    shown > 1
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const HINT: &str = "\x1b[39m❯\u{a0}\x1b[7mS\x1b[0;2mend a message to try again\x1b[0m";
    const EMPTY: &str = "\x1b[38;5;248m❯\u{a0}\x1b[7m\x1b[39m \x1b[0m";
    const ERROR: &str = "\x1b[38;5;211m\x1b[49m∷\x1b[39m \x1b[38;5;211mAPI Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)\x1b[39m";
    const FOOTER: &str =
        "\x1b[39m  \x1b[38;5;220m⏵⏵ auto mode on\x1b[38;5;248m (shift+tab to cycle)\x1b[39m";

    /// Claude Code 2.1.358's screen, as tmux captures it with colours.
    fn claude(last: &str, composer: &str, footer: &str) -> String {
        let rule = format!("\x1b[38;5;244m{}", "─".repeat(100));
        format!("⏺ On it.\n\n❯ Run the tests\n\n{last}\n\n{rule}\n{composer}\n{rule}\n{footer}\n")
    }

    /// Stopped on ENOTFOUND, waiting for a message.
    pub(crate) fn stopped_screen() -> String {
        claude(ERROR, HINT, FOOTER)
    }

    /// The same with a half-typed message.
    pub(crate) fn draft_screen() -> String {
        claude(ERROR, "\x1b[39m❯\u{a0}half a draft\x1b[7m \x1b[0m", FOOTER)
    }

    #[test]
    fn an_error_above_an_empty_composer_is_stopped() {
        assert_eq!(stopped_on_error(&stopped_screen()), StoppedOnError::Empty);
        assert_eq!(
            stopped_on_error(&claude(ERROR, EMPTY, FOOTER)),
            StoppedOnError::Empty
        );
        // The hint without the cursor on it, as an unfocused pane draws it.
        let unfocused = "❯\u{a0}\x1b[2mSend a message to try again\x1b[0m";
        assert_eq!(
            stopped_on_error(&claude(ERROR, unfocused, FOOTER)),
            StoppedOnError::Empty
        );
        // A narrow pane wraps the error; notices below it are indented.
        let wrapped = "∷ API Error: Can't reach \n  the API server — check \n  your internet or DNS \n  (ENOTFOUND)\n              ◐ medium · /effort";
        assert_eq!(
            stopped_on_error(&claude(wrapped, HINT, "  ⏵⏵ auto mode on")),
            StoppedOnError::Empty
        );
        // A connection lost during the answer, drawn in italics, with a
        // status line and background agents under the composer.
        let lost = "\x1b[38;5;211m∷\x1b[39m \x1b[3m\x1b[38;5;211mAPI Error: Connection lost mid-response. The response above may be incomplete.\x1b[0m";
        let footer = "  ~/p/app  Opus 5.6  44%\n  ⎇ main  (+0,-0)\n  ⏵⏵ bypass permissions on · 1 shell · ← 2 agents · ↓ to manage";
        assert_eq!(
            stopped_on_error(&claude(lost, EMPTY, footer)),
            StoppedOnError::Empty
        );
    }

    #[test]
    fn typed_text_is_a_draft_even_in_the_hints_words() {
        for composer in [
            "\x1b[39m❯\u{a0}half a draft\x1b[7m \x1b[0m",
            "\x1b[39m❯ Send a message to try again\x1b[7m \x1b[0m",
            // The cursor moved back to the start, on one character, and a
            // colour whose number is 2.
            "\x1b[39m❯\u{a0}\x1b[7mS\x1b[0mend a message to try again",
            "\x1b[39m❯\u{a0}\x1b[7mx\x1b[0m",
            "❯\u{a0}\x1b[38;5;2mcontinue\x1b[0m",
            // More than one row, the first of them blank.
            "❯\u{a0}\n  second line",
            "❯\u{a0}\n",
        ] {
            assert_eq!(
                stopped_on_error(&claude(ERROR, composer, FOOTER)),
                StoppedOnError::Draft,
                "{composer:?}"
            );
        }
    }

    #[test]
    fn a_retry_a_turn_a_queued_prompt_or_a_dialog_is_not_stopped() {
        let retry = "✻ Can't reach the API server — check your internet or DNS (ENOTFOUND) · retrying in 25s · attempt 7/10";
        let interrupt = "  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt";
        for (last, footer) in [
            (retry.to_owned(), interrupt),
            (retry.to_owned(), FOOTER),
            // The error of an earlier turn, with something newer below it.
            (format!("{ERROR}\n\n❯ continue\n\n{retry}"), interrupt),
            (format!("{ERROR}\n\n❯ continue\n\n✻ Thinking… (3s)"), FOOTER),
            (
                format!("{ERROR}\n\n❯ queued one\n  ctrl+x ctrl+s to send now"),
                FOOTER,
            ),
            (format!("{ERROR}\n\n⏺ Back on it."), FOOTER),
            (ERROR.to_owned(), interrupt),
            (ERROR.to_owned(), "  ⏵⏵ auto mode on · esc to inte…"),
            (ERROR.to_owned(), "  ❯ 1. Yes\n    2. No"),
            // The words in a message of the agent's own.
            ("⏺ API Error: Can't reach the API server".to_owned(), FOOTER),
        ] {
            assert_eq!(
                stopped_on_error(&claude(&last, HINT, footer)),
                StoppedOnError::No,
                "{last}\n{footer}"
            );
        }
        // A dialog takes the composer's place.
        let menu = format!(
            "❯ hi\n\n{ERROR}\n\n▔▔▔▔▔▔▔▔\n  Select model\n\n  ❯ 1. Default\n    2. Opus\n\n  enter to save · esc to cancel\n"
        );
        assert_eq!(stopped_on_error(&menu), StoppedOnError::No);
        let approval = format!(
            "{}\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel · Tab to amend\n",
            stopped_screen()
        );
        assert_eq!(stopped_on_error(&approval), StoppedOnError::No);
        assert_eq!(stopped_on_error(""), StoppedOnError::No);
    }
}
