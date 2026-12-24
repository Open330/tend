//! The live "a turn is running" line next to the composer, read so that a
//! narrow pane cannot hide it.
//!
//! Matching `esc to interrupt` or `… (12s` on one line misses what a narrow
//! pane does to them: the hint is cut (`· esc to…`, `• esc…`), the line wraps
//! inside its counter, or the suffix is dropped. The cut forms are weak
//! evidence by themselves, so they count only where the TUI draws its own
//! indicator: in Claude's mode footer, or in the block directly above the
//! composer. Transcript text is indented or opens with another mark there.

/// What both TUIs print while a turn can be interrupted.
const HINT: &str = "esc to interrupt";

/// Non-blank lines a TUI draws under its composer: status line, mode footer
/// and Claude's list of background agents. More means the composer is old.
const BELOW_COMPOSER: usize = 14;

/// Whether the indicator beside the composer on `screen` shows a running
/// turn. `false` also when no composer can be found.
pub(crate) fn live_turn(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().map(str::trim_end).collect();
    claude_live(&lines) || codex_live(&lines)
}

fn claude_live(lines: &[&str]) -> bool {
    let rules: Vec<usize> = (0..lines.len()).filter(|&at| is_rule(lines[at])).collect();
    let [.., top, bottom] = rules[..] else {
        return false;
    };
    let Some(below) = below_composer(lines, bottom) else {
        return false;
    };
    if !lines[top + 1..bottom]
        .first()
        .is_some_and(|line| line.trim_start().starts_with('❯'))
    {
        return false;
    }
    if below.iter().any(|line| footer_offers_interrupt(line)) {
        return true;
    }
    // Claude shows this hint only at rest.
    if below.iter().any(|line| line.contains("? for shortcuts")) {
        return false;
    }
    // Prompts queued during a turn sit between the spinner and the composer.
    let Some((first, whole)) = block_above(lines, top, |line| line.starts_with('❯')) else {
        return false;
    };
    // Claude marks its messages with `⏺` or, on other systems, `●`; `●` is
    // also the spinner when motion is reduced.
    let bullet_is_spinner = lines[..top].iter().any(|line| line.starts_with('⏺'));
    claude_spinner(first, bullet_is_spinner) || claude_spinner(&whole, bullet_is_spinner)
}

/// Claude's mode footer with the interrupt hint, whole or cut at the pane's
/// edge: `⏵⏵ auto mode on · 1 shell · esc to…`.
fn footer_offers_interrupt(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with(['⏵', '⏸'])
        && line
            .split(" · ")
            .skip(1)
            .map(str::trim)
            .any(|part| part == HINT || cut_hint(part).is_some_and(|kept| kept >= "esc".len()))
}

/// `✻ Thinking… (12s · ↓ 300 tokens)`, `● Forming… (running Stop hooks… 0/2 ·
/// 38s)`, or only `✻ Thinking…`. A finished turn's `✻ Baked for 2m 18s` has
/// no ellipsis, or one cut into it after the count.
fn claude_spinner(text: &str, bullet_is_spinner: bool) -> bool {
    let Some((mark, text)) = text.split_once(' ') else {
        return false;
    };
    let Some((label, rest)) = text.split_once('…') else {
        return false;
    };
    if !label.starts_with(char::is_alphanumeric) {
        return false;
    }
    let rest = rest.trim_start();
    match mark {
        "✢" | "✳" | "✶" | "✻" | "✽" | "·" | "*" => {
            rest.starts_with('(') || (rest.is_empty() && !counts_past_time(label))
        }
        // Also a message's mark, so the label alone is usually not enough.
        "●" | "⏺" => {
            let timed = rest.strip_prefix('(').is_some_and(opens_with_counter);
            let quoted = label.contains(['✢', '✳', '✶', '✻', '✽', '"', '`']);
            let lone_verb = mark == "●"
                && bullet_is_spinner
                && rest.is_empty()
                && label.ends_with("ing")
                && label.chars().all(char::is_alphabetic);
            (timed && !quoted) || lone_verb
        }
        _ => false,
    }
}

/// Whether a spinner's parenthesis opens with its counter, or with the hook
/// status that takes the counter's place and moves it one part on
/// (`running Stop hooks… 0/2 · 38s`). A time further in is a message's own:
/// `(12 tests · 3s)`.
fn opens_with_counter(inside: &str) -> bool {
    let mut parts = inside.split(" · ");
    let Some(first) = parts.next() else {
        return false;
    };
    let hook = first
        .strip_prefix("running ")
        .is_some_and(|rest| rest.contains(" hook"));
    is_elapsed(first) || (hook && parts.next().is_some_and(is_elapsed))
}

