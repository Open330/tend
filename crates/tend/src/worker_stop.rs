//! Gracefully quit a worker agent, once, and only when it is plainly idle.
//!
//! This is the provider half of pruning a worker. The daemon calls it under
//! its own gate, after it has committed the stop and fenced the process; this
//! module only decides whether the screen is safe to type into, types the
//! provider's own quit command a single time, and watches for the process to
//! go away.
//!
//! It is deliberately unlike `account_swap`'s stop: no Ctrl-C to clear a
//! draft, no answering dialogs, no signals, no escalation. Anything it cannot
//! positively read as an idle, empty prompt is refused with nothing typed.

use crate::backend::PaneBackend;
use crate::event::AgentKind;
use std::time::{Duration, Instant};

/// How often the exit probe is asked while waiting.
const POLL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    /// The fenced process is positively gone.
    Exited,
    /// Nothing was typed: the prompt was not positively idle and empty, a
    /// dialog was open, or the provider has no verified quit command.
    Refused(String),
    /// The quit command was typed once and the process is still alive after
    /// the wait. Nothing further was tried.
    LeftRunning(String),
    /// The quit command may have been typed, and the outcome is unknown.
    Uncertain(String),
}

pub struct StopRequest<'a> {
    pub backend: &'a dyn PaneBackend,
    /// The pane's mux socket, for the send calls.
    pub socket: Option<&'a str>,
    pub pane: &'a str,
    pub kind: AgentKind,
    pub timeout: Duration,
    /// `Some(true)` the fenced process is gone, `Some(false)` alive, `None`
    /// cannot tell.
    pub exited: &'a (dyn Fn() -> Option<bool> + Sync),
}

/// What the input line of a provider's TUI shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Composer {
    /// A recognised, idle prompt with nothing typed into it.
    Empty,
    /// Something is typed: a human's draft, or a half-sent prompt.
    Draft,
    /// The screen is not a prompt this module recognises, a turn is running,
    /// or a dialog is open. Never treated as empty.
    Unknown(String),
}

/// The provider's own quit command, where it is verified.
fn quit_command(kind: AgentKind) -> Option<&'static str> {
    match kind {
        AgentKind::ClaudeCode => Some("/exit"),
        AgentKind::Codex => Some("/quit"),
        _ => None,
    }
}

/// Read the composer strictly. Unlike swap's draft reader, a screen that does
/// not parse is `Unknown`, never `Empty`.
fn read_composer(screen: &str, kind: AgentKind) -> Composer {
    if crate::agent_tui::turn_running(screen) {
        return Composer::Unknown("a turn is running".into());
    }
    if let Some(question) = crate::agent_tui::open_question(screen) {
        return Composer::Unknown(format!("a dialog is open: {question}"));
    }
    let lines: Vec<&str> = screen.lines().collect();
    match kind {
        AgentKind::ClaudeCode => {
            // The prompt sits between the last two horizontal rules, after `❯`.
            let rules: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| {
                    let line = line.trim();
                    line.chars().count() >= 5 && line.chars().all(|c| c == '─')
                })
                .map(|(i, _)| i)
                .collect();
            let [.., top, bottom] = rules[..] else {
                return Composer::Unknown("no Claude prompt box on screen".into());
            };
            let inside: Vec<&str> = lines[top + 1..bottom]
                .iter()
                .map(|line| line.trim())
                .filter(|line| !line.is_empty())
                .collect();
            match inside.as_slice() {
                [only]
                    if only.trim_start_matches('❯').trim().is_empty() && only.starts_with('❯') =>
                {
                    Composer::Empty
                }
                [first, ..] if first.starts_with('❯') => Composer::Draft,
                _ => Composer::Unknown("the Claude prompt box is not a plain input".into()),
            }
        }
        AgentKind::Codex => {
            let Some(line) = lines.iter().rev().find(|line| line.starts_with('›')) else {
                return Composer::Unknown("no Codex composer on screen".into());
            };
            let text = line.trim_start_matches('›').trim();
            if text.is_empty() || crate::agent_tui::CODEX_PLACEHOLDERS.contains(&text) {
                Composer::Empty
            } else {
                Composer::Draft
            }
        }
        _ => Composer::Unknown("no verified prompt reader for this provider".into()),
    }
}

