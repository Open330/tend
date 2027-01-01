//! Waiting prompts on the real card, reader and plain report.
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;
use tend::adapters::claude_queue::QueuedPrompt;
use tend::AgentState;
use time::OffsetDateTime;

use super::tests::{agent, geo};
use super::{plain_lines, queued, render_cell, Detail, PeekCell, PeekCollaboration};

fn cell(waiting: &[&str]) -> PeekCell {
    let mut a = agent("%0", AgentState::Working);
    a.ai_title = Some("auth refactor".into());
    a.last_prompt = Some("fix the token check".into());
    a.last_response = Some("added a JWT expiry guard".into());
    PeekCell {
        collaboration: PeekCollaboration::default(),
        geo: geo("0", 0, 0, 60, 20, true),
        agent: Some(a),
        extra: 0,
        queued: waiting
            .iter()
            .map(|text| QueuedPrompt {
                text: (*text).into(),
                at: Some(OffsetDateTime::now_utc() - time::Duration::minutes(5)),
            })
            .collect(),
        last_prompt_at: None,
        capture: Vec::new(),
    }
}

fn rows(cell: &PeekCell, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| render_cell(f, cell, Rect::new(0, 0, width, height), false))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn row_of(rows: &[String], text: &str) -> usize {
    rows.iter()
        .position(|row| row.contains(text))
        .unwrap_or_else(|| panic!("no {text:?} in {rows:#?}"))
}

#[test]
fn a_card_counts_what_waits_and_shows_the_next_two_under_the_prompt() {
    let rows = rows(&cell(&["open a PR", "update the README", "third"]), 60, 20);
    let glyph = queued::glyph();
    assert!(rows[0].contains(&format!("{glyph}3")), "{rows:#?}");
    let prompt = row_of(&rows, "fix the token check");
    assert!(rows[prompt + 1].contains(&format!("{glyph} open a PR")));
    assert!(rows[prompt + 2].contains("+2 · update the README"));
    assert!(!rows.iter().any(|row| row.contains("third")));
}

#[test]
fn nothing_waiting_leaves_the_card_as_it_was() {
    let rows = rows(&cell(&[]), 60, 20);
    assert!(!rows.iter().any(|row| row.contains(queued::glyph())));
    assert!(!plain_lines(&[cell(&[])])[0].contains("Queued"));
}

#[test]
fn a_short_or_narrow_card_still_says_that_something_waits() {
    let mut waiting = cell(&["open a PR"]);
    waiting.agent.as_mut().unwrap().last_prompt = Some("fix the token check ".repeat(9));
    // Three body rows: summary, one row of the prompt, and what waits.
    let short = rows(&waiting, 60, 8);
    row_of(&short, "open a PR");
    let narrow = rows(&waiting, 16, 8);
    assert!(
        narrow[0].contains(&format!("%0 {}1", queued::glyph())),
        "{narrow:#?}"
    );
}

#[test]
fn the_reader_and_the_plain_report_list_every_prompt() {
    let waiting = cell(&["open a PR\nthen merge", "update the README", "third"]);
    let text = Detail::new(waiting.clone()).text();
    assert!(
        text.contains("Queued prompts\n1. (5m ago) open a PR\nthen merge\n2. (5m ago) update"),
        "{text}"
    );
    assert!(text.contains("3. (5m ago) third"), "{text}");
    let plain = &plain_lines(&[waiting])[0];
    assert!(
        plain.contains("\n  Queued prompts · 3\n    1. open a PR then merge\n"),
        "{plain}"
    );
}
