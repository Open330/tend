//! The prompts a Claude Code session has accepted but not started on.
//!
//! What is typed while Claude works waits in its queue, and the transcript
//! records every change to it:
//!
//! ```json
//! {"type":"queue-operation","operation":"enqueue","content":"…","timestamp":"…"}
//! {"type":"queue-operation","operation":"remove","content":"…","reason":"absorbed_mid_turn"}
//! {"type":"queue-operation","operation":"dequeue"}
//! ```
//!
//! A `dequeue` does not say what it took, and it is not the oldest entry:
//! Claude takes what a person typed ahead of its own task notifications. The
//! `user` record that follows holds the text, so that is what settles it.
//!
//! A session that was killed leaves entries nobody will take. A person's
//! prompt that never was in the queue can only be typed at an empty one, so
//! it drops whatever is left.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// How much of an existing transcript the first read covers. Measured over
/// 197 typed prompts, the longest wait spanned 0.5 MB of transcript.
const FIRST_READ_BYTES: u64 = 4 * 1024 * 1024;

/// A prompt waiting its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPrompt {
    pub text: String,
    /// When it was queued.
    pub at: Option<OffsetDateTime>,
}

/// The queue as the transcript lines read so far leave it.
#[derive(Debug, Default)]
struct Queue {
    /// Oldest first, Claude's own notifications included: they decide what
    /// a `dequeue` can have taken.
    entries: Vec<QueuedPrompt>,
    /// `dequeue`s whose `user` record has not been read yet.
    owed: usize,
}

impl Queue {
    fn line(&mut self, line: &str) {
        // Most of a transcript is neither, and tool output can be large.
        let queue_record = line.contains("\"queue-operation\"");
        if !queue_record && (self.entries.is_empty() || !line.contains("\"user\"")) {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match record["type"].as_str() {
            Some("queue-operation") => self.operation(&record),
            Some("user") if record["isSidechain"] != true => self.delivered(&record),
            _ => {}
        }
    }

    fn operation(&mut self, record: &Value) {
        let text = text_of(&record["content"]);
        let text = text.trim();
        match record["operation"].as_str() {
            Some("enqueue") => self.entries.push(QueuedPrompt {
                text: text.to_owned(),
                at: record["timestamp"]
                    .as_str()
                    .and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok()),
            }),
            Some("remove") => {
                if let Some(index) = self.entries.iter().position(|entry| entry.text == text) {
                    self.entries.remove(index);
                }
            }
            Some("dequeue") if self.entries.len() > 1 => self.owed += 1,
            Some("dequeue" | "popAll") => self.clear(),
            _ => {}
        }
    }

    /// A message reached the conversation.
    fn delivered(&mut self, record: &Value) {
        let text = text_of(&record["message"]["content"]);
        let text = text.trim();
        // No text is a tool result.
        if text.is_empty() || text.starts_with("[Request interrupted") {
            return;
        }
        let before = self.entries.len();
        if let Some(index) = self.entries.iter().position(|entry| entry.text == text) {
            self.entries.remove(index);
        } else {
            // Several can arrive as one message, in order, each on lines of
            // its own. Lines one entry accounts for are not another's.
            let lines = format!("\n{text}\n");
            let mut rest = lines.as_str();
            self.entries.retain(|entry| {
                let found = rest.find(&format!("\n{}\n", entry.text));
                match found {
                    Some(at) if !entry.text.is_empty() => {
                        // Keep the line break the next one starts with.
                        rest = &rest[at + entry.text.len() + 1..];
                        false
                    }
                    _ => true,
                }
            });
        }
        if self.entries.len() == before {
            // Claude puts words of its own around another session's message.
            if let Some(index) = self
                .entries
                .iter()
                .position(|entry| is_machine_text(&entry.text) && text.contains(&entry.text))
            {
                self.entries.remove(index);
            }
        }
        let settled = before - self.entries.len();
        if settled > 0 {
            self.owed = self.owed.saturating_sub(settled);
        } else if record["isMeta"] == true || record["isCompactSummary"] == true {
            // Written by Claude around a message, not one from the queue.
        } else if self.owed > 0 {
            // Taken from the queue but worded differently, as an expanded
            // paste is: the oldest of its sort.
            self.owed -= 1;
            let machine = is_machine_text(text);
            if let Some(index) = self
                .entries
                .iter()
                .position(|entry| is_machine_text(&entry.text) == machine)
            {
                self.entries.remove(index);
            }
        } else if !is_machine_text(text) {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.owed = 0;
    }
}

/// Text of a message body: a string, or its text blocks.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Queued by Claude Code or delivered by tend, rather than asked of the
/// agent at its prompt. Tend's own requests have their place in the links.
fn is_machine_text(text: &str) -> bool {
    const PREFIXES: [&str; 7] = [
        "<task-notification",
        "<cross-session-message",
        "<agent-message",
        "<system-",
        "[tend:",
        "[Cross-session idle notice]",
        "Background agent \"",
    ];
    PREFIXES.iter().any(|prefix| text.starts_with(prefix))
        || text
            .split_once(" background agents were stopped by the user")
            .is_some_and(|(count, _)| count.parse::<u32>().is_ok())
}

/// Follows one transcript, reading only what was added since last time.
#[derive(Debug)]
pub struct QueueFollower {
    path: PathBuf,
    /// Start of the first line not read yet; `None` before the first read.
    offset: Option<u64>,
    queue: Queue,
}

impl QueueFollower {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: None,
            queue: Queue::default(),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read on and return the prompts waiting now, oldest first. A file that
    /// cannot be read has none.
    pub fn refresh(&mut self) -> Vec<QueuedPrompt> {
        if self.read_on().is_err() {
            self.offset = None;
            self.queue.clear();
        }
        self.queue
            .entries
            .iter()
            .filter(|entry| !entry.text.is_empty() && !is_machine_text(&entry.text))
            .cloned()
            .collect()
    }