/// `Baked for 2m`, `Waiting for 4 background agents`.
fn counts_past_time(label: &str) -> bool {
    label
        .match_indices(" for ")
        .any(|(at, word)| label[at + word.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

fn codex_live(lines: &[&str]) -> bool {
    let Some(prompt) = lines.iter().rposition(|line| line.starts_with('›')) else {
        return false;
    };
    let Some(below) = below_composer(lines, prompt) else {
        return false;
    };
    if below.iter().any(|line| line.starts_with(['•', '◦', '■'])) {
        return false;
    }
    block_above(lines, prompt, is_rule).is_some_and(|(_, whole)| codex_status(&whole))
}

/// `• Working (3m 42s • esc to interrupt)`, cut anywhere after the counter
/// starts. Another header (a reasoning title) needs the counter and its `•`.
fn codex_status(text: &str) -> bool {
    let Some(text) = text.strip_prefix(['•', '◦']).map(str::trim_start) else {
        return false;
    };
    text.match_indices(" (").any(|(at, open)| {
        let header = &text[..at];
        let inside = &text[at + open.len()..];
        // A sentence quoting the status line is not the status line.
        if header != "Working" && header.contains("Working") {
            return false;
        }
        match inside.split_once('•') {
            Some((time, hint)) => {
                let hint = hint.trim_start();
                let whole = hint
                    .strip_prefix(HINT)
                    .and_then(|rest| rest.strip_prefix(')'))
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(" ·"));
                starts_with_elapsed(time.trim_end()) && (whole || cut_hint(hint).is_some())
            }
            None => {
                header == "Working"
                    && inside.starts_with(|c: char| c.is_ascii_digit())
                    && inside.ends_with('…')
            }
        }
    })
}

/// How many bytes of [`HINT`] are left in `text`, when it is that hint cut
/// with an ellipsis.
fn cut_hint(text: &str) -> Option<usize> {
    let kept = text.strip_suffix('…')?.trim_end();
    HINT.starts_with(kept).then_some(kept.len())
}

/// `12s`, `1m 3s`, `2h)`: a number and its unit, then the end of the word.
fn starts_with_elapsed(text: &str) -> bool {
    let unit = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let mut chars = unit.chars();
    unit.len() < text.len()
        && matches!(chars.next(), Some('s' | 'm' | 'h'))
        && !chars.next().is_some_and(char::is_alphanumeric)
}

/// `38s`, `2m 40s)` or one cut short (`2m 4…`), and nothing else: a message
/// may say `(run 12 · 5m elapsed)` or `(2h from now)`.
fn is_elapsed(text: &str) -> bool {
    let mut words = text.trim().trim_end_matches(')').split_whitespace();
    words.next().is_some_and(starts_with_elapsed)
        && words.all(|word| {
            starts_with_elapsed(word)
                || word
                    .strip_suffix('…')
                    .is_some_and(|cut| cut.chars().all(|c| c.is_ascii_digit()))
        })
}

fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.chars().count() >= 5 && line.chars().all(|c| c == '─')
}

/// The non-blank lines under the composer, or `None` when there are too many
/// for a TUI's own footer.
fn below_composer<'a>(lines: &[&'a str], composer: usize) -> Option<Vec<&'a str>> {
    let below: Vec<&str> = lines[composer + 1..]
        .iter()
        .copied()
        .filter(|line| !line.is_empty())
        .collect();
    (below.len() <= BELOW_COMPOSER).then_some(below)
}

/// The nearest block above `end` that opens in column 0, passing over lines
/// `skip` accepts: its first line, and the whole with wrapped lines joined.
/// Tips, task lists and update notices under a spinner are indented.
fn block_above<'a>(
    lines: &[&'a str],
    end: usize,
    skip: impl Fn(&str) -> bool,
) -> Option<(&'a str, String)> {
    let head = (0..end).rev().find(|&at| {
        let line = lines[at];
        !line.is_empty() && !line.starts_with([' ', '\t', '(']) && !skip(line)
    })?;
    let mut whole = lines[head].to_owned();
    for line in lines[head + 1..end].iter().take_while(|line| wraps(line)) {
        whole.push(' ');
        whole.push_str(line.trim_start());
    }
    Some((lines[head], whole))
}

/// Whether `line` continues the wrapped line above it: indented by exactly
/// two columns and opening with text, or a counter on a line of its own.
fn wraps(line: &str) -> bool {
    line.starts_with('(')
        || line.strip_prefix("  ").is_some_and(|text| {
            text.starts_with(|c: char| {
                c.is_alphanumeric() || matches!(c, '(' | ')' | '·' | '•' | '↓' | '↑' | '…')
            })
        })
}