/// A narrow Codex pane cuts its placeholder short (`› Ask Codex to`), which
/// no longer matches the full text. It is still the placeholder when the
/// composer's text is drawn dim — as Codex draws placeholders, never typed
/// input — *and* is the start of a known placeholder. Both must hold.
fn codex_placeholder_shown(raw: &str, kind: AgentKind) -> bool {
    if kind != AgentKind::Codex {
        return false;
    }
    let Some(line) = raw
        .lines()
        .rev()
        .find(|line| crate::screen::strip_ansi(line).starts_with('›'))
    else {
        return false;
    };
    // Every visible character after the glyph must be drawn dim. Codex 0.178
    // paints the composer row's own colours around the placeholder, so
    // colour changes are allowed; any other escape is not read.
    let mut dim = false;
    let mut glyph_seen = false;
    let mut shown = String::new();
    let mut chars = line.chars();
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
            if !apply_sgr(&params, &mut dim) {
                return false;
            }
        } else if !glyph_seen {
            glyph_seen = c == '›';
        } else {
            if !c.is_whitespace() && !dim {
                return false;
            }
            shown.push(c);
        }
    }
    let shown = shown.trim().trim_end_matches('…').trim_end();
    !shown.is_empty()
        && crate::agent_tui::CODEX_PLACEHOLDERS
            .iter()
            .any(|placeholder| placeholder.starts_with(shown))
}

/// Apply one SGR sequence's parameters to the dim (faint) attribute.
/// Extended colours (`38`/`48`/`58` with `5;n` or `2;r;g;b`) are skipped
/// whole, so a component equal to 2 is not read as dim. `false` for anything
/// not plainly a colour or an intensity change.
fn apply_sgr(params: &str, dim: &mut bool) -> bool {
    let mut params = params.split(';');
    while let Some(param) = params.next() {
        match param {
            "" | "0" | "22" => *dim = false,
            "2" => *dim = true,
            "1" | "39" | "49" => {}
            "38" | "48" | "58" => {
                let skip = match params.next() {
                    Some("5") => 1,
                    Some("2") => 3,
                    _ => return false,
                };
                for _ in 0..skip {
                    if params.next().is_none_or(|n| n.parse::<u8>().is_err()) {
                        return false;
                    }
                }
            }
            colour
                if colour.parse::<u8>().is_ok_and(|n| {
                    (30..=37).contains(&n)
                        || (40..=47).contains(&n)
                        || (90..=97).contains(&n)
                        || (100..=107).contains(&n)
                }) => {}
            _ => return false,
        }
    }
    true
}

/// Whether the raw capture `raw` (colour escapes kept) positively shows an
/// idle, empty prompt that nobody has typed into: no running turn, no open
/// dialog, Claude's prompt box holding only `❯`, or Codex's composer drawing
/// its dim placeholder (typed text, even text equal to a placeholder, is not
/// dim). Any other screen, and any other provider, is not empty.
#[must_use]
pub fn prompt_positively_empty(raw: &str, kind: AgentKind) -> bool {
    read_idle_prompt(raw, kind) == IdlePrompt::Empty
}

/// How [`read_idle_prompt`] read a pane's prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdlePrompt {
    /// Positively idle and empty ([`prompt_positively_empty`]).
    Empty,
    /// The composer holds typed text.
    Draft,
    /// Not read as empty or as a draft: a running turn, a dialog, an
    /// unrecognised screen, or another provider.
    Unreadable,
}

/// [`prompt_positively_empty`], telling a draft apart from a screen that
/// could not be read, for diagnostics. Only `Empty` permits typing.
#[must_use]
pub fn read_idle_prompt(raw: &str, kind: AgentKind) -> IdlePrompt {
    let screen = crate::screen::strip_ansi(raw);
    if !crate::agent_tui::agent_prompt_visible(&screen) {
        return IdlePrompt::Unreadable;
    }
    let empty_if = |empty: bool| {
        if empty {
            IdlePrompt::Empty
        } else {
            IdlePrompt::Unreadable
        }
    };
    match (read_composer(&screen, kind), kind) {
        (Composer::Empty, AgentKind::ClaudeCode) => empty_if(claude_box_unambiguous(&screen)),
        (Composer::Empty | Composer::Draft, AgentKind::Codex)
            if codex_placeholder_shown(raw, kind) =>
        {
            empty_if(codex_composer_at_bottom(&screen))
        }
        (Composer::Draft, AgentKind::ClaudeCode | AgentKind::Codex) => IdlePrompt::Draft,
        _ => IdlePrompt::Unreadable,
    }
}