    fn read_on(&mut self) -> std::io::Result<()> {
        let mut file = File::open(&self.path)?;
        let len = file.metadata()?.len();
        let (start, mut partial) = match self.offset {
            Some(offset) if offset <= len => (offset, false),
            // First read, or a replaced file.
            _ => {
                self.queue.clear();
                let start = len.saturating_sub(FIRST_READ_BYTES);
                (start, start > 0)
            }
        };
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(len - start).read_to_end(&mut bytes)?;
        let mut read = 0;
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            // The last line may still be being written.
            if !line.ends_with(b"\n") {
                break;
            }
            read += line.len();
            if !std::mem::take(&mut partial) {
                self.queue.line(&String::from_utf8_lossy(line));
            }
        }
        self.offset = Some(start + read as u64);
        Ok(())
    }
}

/// The transcript of `session_id` under `roots`
/// (`<config dir>/projects/<dir>/<id>.jsonl`). Moving a session to another
/// account copies it, so the one written last is the live one.
#[must_use]
pub fn find_transcript(session_id: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    uuid::Uuid::parse_str(session_id).ok()?;
    let name = format!("{session_id}.jsonl");
    roots
        .iter()
        .filter_map(|root| std::fs::read_dir(root.join("projects")).ok())
        .flat_map(Iterator::flatten)
        .filter_map(|project| {
            let path = project.path().join(&name);
            let written = regular_file_written(&path)?;
            Some((written, path))
        })
        .max()
        .map(|(_, path)| path)
}