#[cfg(test)]
mod tests {
    use super::super::turn_running;
    use super::*;
    use crate::screen::{bundled_manifests, prepare_capture, ScreenState};

    fn state(agent: &str, screen: &str) -> Option<ScreenState> {
        bundled_manifests()
            .into_iter()
            .find(|manifest| manifest.name == agent)
            .expect("bundled manifest")
            .classify(&prepare_capture(screen, 40))
    }

    /// Claude's screen at `width`: `above` the composer, `below` it.
    fn claude(width: usize, above: &str, below: &str) -> String {
        let rule = "─".repeat(width);
        format!("⏺ Done with the first part.\n\n{above}\n{rule}\n❯\u{a0}\n{rule}\n{below}\n")
    }

    fn codex(width: usize, above: &str) -> String {
        let rule = "─".repeat(width);
        format!(
            "• Read the file.\n\n{above}\n\n{rule}\n› Ask Codex to do anything\n{rule}\n  \
             model high · ~/project\n  ← for agents\n"
        )
    }

    #[test]
    fn claude_is_working_at_every_width() {
        let agents = "  ⏵⏵ bypass permissions on · 2 background tasks · esc…\n\n  ⏺ main\n  \
             ◯ general-purpose  Review the fix…  3s · ↓ 21.8k tokens";
        for (width, above, below) in [
            // Footers at 17 to 39 columns, 65, 66 and 80 are captured
            // layouts; the spinners under 39 columns are inferred.
            (17, "✻ Doodling…", "   ~/p/demo …\n  ⏵⏵ bypass"),
            (17, "● Doodling…", "   ~/p/demo …\n  ⏵⏵ bypass"),
            (20, "✻ Doodling… (2m\n  40s · ↓ 1.2k\n  tokens)", "  ⏵⏵ bypass"),
            (20, "● Doodling… (2m\n  40s · ↓ 1.2k\n  tokens)", "  ⏵⏵ bypass"),
            (22, "● Doodling…\n  (2m 40s)", "  ⏵⏵ bypass      · …"),
            (22, "● Doodling…\n(2m 40s)", "  ⏵⏵ bypass      · …"),
            (
                28,
                "✶ Checking the parser in\n  every module… (2m 40s)\n   ✔ Update installed · R…",
                "  ⏵⏵ bypass permissions on",
            ),
            (30, "✽ Doodling… (running Pos…", "  ⏵⏵ bypass permissions on"),
            (
                39,
                "● Doodling… (2m 40s · ↓ 1.2k tokens)\n   ✔ Update installed · Restart to u…",
                "   ~/w/demo  47%  130…\n  ⏵⏵ auto mode on · 1 shell · esc to…",
            ),
            // Only the cut hint: the spinner is out of view.
            (39, "", "  ⏵⏵ auto mode on · 1 shell · esc to…"),
            (65, "● Doodling… (5m 25s · thinking)", agents),
            (
                66,
                "● Doodling… (running PostToolUse hook · 38s · ↓ 1.1k tokens)\n  ⎿  Tip: Use /btw to ask\n     Claude",
                "  ⏵⏵ auto mode on · 4 background tasks · /tasks to see subagent…",
            ),
            // Agents listed under the footer push the spinner out of the last
            // twelve lines.
            (
                67,
                "● Doodling… (1m 11s · ↓ 5.5k tokens)\n  ⎿  Tip: Use /btw to ask\n     Claude",
                "   ~/p/demo  40%\n   ⎇ main  (+0,-0)\n  ⏵⏵ bypass permissions on · 5 background tasks · esc to interru…\n\n  ⏺ main\n  ◯ general-purpose  One…  6m 22s\n  ◯ general-purpose  Two…  6m 16s\n  ◯ general-purpose  Three…  6m 12s\n  ◯ general-purpose  Four…  6m 6s\n  ◯ general-purpose  Five…  6m 0s",
            ),
            (
                80,
                "● Doodling… (running Stop hooks… 0/2 · 3m 30s · ↓ 17.5k tokens)\n\n❯ then run it",
                "  ⏵⏵ bypass permissions on · 7 background tasks · esc to interrupt · ← 2 agen…",
            ),
        ] {
            let screen = claude(width, above, below);
            assert!(turn_running(&screen), "{width}\n{screen}");
            assert_eq!(
                state("claude", &screen),
                Some(ScreenState::Working),
                "{width}\n{screen}"
            );
        }
    }