/// Whether text a person typed is on screen in the prompt of the raw capture
/// `raw`. A placeholder or a suggested prompt is not: it is drawn dim, with at
/// most the character under the cursor inverted.
///
/// Read on its own, not from [`read_idle_prompt`]: that one proves a prompt
/// empty and gives up on anything it does not know, where text would be missed.
/// A capture without any styling (herdr's) cannot tell a suggestion from typed
/// text and shows no draft.
#[must_use]
pub fn draft_typed(raw: &str, kind: AgentKind) -> bool {
    if !raw.contains("\u{1b}[") {
        return false;
    }
    let screen = crate::screen::strip_ansi(raw);
    let lines: Vec<&str> = screen.lines().collect();
    let blank = |at: usize| lines[at].trim_matches(['›', '❯', ' ', '\u{a0}']).is_empty();
    let rows = match kind {
        AgentKind::ClaudeCode => {
            // The box's own edges start at the left; a draft's lines are
            // indented, so a rule in one is not an edge. The upper edge may
            // carry a label.
            let mut rules = (0..lines.len())
                .rev()
                .filter(|&at| lines[at].starts_with("─────"));
            let (Some(bottom), Some(top)) = (rules.next(), rules.next()) else {
                return false;
            };
            // `!` is the prompt's shell mode.
            let prompt = lines[top + 1..bottom]
                .iter()
                .map(|line| line.trim())
                .find(|line| !line.is_empty())
                .is_some_and(|line| line.starts_with(['❯', '!']));
            if !prompt {
                return false;
            }
            top + 1..bottom
        }
        AgentKind::Codex => {
            let Some(at) = lines.iter().rposition(|line| line.starts_with('›')) else {
                return false;
            };
            // A blank first line may start a draft that goes on right below.
            // The key hints can stand there too: a draft's lines have a gap
            // and the hints below them.
            let below = (at + 1..lines.len()).find(|&row| blank(row));
            let end = below.filter(|&end| {
                blank(at)
                    && (end..lines.len()).any(|row| !blank(row))
                    && !lines[at + 1..end]
                        .iter()
                        .any(|line| line.contains("? for shortcuts"))
            });
            at..end.unwrap_or(at + 1)
        }
        _ => return false,
    };
    typed_rows(raw)
        .get(rows)
        .is_some_and(|rows| rows.contains(&true))
}

/// For each line of `raw`, whether it shows typed text beside the prompt
/// glyphs: a character that is not dim, or one under the inverted cursor with
/// no dim text beside it. Attributes carry over from line to line, as tmux
/// writes them.
fn typed_rows(raw: &str) -> Vec<bool> {
    let (mut dim, mut inverse) = (false, false);
    raw.lines()
        .map(|line| {
            let (mut plain, mut under_cursor, mut faint) = (false, false, false);
            let mut chars = line.chars();
            while let Some(c) = chars.next() {
                if c != '\u{1b}' {
                    if !(c.is_whitespace() || c == '❯' || c == '›') {
                        match (dim, inverse) {
                            (true, _) => faint = true,
                            (false, true) => under_cursor = true,
                            (false, false) => plain = true,
                        }
                    }
                    continue;
                }
                match chars.next() {
                    Some('[') => {
                        let mut params = String::new();
                        let end = chars.by_ref().find(|&c| {
                            params.push(c);
                            ('@'..='~').contains(&c)
                        });
                        if end == Some('m') {
                            params.pop();
                            apply_emphasis(&params, &mut dim, &mut inverse);
                        }
                    }
                    Some(']') => {
                        chars.by_ref().find(|&c| c == '\u{7}');
                    }
                    _ => {}
                }
            }
            plain || under_cursor && !faint
        })
        .collect()
}

/// Apply one SGR sequence to the dim and inverse attributes, skipping the
/// components of extended colours: a 2 or 7 among them is not an attribute.
fn apply_emphasis(params: &str, dim: &mut bool, inverse: &mut bool) {
    let mut params = params.split(';');
    while let Some(param) = params.next() {
        match param {
            "" | "0" => (*dim, *inverse) = (false, false),
            "2" => *dim = true,
            "22" => *dim = false,
            "7" => *inverse = true,
            "27" => *inverse = false,
            "38" | "48" | "58" => {
                let skip = if params.next() == Some("2") { 3 } else { 1 };
                for _ in 0..skip {
                    params.next();
                }
            }
            _ => {}
        }
    }
}