fn regular_file_written(path: &Path) -> Option<std::time::SystemTime> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file().then(|| meta.modified().ok())?
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    const NOTE: &str = "<task-notification>\n<task-id>a</task-id>\n</task-notification>";

    fn enqueue(text: &str) -> Value {
        json!({"type":"queue-operation","operation":"enqueue","content":text,
               "timestamp":"2027-01-01T12:00:00.000Z"})
    }
    fn dequeue() -> Value {
        json!({"type":"queue-operation","operation":"dequeue"})
    }
    fn remove(text: &str) -> Value {
        json!({"type":"queue-operation","operation":"remove","content":text,
               "reason":"absorbed_mid_turn"})
    }
    fn user(text: &str) -> Value {
        json!({"type":"user","message":{"role":"user","content":text}})
    }
    fn tool_result() -> Value {
        json!({"type":"user","message":{"role":"user","content":[
            {"type":"tool_result","content":"one"}]}})
    }

    fn append(path: &Path, records: &[Value]) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for record in records {
            writeln!(file, "{record}").unwrap();
        }
    }

    fn waiting(records: &[Value]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        append(&path, records);
        texts(&QueueFollower::new(path).refresh())
    }

    fn texts(prompts: &[QueuedPrompt]) -> Vec<String> {
        prompts.iter().map(|prompt| prompt.text.clone()).collect()
    }

    #[test]
    fn typed_prompts_wait_in_order_and_claudes_own_entries_are_left_out() {
        let waiting = waiting(&[
            enqueue("one"),
            enqueue(NOTE),
            enqueue("[tend:req_1] New Review request"),
            enqueue("3 background agents were stopped by the user: \"a\""),
            tool_result(),
            enqueue("two"),
        ]);
        assert_eq!(waiting, ["one", "two"]);
    }

    #[test]
    fn a_removed_prompt_no_longer_waits() {
        assert_eq!(
            waiting(&[enqueue("one"), enqueue("two"), remove("one")]),
            ["two"]
        );
    }

    #[test]
    fn a_dequeue_takes_what_the_next_message_says_not_the_oldest() {
        let waiting = waiting(&[
            enqueue(NOTE),
            enqueue("one"),
            enqueue("two"),
            dequeue(),
            tool_result(),
            user("one"),
        ]);
        assert_eq!(waiting, ["two"]);
    }

    #[test]
    fn prompts_taken_together_settle_after_an_interrupt() {
        let records = [
            enqueue(NOTE),
            enqueue("one"),
            enqueue("two"),
            dequeue(),
            dequeue(),
            user("[Request interrupted by user for tool use]"),
            user("one"),
            user("two"),
        ];
        assert!(waiting(&records).is_empty());
        // The same two as one message.
        assert!(waiting(&[
            enqueue("one"),
            enqueue("two"),
            enqueue(NOTE),
            dequeue(),
            user("one\ntwo"),
        ])
        .is_empty());
    }

    #[test]
    fn a_reworded_delivery_settles_the_oldest_typed_prompt() {
        let records = [
            enqueue(NOTE),
            enqueue("[Pasted text #1]"),
            enqueue("next"),
            dequeue(),
            user("the pasted text in full"),
        ];
        assert_eq!(waiting(&records), ["next"]);
    }

    #[test]
    fn another_sessions_message_settles_under_claudes_heading() {
        let message = "<cross-session-message from=\"a\">hi</cross-session-message>";
        let mut delivered = user(&format!("Another Claude session sent a message: {message}"));
        delivered["isMeta"] = json!(true);
        let records = [
            enqueue(message),
            enqueue("[Pasted text #1]"),
            enqueue("next"),
            dequeue(),
            delivered,
            // Nothing is owed any more, so this was typed at an empty queue.
            user("hello"),
        ];
        assert!(waiting(&records).is_empty());
    }

    #[test]
    fn lines_of_one_delivered_prompt_do_not_settle_another() {
        let records = [
            enqueue("review\nchanges"),
            enqueue("test"),
            enqueue("changes"),
            dequeue(),
            user("review\nchanges\ntest"),
        ];
        assert_eq!(waiting(&records), ["changes"]);
        // A tend request and a typed prompt as one message settle both.
        let request = "[tend:req_1] New Review request";
        let records = [
            enqueue(request),
            enqueue("run tests"),
            dequeue(),
            user(&format!("{request}\nrun tests")),
        ];
        assert!(waiting(&records).is_empty());
    }

    #[test]
    fn a_short_prompt_is_not_settled_by_a_longer_one_that_contains_it() {
        assert_eq!(
            waiting(&[
                enqueue("go"),
                enqueue("go on"),
                enqueue(NOTE),
                dequeue(),
                user("go on"),
            ]),
            ["go"]
        );
    }

    #[test]
    fn the_only_entry_is_what_a_dequeue_took() {
        // An expanded paste reads differently once delivered.
        assert!(waiting(&[enqueue("[Pasted text #1]"), dequeue()]).is_empty());
    }

    #[test]
    fn a_prompt_typed_at_an_empty_queue_drops_a_killed_sessions_leftovers() {
        assert!(waiting(&[enqueue("lost"), enqueue("also lost"), user("hello")]).is_empty());
        // Claude's own message says nothing about the queue.
        assert_eq!(waiting(&[enqueue("kept"), user(NOTE)]), ["kept"]);
    }

    #[test]
    fn follows_appended_lines_a_half_written_one_and_a_replaced_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        append(&path, &[enqueue("one")]);
        let mut follower = QueueFollower::new(path.clone());
        let first = follower.refresh();
        assert_eq!(texts(&first), ["one"]);
        assert!(first[0].at.is_some());

        let line = format!("{}\n", enqueue("둘"));
        let (head, tail) = line.as_bytes().split_at(line.find('둘').unwrap() + 1);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(head).unwrap();
        assert_eq!(texts(&follower.refresh()), ["one"]);
        file.write_all(tail).unwrap();
        assert_eq!(texts(&follower.refresh()), ["one", "둘"]);

        std::fs::write(&path, "{}\n").unwrap();
        assert!(follower.refresh().is_empty());
        std::fs::remove_file(&path).unwrap();
        assert!(follower.refresh().is_empty());
    }

    #[test]
    fn a_long_transcript_is_read_from_its_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let filler = json!({"type":"assistant","text":"x".repeat(1024 * 1024)});
        append(&path, &[enqueue("too old")]);
        let filler = vec![filler; 5];
        append(&path, &filler);
        append(&path, &[enqueue("recent")]);
        let mut follower = QueueFollower::new(path.clone());
        assert_eq!(texts(&follower.refresh()), ["recent"]);
        // What is known to wait outlasts any amount of output after it.
        append(&path, &filler);
        assert_eq!(texts(&follower.refresh()), ["recent"]);
    }

    #[test]
    fn the_copy_written_last_is_the_live_transcript() {
        const ID: &str = "de054571-f28a-4aac-8e6b-1213107f655d";
        let dir = tempfile::tempdir().unwrap();
        let roots = [dir.path().join("a"), dir.path().join("b")];
        let paths = roots
            .clone()
            .map(|root| root.join("projects/p").join(format!("{ID}.jsonl")));
        for (path, age) in paths.iter().zip([0, 60]) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let file = File::create(path).unwrap();
            file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age))
                .unwrap();
        }
        assert_eq!(find_transcript(ID, &roots).as_ref(), Some(&paths[0]));
        assert_eq!(find_transcript("../x", &roots), None);
    }
}
