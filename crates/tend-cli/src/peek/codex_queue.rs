//! Prompts waiting in Codex, read from the list it draws above its input.
//!
//! Codex keeps the queue in memory only, so its screen is the one place that
//! shows it. It prints up to three sections in the order it will send them,
//! and at most three rows of each message (`pending_input_preview.rs` in
//! openai/codex).

use tend::adapters::claude_queue::QueuedPrompt;

const HEADINGS: [&str; 2] = ["• Messages to be submitted", "• Queued follow-up inputs"];
const ITEM: &str = "  ↳ ";
const MORE: &str = "    ";
const HINT: &str = " edit last queued message";

/// The messages on `screen`, in the order Codex will send them.
pub(super) fn waiting(screen: &str) -> Vec<QueuedPrompt> {
    let mut prompts: Vec<QueuedPrompt> = Vec::new();
    // Under a heading, and whether its first message was reached.
    let mut section = false;
    let mut item = false;
    for line in screen.lines().map(str::trim_end) {
        if HEADINGS.iter().any(|heading| line.starts_with(heading)) {
            (section, item) = (true, false);
        } else if !section || line.is_empty() {
            // A message may hold an empty row; what follows decides.
        } else if let Some(text) = line.strip_prefix(ITEM) {
            item = true;
            prompts.push(QueuedPrompt {
                text: text.trim().to_owned(),
                at: None,
            });
        } else if line.ends_with(HINT) {
            section = false;
        } else if let Some(text) = line.strip_prefix(MORE).filter(|_| item) {
            if let Some(prompt) = prompts.last_mut() {
                prompt.text.push(' ');
                prompt.text.push_str(text.trim());
            }
        } else if item || !line.starts_with("  ") {
            section = false;
        }
        // Otherwise the heading goes on: "  (press esc to interrupt …)".
    }
    prompts
}

#[cfg(test)]
mod tests {
    use super::waiting;

    fn texts(screen: &str) -> Vec<String> {
        waiting(screen).into_iter().map(|p| p.text).collect()
    }

    #[test]
    fn every_section_is_read_in_sending_order() {
        let screen = "\
• Ran cargo test
  └ ok

• Messages to be submitted after next tool call
  (press esc to interrupt and send immediately)
  ↳ First line
    Second line

    Fourth line
    …

• Messages to be submitted at end of turn
  ↳ then this

• Queued follow-up inputs
  ↳ Hello, world!
  ↳ open a PR
    ⇧← edit last queued message

› Ask Codex to do anything

  ? for shortcuts
";
        assert_eq!(
            texts(screen),
            [
                "First line Second line Fourth line …",
                "then this",
                "Hello, world!",
                "open a PR"
            ]
        );
    }

    #[test]
    fn a_screen_without_the_list_has_nothing_waiting() {
        for screen in [
            "",
            "• Explored\n  ↳ not a queue\n\n› Ask Codex\n",
            "• I wrote about Queued follow-up inputs\n  ↳ text\n",
            "• Queued follow-up inputs\n\n› Ask Codex\n  ↳ typed in the input\n",
        ] {
            assert!(texts(screen).is_empty(), "{screen}");
        }
    }
}