/// Codex's composer is the live input surface only with nothing but its
/// key-hint and status lines below it.
fn codex_composer_at_bottom(screen: &str) -> bool {
    let lines: Vec<&str> = screen
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines
        .iter()
        .rposition(|line| line.starts_with('›'))
        .is_some_and(|at| lines.len() - at - 1 <= 3)
}

/// Claude's prompt box, read strictly: its own rules start at the left edge,
/// span the same width, and enclose exactly the `❯` line, with only the
/// status lines below. A draft's continuation lines are indented, so a rule
/// or `❯` typed into a multiline draft cannot pose as the box.
fn claude_box_unambiguous(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().map(str::trim_end).collect();
    let is_rule = |line: &str| line.chars().count() >= 5 && line.chars().all(|c| c == '─');
    let rules: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| is_rule(line))
        .map(|(i, _)| i)
        .collect();
    let [.., top, bottom] = rules[..] else {
        return false;
    };
    let below = lines[bottom + 1..]
        .iter()
        .filter(|line| !line.trim().is_empty())
        .count();
    bottom == top + 2
        && lines[top].chars().count() == lines[bottom].chars().count()
        && lines[top + 1]
            .strip_prefix('❯')
            .is_some_and(|rest| rest.trim().is_empty())
        // Nothing rule-like, even indented, sits in the box or just above it.
        && !lines[..top]
            .iter()
            .rev()
            .take(3)
            .any(|line| is_rule(line.trim()))
        && below <= 4
}