    #[test]
    fn a_resting_claude_stays_idle_at_every_width() {
        for (width, above, below) in [
            (
                17,
                "✻ Baked for 2m\n  18s · done 2:28\n  PM\n   ✔ Update in…",
                "  ⏵⏵ bypass",
            ),
            (20, "✻ Baked for 2m 18s…", "  ⏵⏵ bypass"),
            (
                22,
                "✻ Churned for 2m 33s ·\n  done 2:28 PM\n   ✔ Update install…",
                "   ⎇ main  (+227,-1…\n  ⏵⏵ bypass      · …",
            ),
            (
                28,
                "✻ Waiting for 4 background\n  agents to finish\n   ✔ Update installed · R…",
                "  ⏵⏵ bypass permissions on\n\n  ⏺ main\n  ◯ general-purpose 1m 49s …",
            ),
            (
                39,
                "✻ Cogitated for 42s · done 6:33 PM",
                "  ⏵⏵ auto mode on · ← 2 agents",
            ),
            (
                53,
                "✻ Brewed for 1m 37s · done 6:15 PM\n※ recap: the parser waits…",
                "  ⏵⏵ bypass permissions on (shift+tab to cycle) · …",
            ),
            // The reply quotes the indicator, wrapped or indented.
            (
                30,
                "⏺ The hint says esc to\n  interrupt while it runs:\n\n  ✻ Doodling…",
                "  ⏵⏵ bypass permissions on",
            ),
            (
                30,
                "⏺ It drew ✻ Doodling… (2m\n  40s) and stopped.",
                "  ⏵⏵ bypass permissions on",
            ),
            (
                39,
                "⏺ Let me know what to do…",
                "  ⏵⏵ auto mode on · ← 2 agents",
            ),
            (39, "⏺ Waiting…", "  ⏵⏵ auto mode on · ← 2 agents"),
            // A message naming a time is not the turn's counter.
            (
                80,
                "⏺ Waiting for CI… (run 4512 · 12m elapsed)",
                "  ⏵⏵ auto mode on",
            ),
            (80, "⏺ Tests passed… (12 tests · 3s)", "  ⏵⏵ auto mode on"),
            (
                80,
                "⏺ All green… (running total 12 · 3s)",
                "  ⏵⏵ auto mode on",
            ),
            (
                80,
                "⏺ Next check is scheduled… (2h from now)",
                "  ⏵⏵ auto mode on",
            ),
            (
                80,
                "⏺ The footer ends in · esc to…",
                "  ⏸ manual mode on · ? for shortcuts",
            ),
        ] {
            let screen = claude(width, above, below);
            assert!(!live_turn(&screen), "{width}\n{screen}");
            assert_eq!(
                state("claude", &screen),
                Some(ScreenState::Idle),
                "{width}\n{screen}"
            );
        }
        // `●` may be a message's mark: with no `⏺` message in view to tell
        // them apart, and the footer's hint cut away, a bare `● Doodling…`
        // reads as idle even when it is the spinner. A known limit.
        let rule = "─".repeat(20);
        let screen = format!("● Waiting…\n\n{rule}\n❯ \n{rule}\n  ⏵⏵ bypass\n");
        assert!(!turn_running(&screen), "{screen}");
    }

    #[test]
    fn codex_is_working_at_every_width() {
        // Codex's cut and wrapped forms are inferred, not captured.
        for (width, above) in [
            (17, "• Working (3m 4…"),
            (20, "• Working (3m 42s •…"),
            (20, "◦ Working (3m 42s\n  • esc to\n  interrupt)"),
            (30, "• Working (3m 42s • esc to in…"),
            (30, "• Working (3m 42s • esc to\n  interrupt)"),
            (40, "• Reading the parser (3m 42s • esc to i…"),
            (60, "• Working (3m 42s • esc to interrupt)\n  └ cargo check"),
            (
                80,
                "• Working (1h 2m 3s • esc to interrupt) · 1 background term…",
            ),
        ] {
            let screen = codex(width, above);
            assert!(turn_running(&screen), "{width}\n{screen}");
            assert_eq!(
                state("codex", &screen),
                Some(ScreenState::Working),
                "{width}\n{screen}"
            );
        }
    }

    #[test]
    fn a_resting_codex_stays_idle_at_every_width() {
        for (width, above) in [
            (20, "• Finished.\n\n  Worked for 37s •\n  2:52 AM"),
            (
                30,
                "• It says Working (3s • esc to\n  interrupt) while it runs.",
            ),
            (40, "• All 12 tests pass (3s) and more…"),
            (
                40,
                "⚠ Heads up, you have less than 5% of\n  your weekly limit left.",
            ),
            (60, "• Working (as designed) in every pane…"),
            (80, "• Ran the tests (12 passed • 0 failed)"),
        ] {
            let screen = codex(width, above);
            assert!(!turn_running(&screen), "{width}\n{screen}");
            assert_eq!(
                state("codex", &screen),
                Some(ScreenState::Idle),
                "{width}\n{screen}"
            );
        }
    }
}