/// Quit the agent in `req.pane` if, and only if, its prompt is plainly idle
/// and empty. Blocking: it waits up to `req.timeout` for the exit.
pub fn graceful_stop(req: &StopRequest<'_>) -> StopOutcome {
    let Some(quit) = quit_command(req.kind) else {
        return StopOutcome::Refused(format!("no verified quit command for {:?}", req.kind));
    };
    match (req.exited)() {
        Some(true) => return StopOutcome::Exited,
        Some(false) => {}
        None => return StopOutcome::Refused("cannot observe the worker process".into()),
    }
    // Read the pane on its own server, as plain text: captures keep colour
    // escapes, and a coloured `›` or `❯` would hide an empty prompt.
    let Some(raw) = req.backend.capture_pane_on(req.socket, req.pane) else {
        return StopOutcome::Refused("could not read the pane".into());
    };
    let screen = crate::screen::strip_ansi(&raw);
    let composer = match read_composer(&screen, req.kind) {
        Composer::Draft if codex_placeholder_shown(&raw, req.kind) => Composer::Empty,
        composer => composer,
    };
    match composer {
        Composer::Empty => {}
        Composer::Draft => {
            return StopOutcome::Refused("something is typed into the prompt; left alone".into())
        }
        Composer::Unknown(why) => return StopOutcome::Refused(why),
    }
    // From here the quit may reach the agent; failures are uncertain, not
    // refusals, because part of it can already have been delivered.
    let typed = req.backend.send_prompt_text_on(req.socket, req.pane, quit);
    if !typed {
        return StopOutcome::Uncertain(format!("typing {quit} failed part-way or entirely"));
    }
    std::thread::sleep(crate::backend::prompt_submit_grace(req.pane));
    if !req.backend.send_text_on(req.socket, req.pane, "\r") {
        return StopOutcome::Uncertain(format!("{quit} was typed but Enter could not be sent"));
    }
    let deadline = Instant::now() + req.timeout;
    loop {
        match (req.exited)() {
            Some(true) => return StopOutcome::Exited,
            Some(false) if Instant::now() < deadline => std::thread::sleep(POLL),
            Some(false) => {
                return StopOutcome::LeftRunning(format!(
                    "{quit} was sent; the process is still running after {}s",
                    req.timeout.as_secs()
                ))
            }
            None => {
                return StopOutcome::Uncertain(format!(
                    "{quit} was sent; the process can no longer be observed"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::BackendCaps;
    use crate::backend::HostKind;
    use crate::tmux::PaneInfo;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[test]
    fn only_typed_text_is_a_draft() {
        let claude = |row: &str| {
            let rule = "─".repeat(20);
            format!("\u{1b}[39m⏺ Done.\n\n{rule}\n{row}\n{rule}\n  ⏵⏵ auto mode on\n")
        };
        let codex = |row: &str| format!("\u{1b}[39m• Done.\n\n{row}\n\n  ? for shortcuts\n");
        for typed in [
            "❯ half typed",
            "❯\u{a0}half typed\u{1b}[7m \u{1b}[0m",
            "\u{1b}[2m❯ \u{1b}[0mhalf typed",
            "\u{1b}[38;2;2;2;2m❯ half typed\u{1b}[39m",
            "❯ first line\n  second line",
            "❯ \n  second line",
            "❯ \u{1b}[7mx\u{1b}[0m",
            "❯ why does esc to interrupt appear?",
            "! ls",
            "❯ please fix\n  ────────────────────\n  ❯",
            "❯ please fix\n  ────────────────────\n  and this",
        ] {
            assert!(
                draft_typed(&claude(typed), AgentKind::ClaudeCode),
                "{typed:?}"
            );
        }
        for not_typed in [
            "❯ ",
            "❯ \u{1b}[7m \u{1b}[0m",
            "❯ \u{1b}[2mrun the tests\u{1b}[0m",
            "❯ \u{1b}[7mr\u{1b}[27m\u{1b}[2mun the tests\u{1b}[22m",
            "❯ \u{1b}[0;7mr\u{1b}[0;2mun the tests\u{1b}[0m",
        ] {
            assert!(
                !draft_typed(&claude(not_typed), AgentKind::ClaudeCode),
                "{not_typed:?}"
            );
        }
        assert!(draft_typed(&codex("› half typed"), AgentKind::Codex));
        assert!(!draft_typed(
            &codex("› \u{1b}[2mSome new hint\u{1b}[0m"),
            AgentKind::Codex
        ));
        for typed in ["› Write tests", "› \n  second line"] {
            assert!(draft_typed(&codex(typed), AgentKind::Codex), "{typed:?}");
        }
        for not_typed in ["› ", "› \u{1b}[2mWrite tests\u{1b}[0m"] {
            assert!(
                !draft_typed(&codex(not_typed), AgentKind::Codex),
                "{not_typed:?}"
            );
        }
        // The key hints may follow without a gap.
        for more in ["", "\n\n  3 warnings\n"] {
            let screen = format!("\u{1b}[39m› \n  ? for shortcuts{more}");
            assert!(!draft_typed(&screen, AgentKind::Codex), "{more:?}");
        }
        // Without styling, a suggestion looks like typed text.
        let unstyled = crate::screen::strip_ansi(&claude("❯ run the tests"));
        assert!(!draft_typed(&unstyled, AgentKind::ClaudeCode));
        let labelled = claude("❯ half typed").replacen("─\n❯", " my-session ──\n❯", 1);
        assert!(draft_typed(&labelled, AgentKind::ClaudeCode));
        // A custom status line hides every known prompt mark.
        let custom = claude("❯ half typed").replace("⏵⏵ auto mode on", "~/repo · 42%");
        assert!(draft_typed(&custom, AgentKind::ClaudeCode));
        assert!(!draft_typed("\u{1b}[39m$ ls\n", AgentKind::ClaudeCode));
    }

    struct FakePane {
        screen: Option<String>,
        typed: Mutex<Vec<String>>,
        fail_send: bool,
        /// When set, the screen is only readable on this server; reading the
        /// process-default server sees nothing.
        only_on: Option<&'static str>,
    }

    impl FakePane {
        fn showing(screen: &str) -> Self {
            Self {
                screen: Some(screen.into()),
                typed: Mutex::new(Vec::new()),
                fail_send: false,
                only_on: None,
            }
        }
        fn typed(&self) -> Vec<String> {
            self.typed.lock().unwrap().clone()
        }
    }

    impl PaneBackend for FakePane {
        fn kind(&self) -> HostKind {
            HostKind::Tmux
        }
        fn list_panes(&self) -> Vec<PaneInfo> {
            Vec::new()
        }
        fn resolve_pane(&self, _pane_id: &str) -> Option<PaneInfo> {
            None
        }
        fn capture_pane(&self, _pane_id: &str) -> Option<String> {
            if self.only_on.is_some() {
                return None;
            }
            self.screen.clone()
        }
        fn capture_pane_on(&self, socket: Option<&str>, pane_id: &str) -> Option<String> {
            match self.only_on {
                Some(only) => (socket == Some(only))
                    .then(|| self.screen.clone())
                    .flatten(),
                None => self.capture_pane(pane_id),
            }
        }
        fn pane_pid_map(&self) -> HashMap<u32, String> {
            HashMap::new()
        }
        fn current_pane(&self) -> Option<String> {
            None
        }
        fn focus_pane(&self, _pane_id: &str) -> bool {
            true
        }
        fn caps(&self) -> BackendCaps {
            BackendCaps::default()
        }
        fn send_text_on(&self, _socket: Option<&str>, _pane_id: &str, text: &str) -> bool {
            if self.fail_send {
                return false;
            }
            self.typed.lock().unwrap().push(text.into());
            true
        }
        fn send_prompt_text_on(&self, socket: Option<&str>, pane_id: &str, text: &str) -> bool {
            self.send_text_on(socket, pane_id, text)
        }
    }

    #[test]
    fn a_prompt_is_positively_empty_only_when_unambiguous() {
        let claude = "done\n────────────────────\n❯ \n────────────────────\n? for shortcuts\n";
        assert!(prompt_positively_empty(claude, AgentKind::ClaudeCode));
        // A multiline draft holding a rule and a lone `❯` (continuation lines
        // are indented) must not pose as an empty box.
        let posing = "────────────────────\n❯ please fix\n  ──────────\n  ❯\n────────────────────\n? for shortcuts\n";
        assert!(!prompt_positively_empty(posing, AgentKind::ClaudeCode));
        let unindented = "────────────────────\n❯ please fix\n────────────────────\n❯\n────────────────────\n? for shortcuts\n";
        assert!(!prompt_positively_empty(unindented, AgentKind::ClaudeCode));
        let draft = "────────────────────\n❯ half typed\n────────────────────\n? for shortcuts\n";
        assert!(!prompt_positively_empty(draft, AgentKind::ClaudeCode));
        let glyphs = "────────────────────\n❯❯ \n────────────────────\n? for shortcuts\n";
        assert!(!prompt_positively_empty(glyphs, AgentKind::ClaudeCode));
        let codex_dim = "› \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n";
        assert!(prompt_positively_empty(codex_dim, AgentKind::Codex));
        assert!(!prompt_positively_empty(
            "› Write tests\n",
            AgentKind::Codex
        ));
        assert!(!prompt_positively_empty(claude, AgentKind::Copilot));
        // An old prompt with something else's input below it is not live.
        let shell_below = format!("{codex_dim}  ⏎ send\nexited\n$ \n$ partially typed\n");
        assert!(!prompt_positively_empty(&shell_below, AgentKind::Codex));
    }

    const CLAUDE_IDLE: &str =
        "✻ Done\n\n────────────────────────\n❯ \n────────────────────────\n  ? for shortcuts\n";
    const CLAUDE_DRAFT: &str =
        "────────────────────────\n❯ please also fix\n────────────────────────\n";
    const CODEX_IDLE: &str = "• Done.\n\n› Ask Codex to do anything\n\n  gpt · ~/repo\n";
    const CODEX_DRAFT: &str = "• Done.\n\n› half a thought\n";
    /// What a live Codex pane captures as: the prompt glyph and placeholder
    /// are coloured.
    /// A narrow pane: the placeholder is cut short, but still drawn dim.
    const CODEX_IDLE_NARROW: &str =
        "• Done.\n\n\u{1b}[1m›\u{1b}[0m \u{1b}[2mAsk Codex to\u{1b}[0m\n\n  gpt\n";
    /// The same words typed, not dim: a draft.
    const CODEX_TYPED_PREFIX: &str = "• Done.\n\n\u{1b}[1m›\u{1b}[0m Ask Codex to\n";
    /// Dim, but not the start of any placeholder.
    const CODEX_DIM_OTHER: &str = "• Done.\n\n\u{1b}[1m›\u{1b}[0m \u{1b}[2mdeploy prod\u{1b}[0m\n";
    const CODEX_IDLE_COLOURED: &str = "• Done.\n\n\u{1b}[1m›\u{1b}[0m \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n\n  gpt · ~/repo\n";
    /// Codex 0.178 as `capture-pane -e` returns it: the composer row carries
    /// its own foreground and background colour before the dim placeholder
    /// and again after the reset, and the footer shows a warnings count.
    pub(crate) const CODEX_178_IDLE: &str = "• Done.\n\n\
        \u{1b}[38;2;238;255;255m\u{1b}[48;2;59;59;59m\n\
        \u{1b}[1m›\u{1b}[0m\u{1b}[38;2;238;255;255m\u{1b}[48;2;59;59;59m \u{1b}[2mAsk Codex to do anything\u{1b}[0m\u{1b}[38;2;238;255;255m\u{1b}[48;2;59;59;59m\n\
        \n\
        \u{1b}[39m\u{1b}[49m  \u{1b}[38;2;246;226;183mgpt medium\u{1b}[38;2;156;166;166m · \u{1b}[38;2;171;223;167m~\u{1b}[39m\n\
        \u{20} \u{1b}[1m\u{1b}[38;2;238;255;255m←\u{1b}[0m\u{1b}[38;2;156;166;166m for agents · \u{1b}[1m\u{1b}[38;2;238;255;255m?\u{1b}[0m\u{1b}[38;2;156;166;166m for shortcuts\u{1b}[39m        \u{1b}[38;2;156;166;166m⚠ \u{1b}[38;2;196;167;103m3 warnings\u{1b}[38;2;156;166;166m · \u{1b}[1m\u{1b}[38;2;238;255;255mf2\u{1b}[0m\u{1b}[38;2;156;166;166m to view\u{1b}[39m\n";
    /// The same composer with text typed into it: coloured, never dim.
    pub(crate) const CODEX_178_DRAFT: &str = "• Done.\n\n\
        \u{1b}[1m›\u{1b}[0m\u{1b}[38;2;238;255;255m\u{1b}[48;2;59;59;59m half a thought\u{1b}[0m\u{1b}[38;2;238;255;255m\u{1b}[48;2;59;59;59m\n\
        \n\
        \u{20} \u{1b}[38;2;156;166;166m? for shortcuts\u{1b}[39m\n";

    /// The reported miss: a Codex 0.178 primary sat idle at its empty
    /// composer, but the row's own colours ahead of the dim placeholder read
    /// as "not provably empty", so its one pointer was never typed.
    #[test]
    fn a_codex_178_composer_reads_empty_and_its_draft_does_not() {
        assert!(prompt_positively_empty(CODEX_178_IDLE, AgentKind::Codex));
        assert!(!prompt_positively_empty(CODEX_178_DRAFT, AgentKind::Codex));
        // Typed text after the dim placeholder, or dim text that is not a
        // placeholder, is still not empty.
        let mixed = CODEX_178_IDLE.replace(
            "do anything\u{1b}[0m",
            "do anything\u{1b}[0m\u{1b}[38;2;238;255;255m typed",
        );
        assert!(!prompt_positively_empty(&mixed, AgentKind::Codex));
        let other = CODEX_178_IDLE.replace("Ask Codex to do anything", "deploy prod");
        assert!(!prompt_positively_empty(&other, AgentKind::Codex));
        // Typed placeholder words are a draft whatever their colour: a
        // colour index or RGB component equal to 2, 2 inside a combined
        // sequence, dim reset by 22, or an escape that is not SGR.
        let typed = CODEX_178_DRAFT.replace(" half a thought", " Ask Codex to");
        assert!(!prompt_positively_empty(&typed, AgentKind::Codex));
        let styled = |style: &str| {
            CODEX_178_DRAFT.replace(
                "\u{1b}[48;2;59;59;59m half a thought",
                &format!("{style} Ask Codex to"),
            )
        };
        for style in [
            "\u{1b}[38;5;2m",
            "\u{1b}[38;2;2;2;2m",
            "\u{1b}[48;2;2;59;2m",
            "\u{1b}[1;38;5;2m",
            "\u{1b}[2;22m",
            "\u{1b}[2m\u{1b}[22m",
            "\u{1b}[2m\u{1b}[0m",
            "\u{1b}[2m\u{1b}[K",
            "\u{1b}[2:1m",
        ] {
            let screen = styled(style);
            assert!(screen.contains("Ask Codex to"), "{style:?}");
            assert!(
                !prompt_positively_empty(&screen, AgentKind::Codex),
                "{style:?}"
            );
        }
        // The same words drawn dim are the placeholder.
        assert!(prompt_positively_empty(
            &styled("\u{1b}[2m"),
            AgentKind::Codex
        ));
        assert!(prompt_positively_empty(
            &styled("\u{1b}[38;5;2;2m"),
            AgentKind::Codex
        ));
    }

    fn stop(
        pane: &FakePane,
        kind: AgentKind,
        exited: &(dyn Fn() -> Option<bool> + Sync),
    ) -> StopOutcome {
        graceful_stop(&StopRequest {
            backend: pane,
            socket: None,
            pane: "%1",
            kind,
            timeout: Duration::from_millis(300),
            exited,
        })
    }

    #[test]
    fn an_idle_empty_prompt_gets_the_providers_quit_once() {
        for (screen, kind, quit) in [
            (CLAUDE_IDLE, AgentKind::ClaudeCode, "/exit"),
            (CODEX_IDLE, AgentKind::Codex, "/quit"),
            (CODEX_IDLE_COLOURED, AgentKind::Codex, "/quit"),
            (CODEX_IDLE_NARROW, AgentKind::Codex, "/quit"),
        ] {
            let pane = FakePane::showing(screen);
            let probes = AtomicUsize::new(0);
            // Alive at the check, gone once the quit lands.
            let exited = || Some(probes.fetch_add(1, Ordering::SeqCst) > 0);
            assert_eq!(stop(&pane, kind, &exited), StopOutcome::Exited);
            assert_eq!(pane.typed(), [quit, "\r"]);
        }
    }

    #[test]
    fn the_pane_is_read_on_the_workers_own_server() {
        let mut pane = FakePane::showing(CODEX_IDLE);
        pane.only_on = Some("/tmp/rmux-b/default");
        let probes = AtomicUsize::new(0);
        let exited = || Some(probes.fetch_add(1, Ordering::SeqCst) > 0);
        let outcome = graceful_stop(&StopRequest {
            backend: &pane,
            socket: Some("/tmp/rmux-b/default"),
            pane: "%1",
            kind: AgentKind::Codex,
            timeout: Duration::from_millis(300),
            exited: &exited,
        });
        assert_eq!(outcome, StopOutcome::Exited);
    }

    #[test]
    fn a_draft_a_running_turn_a_dialog_or_an_unknown_screen_is_refused_untouched() {
        let alive = || Some(false);
        for (screen, kind) in [
            (CLAUDE_DRAFT, AgentKind::ClaudeCode),
            (CODEX_DRAFT, AgentKind::Codex),
            (CODEX_TYPED_PREFIX, AgentKind::Codex),
            (CODEX_DIM_OTHER, AgentKind::Codex),
            // A dim placeholder only overrides a draft reading, never a turn
            // in progress.
            (
                "• Working (3s • esc to interrupt)\n\n\u{1b}[1m›\u{1b}[0m \u{1b}[2mAsk Codex to\u{1b}[0m\n",
                AgentKind::Codex,
            ),
            (
                "✻ Thinking… (12s · esc to interrupt)\n",
                AgentKind::ClaudeCode,
            ),
            ("Some output with no prompt box\n", AgentKind::ClaudeCode),
            ("plain shell $ \n", AgentKind::Codex),
        ] {
            let pane = FakePane::showing(screen);
            assert!(
                matches!(stop(&pane, kind, &alive), StopOutcome::Refused(_)),
                "{screen:?}"
            );
            assert!(pane.typed().is_empty(), "typed into {screen:?}");
        }
        let unknown = FakePane::showing(CLAUDE_IDLE);
        assert!(matches!(
            stop(&unknown, AgentKind::Opencode, &alive),
            StopOutcome::Refused(_)
        ));
        let blind = FakePane::showing(CLAUDE_IDLE);
        assert!(matches!(
            stop(&blind, AgentKind::ClaudeCode, &|| None),
            StopOutcome::Refused(_)
        ));
        assert!(unknown.typed().is_empty() && blind.typed().is_empty());
    }

    #[test]
    fn a_quit_that_does_not_end_the_process_is_left_running_without_escalation() {
        let pane = FakePane::showing(CODEX_IDLE);
        let outcome = stop(&pane, AgentKind::Codex, &|| Some(false));
        assert!(
            matches!(outcome, StopOutcome::LeftRunning(_)),
            "{outcome:?}"
        );
        // One quit, one Enter, nothing else: no Ctrl-C, no retry.
        assert_eq!(pane.typed(), ["/quit", "\r"]);
    }

    #[test]
    fn losing_sight_of_the_process_or_the_send_is_uncertain() {
        let pane = FakePane::showing(CLAUDE_IDLE);
        let probes = AtomicUsize::new(0);
        let vanishes = || (probes.fetch_add(1, Ordering::SeqCst) == 0).then_some(false);
        assert!(matches!(
            stop(&pane, AgentKind::ClaudeCode, &vanishes),
            StopOutcome::Uncertain(_)
        ));
        let mut broken = FakePane::showing(CLAUDE_IDLE);
        broken.fail_send = true;
        assert!(matches!(
            stop(&broken, AgentKind::ClaudeCode, &|| Some(false)),
            StopOutcome::Uncertain(_)
        ));
    }
}
