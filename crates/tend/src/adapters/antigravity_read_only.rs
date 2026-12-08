//! Read-only Antigravity (`agy`) sessions answer their own permission prompts.
//!
//! Agents start agy reviewers as `agy --mode plan --prompt-interactive "…"`.
//! Plan mode keeps the model from editing, but agy still stops on *every*
//! shell command — `git diff` included — and on file reads outside the
//! workspace, with a menu nobody is watching. The reviewer stalls.
//!
//! agy's own switches cannot fix that: `--dangerously-skip-permissions` and
//! `--mode auto` both override plan mode and edit files, and a `--settings`
//! deny rule for `command(*)` beats every specific allow, so settings cannot
//! say "these commands, nothing else". What agy does offer is the
//! `PreToolUse` hook Tend already installs (`tend hook agy --event
//! pre_tool_use`). Its `{"decision": "auto_approve"}` runs the call without
//! a prompt even in plan mode — a plain `"allow"` (with or without
//! `permissionOverrides`) still prompts on agy 1.5.26 — and its `"deny"`
//! reaches the model as a tool error it can read and work around, so the turn
//! keeps going (choosing "No, cancel" in agy's own menu ends the turn).
//!
//! So when the hook runs under an agy whose own argv says `--mode plan`, it
//! decides every tool call itself and never leaves one to a prompt:
//!
//! - `run_command` is allowed only when every piece of the command line is a
//!   known read-only command ([`classify_command`]); anything else is denied
//!   with a reason the model can act on.
//! - Reading, listing and searching tools are allowed; writes are allowed
//!   only inside the session's own artifact directory (plan mode keeps its
//!   plan there); Tend's own MCP server is allowed (a reviewer reports
//!   through it); every other tool is denied.
//!
//! A session agy did not start in plan mode is not touched: the hook prints
//! nothing and agy asks as it always has.

use serde_json::Value;
use std::path::{Component, Path};

/// Maximum number of parent links followed looking for the agy process.
const MAX_DEPTH: usize = 32;

/// What the hook answers agy for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(String),
}

impl Decision {
    /// The `PreToolUse` reply agy reads on stdout. agy parses it strictly
    /// (protojson), so it carries only `decision` and `reason`. Allowing is
    /// `auto_approve`: agy's documented `allow` still shows its prompt.
    #[must_use]
    pub fn to_json(&self) -> String {
        match self {
            Self::Allow => serde_json::json!({ "decision": "auto_approve" }),
            Self::Deny(reason) => serde_json::json!({ "decision": "deny", "reason": reason }),
        }
        .to_string()
    }
}

/// agy options that take a value, so a value that reads like `--mode` (a
/// prompt, a model name) is never taken for the option itself.
const VALUE_OPTIONS: &[&str] = &[
    "--add-dir",
    "--agent",
    "--conversation",
    "--effort",
    "-i",
    "--input-format",
    "--json-schema",
    "--log-file",
    "--model",
    "--output-format",
    "-p",
    "--print",
    "--print-timeout",
    "--project",
    "--prompt",
    "--prompt-interactive",
    "-r",
    "--resume",
    "--settings",
];

/// Whether an agy command line starts the session in plan mode: its own
/// `--mode plan` (or `--mode=plan`, or Go's single-dash spellings), the last
/// one winning, not inside a prompt and not after `--`. The program is one
/// of the first two words (`agy …`, or an interpreter in front of it).
#[must_use]
pub fn plan_mode(argv: &[String]) -> bool {
    let Some(program) = argv.iter().take(2).position(|word| is_agy(word)) else {
        return false;
    };
    let mut mode: Option<&str> = None;
    let mut words = argv[program + 1..].iter().map(String::as_str);
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if let Some(value) = word
            .strip_prefix("--mode=")
            .or_else(|| word.strip_prefix("-mode="))
        {
            mode = Some(value);
        } else if word == "--mode" || word == "-mode" {
            mode = words.next();
        } else if VALUE_OPTIONS.contains(&word) {
            words.next();
        }
    }
    mode.is_some_and(|mode| mode.eq_ignore_ascii_case("plan"))
}

fn is_agy(word: &str) -> bool {
    crate::discovery::classify_command(word) == Some(crate::event::AgentKind::Antigravity)
}

/// Whether the nearest agy process above `start_pid` runs in plan mode.
/// `lookup` gives a pid's parent and argv. No agy above (a hook run by hand,
/// an unreadable chain) is not read-only: agy's own prompt stays in charge.
pub fn read_only_agy_above<F>(start_pid: u32, lookup: F) -> bool
where
    F: Fn(u32) -> Option<(Option<u32>, Vec<String>)>,
{
    let mut cur = start_pid;
    for _ in 0..MAX_DEPTH {
        let Some((Some(parent), _)) = lookup(cur) else {
            return false;
        };
        if parent <= 1 || parent == cur {
            return false;
        }
        let Some((_, argv)) = lookup(parent) else {
            return false;
        };
        if argv.iter().take(2).any(|word| is_agy(word)) {
            return plan_mode(&argv);
        }
        cur = parent;
    }
    false
}

/// [`read_only_agy_above`] for this hook process.
#[must_use]
pub fn self_in_read_only_agy() -> bool {
    let seen = std::cell::RefCell::new(std::collections::HashMap::new());
    let lookup = |pid: u32| {
        seen.borrow_mut()
            .entry(pid)
            .or_insert_with(|| parent_and_argv(pid))
            .clone()
    };
    read_only_agy_above(std::process::id(), lookup)
}

#[cfg(target_os = "linux")]
fn parent_and_argv(pid: u32) -> Option<(Option<u32>, Vec<String>)> {
    let argv = crate::process_snapshot::process_argv(pid)?;
    Some((super::proc_ancestry::parent_pid(pid), argv))
}

#[cfg(not(target_os = "linux"))]
fn parent_and_argv(pid: u32) -> Option<(Option<u32>, Vec<String>)> {
    crate::process_snapshot::parent_and_argv(pid)
}

/// Tools that only read, list, search or report: always allowed.
const READ_TOOLS: &[&str] = &[
    "ask_question",
    "browser_get_dom",
    "browser_get_network_request",
    "browser_list_network_requests",
    "capture_browser_console_logs",
    "capture_browser_screenshot",
    "code_search",
    "codebase_search",
    "command_status",
    "find",
    "find_all_references",
    "find_by_name",
    "grep_search",
    "list_browser_pages",
    "list_dir",
    "list_directory",
    "list_resources",
    "notify_user",
    "read_browser_page",
    "read_file",
    "read_notebook",
    "read_resource",
    "read_terminal",
    "read_url",
    "read_url_content",
    "retrieve_memory",
    "search_web",
    "suggested_responses",
    "task_boundary",
    "tool_search",
    "trajectory_search",
    "update_steps",
    "view_code_item",
    "view_content_chunk",
    "view_file",
    "view_file_outline",
    "wait",
];

/// Tools that write a file: allowed only inside the session's own artifact
/// directory.
const WRITE_TOOLS: &[&str] = &[
    "create_file",
    "edit_file",
    "edit_notebook",
    "multi_replace_file_content",
    "notebook_edit",
    "replace_file_content",
    "write_file",
    "write_to_file",
];

/// The MCP server a read-only reviewer reports through.
const TEND_MCP_SERVER: &str = "tend";

const READ_ONLY: &str = "Tend: this agy session is read-only (--mode plan)";

/// The decision for one `PreToolUse` payload of a read-only session. Never
/// "ask": a question nobody answers is the stall this exists to prevent.
#[must_use]
pub fn decide(payload: &str) -> Decision {
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return Decision::Deny(format!(
            "{READ_ONLY}; Tend could not read this tool call, so it was not run."
        ));
    };
    let call = &value["toolCall"];
    let tool = call["name"].as_str().unwrap_or_default();
    let args = &call["args"];
    if tool == "run_command" {
        let Some(command) = args["CommandLine"].as_str() else {
            return Decision::Deny(format!("{READ_ONLY}; the command line was missing."));
        };
        return match classify_command(command) {
            Ok(()) => Decision::Allow,
            Err(why) => Decision::Deny(format!(
                "{READ_ONLY}; {why}. Use read-only commands (git status/diff/log/show, rg, \
                 grep, cat, head, ls, find, jq, sed -n 'N,Mp'), or report what you would run \
                 instead."
            )),
        };
    }
    if READ_TOOLS.contains(&tool) {
        return Decision::Allow;
    }
    // agy's `manage_task` lists, checks, kills or types into
    // (`send_input`) the background tasks of the session. Typing into one
    // drives whatever it runs — a pager's `!cmd`, a prompt — so only the
    // reading actions pass.
    if tool == "manage_task" {
        let action = args["Action"]
            .as_str()
            .or_else(|| args["action"].as_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let action = action.strip_prefix("action_").unwrap_or(&action);
        return if matches!(action, "list" | "status") {
            Decision::Allow
        } else {
            Decision::Deny(format!(
                "{READ_ONLY}; manage_task may only list tasks or read their status here, \
                 not `{action}`."
            ))
        };
    }
    if tool == "call_mcp_tool" {
        let server = args["ServerName"].as_str().unwrap_or_default();
        if server != TEND_MCP_SERVER {
            return Decision::Deny(format!(
                "{READ_ONLY}; only Tend's own MCP tools are allowed here, not `{server}`."
            ));
        }
        let name = args["ToolName"].as_str().unwrap_or_default();
        return if tend_tool_reads(name, &args["Arguments"]) {
            Decision::Allow
        } else {
            Decision::Deny(format!(
                "{READ_ONLY}; Tend's `{name}` starts, stops or drives agents. Report what you \
                 found with tend_reply or tend_file_result instead."
            ))
        };
    }
    if WRITE_TOOLS.contains(&tool) {
        let artifacts = value["artifactDirectoryPath"].as_str();
        // Every path the call names must pass, so a harmless `Path` cannot
        // vouch for a `TargetFile` elsewhere.
        let mut targets = ["Path", "TargetFile", "AbsolutePath", "FilePath", "File"]
            .iter()
            .filter_map(|key| args.get(*key))
            .peekable();
        if let Some(artifacts) = artifacts {
            if targets.peek().is_some()
                && targets.all(|target| {
                    target.as_str().is_some_and(|target| {
                        artifact_file(Path::new(target), Path::new(artifacts))
                    })
                })
            {
                return Decision::Allow;
            }
        }
        return Decision::Deny(format!(
            "{READ_ONLY}; `{tool}` would change files. Describe the change in your report \
             instead."
        ));
    }
    Decision::Deny(format!(
        "{READ_ONLY}; the `{tool}` tool is not known to be read-only."
    ))
}

/// `path` is a file directly in `dir`, both absolute with no `..` to climb
/// out, whose name does not start with a dot and has an extension
/// (`plan.md`). Not deeper, not a dotfile and not a bare name: files in
/// subdirectories could build a git directory (`config` with
/// `core.fsmonitor`, `objects/`, `refs/`), and `HEAD` + `commondir` alone
/// make `dir` a git directory sharing a real repository's objects, whose
/// `config.worktree` (read when that repository sets
/// `extensions.worktreeConfig`) a later `git -C <dir> --work-tree=… status`
/// would run code from.
fn artifact_file(path: &Path, dir: &Path) -> bool {
    let plain = |p: &Path| {
        p.is_absolute()
            && p.components()
                .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
    };
    plain(path)
        && plain(dir)
        && path.parent() == Some(dir)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                !name.starts_with('.') && name.rfind('.').is_some_and(|dot| dot > 0)
            })
}

/// Tend MCP tools a read-only session may call: reading, waiting and
/// reporting. Starting, stopping, typing into or re-accounting agents, and
/// handing a peer a task to execute, are not read-only.
fn tend_tool_reads(name: &str, arguments: &Value) -> bool {
    // agy may pass the arguments as an object or as JSON text.
    let parsed;
    let arguments = match arguments.as_str() {
        Some(text) => {
            parsed = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            &parsed
        }
        None => arguments,
    };
    let field = |key: &str| arguments.get(key).and_then(Value::as_str);
    match name {
        "tend_guide"
        | "tend_status"
        | "tend_agent_search"
        | "tend_inbox"
        | "tend_reply"
        | "tend_file_result"
        | "tend_update_request"
        | "tend_request_attention"
        | "tend_wait"
        | "tend_set_identity" => true,
        "tend_call_peer" => {
            field("intent") != Some("task")
                && arguments.get("execute").and_then(Value::as_bool) != Some(true)
        }
        "tend_manage_tmux" => field("action").is_some_and(|action| {
            matches!(
                action,
                "list_workspace" | "show_workspace" | "list_work" | "show_work"
            )
        }),
        "tend_work_queue" => field("action") == Some("list"),
        _ => false,
    }
}

/// Whether a shell command line only reads: every command in it (split on
/// `&&`, `||`, `;`, `|`, `&` and newlines) is a known read-only command, with
/// no command substitution, subshell, here-document, environment
/// assignment, or output redirection other than to `/dev/null`. `Err` says
/// why not, for the model to read.
pub fn classify_command(command: &str) -> Result<(), String> {
    let segments = lex(command).map_err(|what| format!("`{}` uses {what}", clip(command)))?;
    if segments.is_empty() {
        return Err("the command line is empty".into());
    }
    for words in &segments {
        if let Err(why) = read_only(words) {
            let text: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
            return Err(format!("`{}` {why}", clip(&text.join(" "))));
        }
    }
    Ok(())
}

/// One shell word with its quotes removed. `dynamic` when the shell may
/// turn it into something else than `text` before the program sees it — a
/// parameter expansion (`$X`, `${X}`), ANSI-C or locale quoting (`$'…'`,
/// `$"…"`), brace expansion (`{a,b}`), a glob at its start (which can
/// expand to a file named like an option), or history expansion (`!x`).
#[derive(Debug, Clone)]
struct Word {
    text: String,
    dynamic: bool,
}

fn clip(text: &str) -> String {
    const MAX: usize = 120;
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= MAX {
        one_line
    } else {
        format!("{}…", one_line.chars().take(MAX).collect::<String>())
    }
}

/// Split a command line into its simple commands' words, with quotes
/// removed. `Err` names a construct Tend will not reason about.
fn lex(command: &str) -> Result<Vec<Vec<Word>>, &'static str> {
    let mut lexer = Lexer::new(command.chars().collect(), Vec::new());
    lexer.run()?;
    lexer.end_segment();
    Ok(lexer.segments)
}

struct Lexer {
    chars: Vec<char>,
    segments: Vec<Vec<Word>>,
    words: Vec<Word>,
    /// The word being read; `Some("")` after an empty quoted word.
    word: Option<String>,
    /// Whether the word being read is [`Word::dynamic`].
    dynamic: bool,
}

impl Lexer {
    fn new(chars: Vec<char>, words: Vec<Word>) -> Self {
        Self {
            chars,
            segments: Vec::new(),
            words,
            word: None,
            dynamic: false,
        }
    }

    fn run(&mut self) -> Result<(), &'static str> {
        let mut i = 0;
        while i < self.chars.len() {
            i = self.step(i)?;
        }
        Ok(())
    }

    fn end_word(&mut self) {
        if let Some(text) = self.word.take() {
            self.words.push(Word {
                text,
                dynamic: std::mem::take(&mut self.dynamic),
            });
        }
        self.dynamic = false;
    }

    /// A comment from `#` (at `i`) to the end of its line. A shell may not
    /// treat it as one (interactive zsh without `interactivecomments` runs
    /// it), so its text is also read as code, bounded at the newline: any
    /// command in it must be read-only as well, and it cannot open a quote
    /// that swallows the lines after it.
    fn comment(&mut self, i: usize) -> Result<usize, &'static str> {
        let end = self.chars[i..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(self.chars.len(), |n| i + n);
        let mut inner = Lexer::new(
            self.chars[i + 1..end].to_vec(),
            std::mem::take(&mut self.words),
        );
        inner.word = self.word.take();
        inner.dynamic = self.dynamic;
        inner.run()?;
        self.segments.append(&mut inner.segments);
        self.words = inner.words;
        self.word = inner.word;
        self.dynamic = inner.dynamic;
        Ok(end)
    }

    /// `$` at `i`, outside single quotes. Command substitution and
    /// arithmetic are refused; `${…}` only as a plain `${NAME}` (its other
    /// forms assign, evaluate arithmetic, or — zsh `${(e)…}`, bash
    /// `${x@P}` — run code); anything else marks the word dynamic.
    fn dollar(&mut self, i: usize) -> Result<usize, &'static str> {
        match self.chars.get(i + 1) {
            Some('(') => Err("command substitution"),
            Some('[') => Err("arithmetic expansion"),
            Some('{') => {
                let start = i + 2;
                let len = self.chars[start..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                    .count();
                if len == 0 || self.chars.get(start + len) != Some(&'}') {
                    return Err("a parameter expansion Tend cannot read");
                }
                self.dynamic = true;
                let text: String = self.chars[i..=start + len].iter().collect();
                self.word.get_or_insert_with(String::new).push_str(&text);
                Ok(start + len + 1)
            }
            // `$'…'`: inside it `\'` is a quote, not the end of the word, so
            // it is read here rather than as a plain single-quoted string.
            Some('\'') => {
                self.dynamic = true;
                self.push('$');
                self.ansi_c_quoted(i + 2)
            }
            Some(c) if !c.is_whitespace() => {
                self.dynamic = true;
                self.push('$');
                Ok(i + 1)
            }
            _ => {
                self.push('$');
                Ok(i + 1)
            }
        }
    }

    fn end_segment(&mut self) {
        self.end_word();
        if !self.words.is_empty() {
            self.segments.push(std::mem::take(&mut self.words));
        }
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_with(String::new).push(c);
    }

    /// `2>`, `2<`: the digits before a redirection name a descriptor, not
    /// a word.
    fn drop_descriptor(&mut self) {
        if self
            .word
            .as_deref()
            .is_some_and(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()))
        {
            self.word = None;
        }
        self.end_word();
    }

    /// Read the character at `i`; the index of the next one to read.
    fn step(&mut self, i: usize) -> Result<usize, &'static str> {
        let next = self.chars.get(i + 1).copied();
        match self.chars[i] {
            '\n' | ';' => self.end_segment(),
            c if c.is_whitespace() => self.end_word(),
            '&' if next == Some('>') => {
                self.end_word();
                return redirect_target(&self.chars, i + 2);
            }
            '&' | '|' => {
                self.end_segment();
                // `&&`, `||`, `|&`.
                if matches!(next, Some('&' | '|')) {
                    return Ok(i + 2);
                }
            }
            '>' => {
                self.drop_descriptor();
                return self.output_redirect(i + 1);
            }
            '<' => {
                match next {
                    Some('<') => return Err("a here-document"),
                    Some('(') => return Err("process substitution"),
                    _ => {}
                }
                self.drop_descriptor();
                // Input from a file only reads it; skip the file name.
                return read_word(&self.chars, i + 1).map(|(_, end)| end);
            }
            '(' | ')' => return Err("a subshell"),
            '`' => return Err("command substitution"),
            '$' => return self.dollar(i),
            '#' if self.word.is_none() => return self.comment(i),
            // A glob that starts a word can expand to a file named like an
            // option; brace expansion (`{-x,}`) can make any word at all
            // (`@{u}`, `HEAD@{1}` are git's, not the shell's); `!x` is
            // history expansion in an interactive shell.
            c @ ('*' | '?' | '[') => {
                if self.word.as_deref().is_none_or(str::is_empty) {
                    self.dynamic = true;
                }
                self.push(c);
            }
            '{' => {
                if !self.word.as_deref().is_some_and(|w| w.ends_with('@')) {
                    self.dynamic = true;
                }
                self.push('{');
            }
            '!' => {
                if next.is_some_and(|n| !n.is_whitespace() && n != '=') {
                    self.dynamic = true;
                }
                self.push('!');
            }
            '\\' => {
                match next {
                    // A line continuation joins the lines.
                    Some('\n') => {}
                    Some(escaped) => self.push(escaped),
                    None => self.push('\\'),
                }
                return Ok(i + 2);
            }
            '\'' => return self.single_quoted(i + 1),
            '"' => return self.double_quoted(i + 1),
            c => self.push(c),
        }
        Ok(i + 1)
    }

    /// After `>`: `>>`, `>|` and `>` to `/dev/null`, or a descriptor
    /// duplication (`>&2`, `2>&1`, `>&-`).
    fn output_redirect(&self, mut at: usize) -> Result<usize, &'static str> {
        match self.chars.get(at) {
            Some('>' | '|') => at += 1,
            Some('(') => return Err("process substitution"),
            Some('&') => {
                let start = at + 1;
                let end = start
                    + self.chars[start..]
                        .iter()
                        .take_while(|c| c.is_ascii_digit() || **c == '-')
                        .count();
                return if end == start {
                    Err("output redirection to a file")
                } else {
                    Ok(end)
                };
            }
            _ => {}
        }
        redirect_target(&self.chars, at)
    }

    /// The body of `$'…'` from `at`: a backslash escapes the next character
    /// (`\'` included), so the quote ends only at an unescaped `'`.
    fn ansi_c_quoted(&mut self, mut at: usize) -> Result<usize, &'static str> {
        let w = self.word.get_or_insert_with(String::new);
        loop {
            match self.chars.get(at) {
                None => return Err("an unterminated quote"),
                Some('\'') => return Ok(at + 1),
                Some('\\') => {
                    let Some(escaped) = self.chars.get(at + 1) else {
                        return Err("an unterminated quote");
                    };
                    w.push('\\');
                    w.push(*escaped);
                    at += 1;
                }
                Some(ch) => w.push(*ch),
            }
            at += 1;
        }
    }

    fn single_quoted(&mut self, mut at: usize) -> Result<usize, &'static str> {
        let w = self.word.get_or_insert_with(String::new);
        loop {
            match self.chars.get(at) {
                None => return Err("an unterminated quote"),
                Some('\'') => return Ok(at + 1),
                Some(ch) => w.push(*ch),
            }
            at += 1;
        }
    }

    /// Inside double quotes `$(`, `${…}` and backticks still expand, and
    /// `\` + newline still joins lines.
    fn double_quoted(&mut self, mut at: usize) -> Result<usize, &'static str> {
        self.word.get_or_insert_with(String::new);
        loop {
            match self.chars.get(at).copied() {
                None => return Err("an unterminated quote"),
                Some('"') => return Ok(at + 1),
                Some('`') => return Err("command substitution"),
                Some('$') => {
                    at = self.dollar(at)?;
                    continue;
                }
                Some('\\') if self.chars.get(at + 1) == Some(&'\n') => at += 1,
                Some('\\') if matches!(self.chars.get(at + 1), Some('"' | '\\' | '$' | '`')) => {
                    let escaped = self.chars[at + 1];
                    self.push(escaped);
                    at += 1;
                }
                Some('!') => {
                    if self
                        .chars
                        .get(at + 1)
                        .is_some_and(|n| !n.is_whitespace() && *n != '=' && *n != '"')
                    {
                        self.dynamic = true;
                    }
                    self.push('!');
                }
                Some(ch) => self.push(ch),
            }
            at += 1;
        }
    }
}

/// Past the file name of an output redirection starting at `at`, which must
/// be `/dev/null`: anything else writes a file.
fn redirect_target(chars: &[char], at: usize) -> Result<usize, &'static str> {
    let (target, end) = read_word(chars, at)?;
    if target == "/dev/null" {
        Ok(end)
    } else {
        Err("output redirection to a file")
    }
}

/// The plain word starting at `at` (after blanks), and where it ends.
/// Quoting or expansion in a redirection target is not reasoned about.
fn read_word(chars: &[char], mut at: usize) -> Result<(String, usize), &'static str> {
    while chars.get(at).is_some_and(|c| *c == ' ' || *c == '\t') {
        at += 1;
    }
    let mut word = String::new();
    while let Some(c) = chars.get(at) {
        if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')') {
            break;
        }
        if matches!(c, '\'' | '"' | '`' | '$' | '\\') {
            return Err("a redirection Tend cannot read");
        }
        word.push(*c);
        at += 1;
    }
    if word.is_empty() {
        return Err("a redirection Tend cannot read");
    }
    Ok((word, at))
}

/// Commands that only read whatever their options.
const PLAIN_READERS: &[&str] = &[
    "basename", "cat", "cd", "cmp", "comm", "cut", "diff", "dirname", "du", "echo", "egrep",
    "false", "fgrep", "grep", "head", "hexdump", "jq", "ls", "nl", "od", "printf", "pwd",
    "readlink", "realpath", "stat", "tail", "test", "tr", "true", "type", "wc", "which",
];

/// Why one simple command may change state, or `Ok` when it only reads.
fn read_only(words: &[Word]) -> Result<(), String> {
    let Some(first) = words.first() else {
        return Ok(());
    };
    let program = first.text.as_str();
    let args: Vec<&str> = words[1..].iter().map(|w| w.text.as_str()).collect();
    let is_assignment = program.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    if is_assignment {
        return Err("sets an environment variable; run the command without it".into());
    }
    if first.dynamic {
        return Err("names its program through a shell expansion".into());
    }
    // What the program sees of a dynamic word is not what Tend read, so
    // only a reader whose options never write may take one.
    let expands = words[1..].iter().any(|w| w.dynamic);
    match program {
        // bash's `printf -v 'a[$(cmd)]'` and `test -v 'a[$(cmd)]'` evaluate
        // the array subscript, running the command.
        "printf"
            if expands
                || args
                    .first()
                    .is_some_and(|a| a.starts_with('-') && *a != "--")
                || !printf_format_is_textual(&args) =>
        {
            Err("uses a printf option, expansion or numeric conversion, which may run code".into())
        }
        "test" if expands || args.iter().any(|a| matches!(*a, "-v" | "-R")) => {
            Err("uses `test -v` or an expansion, which may run code".into())
        }
        p if PLAIN_READERS.contains(&p) => Ok(()),
        "python" | "python3" | "node" | "ruby" | "perl" | "bash" | "sh" | "zsh" | "deno"
        | "bun" | "awk" | "gawk" | "osascript" => Err(
            "runs an inline script, which Tend cannot check is read-only; use cat, jq, rg or \
             sed -n to read files instead"
                .into(),
        ),
        _ if expands => Err(
            "passes a shell expansion ($VAR, $'…', {a,b}, a leading glob) to a program whose \
             options can write; spell the arguments out"
                .into(),
        ),
        "git" => git(&args),
        "sed" => sed(&args),
        p => match writing_option(p, &args) {
            Some(Ok(())) => Ok(()),
            Some(Err(what)) => Err(format!("{what}, which may change state")),
            None if p.contains('/') => {
                Err("runs a program by path, which Tend cannot check is read-only".into())
            }
            None => Err("is not a command Tend knows to be read-only".into()),
        },
    }
}

/// Whether `printf`'s format only converts text (`%s`, `%b`, `%c`, `%q`,
/// `%%`). zsh evaluates the argument of a numeric conversion (`%d`, `%f`, a
/// `*` width) as arithmetic, and a subscript in it (`path[$(cmd)]`) runs the
/// command.
fn printf_format_is_textual(args: &[&str]) -> bool {
    let format = match args.first() {
        Some(&"--") => args.get(1),
        first => first,
    };
    let Some(format) = format else {
        return true;
    };
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        let conversion = chars
            .by_ref()
            .find(|c| !(c.is_ascii_digit() || matches!(c, '-' | '+' | ' ' | '#' | '.' | '$')));
        if !matches!(conversion, Some('s' | 'b' | 'c' | 'q' | '%')) {
            return false;
        }
    }
    true
}

/// For a reader that some options turn into a writer: `Some(Ok)` when
/// `args` has none of them, `Some(Err(what))` naming the one it has, and
/// `None` for a program not handled here.
fn writing_option(program: &str, args: &[&str]) -> Option<Result<(), &'static str>> {
    let has = |flags: &[&str]| args.iter().any(|a| flags.contains(a));
    // A cluster of single-letter options (`-rno`) holding `letters`.
    let short = |letters: &[char]| {
        args.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(letters))
    };
    let found = match program {
        "find" => has(&[
            "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf",
            "-fls",
        ])
        .then_some("runs or deletes through find"),
        "fd" | "fdfind" => (args.iter().any(|a| a.starts_with("--exec")) || short(&['x', 'X']))
            .then_some("runs a command through fd"),
        // `--hostname-bin` runs a program for hyperlinks.
        "rg" => args
            .iter()
            .any(|a| {
                ["--pre", "--hostname-bin"]
                    .iter()
                    .any(|o| *a == *o || a.strip_prefix(o).is_some_and(|r| r.starts_with('=')))
            })
            .then_some("runs a preprocessor or program through rg"),
        // `--compress-program=sh` runs a program (fed the data) once sort
        // spills to temp files, which `-S 1` forces.
        "sort" => (long(args, &["--output", "--compress-program"]) || short(&['o']))
            .then_some("writes a file or runs a program through sort"),
        "uniq" => (uniq_files(args) > 1).then_some("writes its output file"),
        // `-R` reruns tree with `-o 00Tree.html` in every directory.
        "tree" => (short(&['o', 'R']) || long(args, &["--output"]))
            .then_some("writes a file through tree -o/-R"),
        "file" => (short(&['C']) || long(args, &["--compile"])).then_some("compiles a magic file"),
        "date" => (!args.iter().all(|a| {
            a.starts_with('+')
                || matches!(*a, "-u" | "--utc" | "-R" | "--rfc-email")
                || a.starts_with("-I")
                || a.starts_with("--iso-8601")
                || a.starts_with("--rfc-3339")
        }))
        .then_some("may set the clock"),
        _ => return None,
    };
    Some(found.map_or(Ok(()), Err))
}

/// Whether `args` has one of the `options` (long ones, `--name`), or an
/// abbreviation of one: `getopt_long` and git accept any unique prefix
/// (`sort --out=x`, `git grep --open-files=cmd`).
fn long(args: &[&str], options: &[&str]) -> bool {
    args.iter().any(|a| {
        let name = a.split_once('=').map_or(*a, |(name, _)| name);
        name.len() > 2
            && name.starts_with("--")
            && options
                .iter()
                .any(|option| option.starts_with(name) || name.starts_with(option))
    })
}

/// How many file operands `uniq` has; a second one is its output file.
/// After `--`, or after the first file (BSD getopt stops there: macOS
/// `uniq in -x` writes `-x`), every word is a file, dashed or not.
fn uniq_files(args: &[&str]) -> usize {
    let mut files = 0;
    let mut options = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            _ if !options => files += 1,
            "--" => options = false,
            "-f" | "-s" | "-w" => {
                it.next();
            }
            a if a.starts_with('-') && a.len() > 1 => {}
            _ => {
                files += 1;
                options = false;
            }
        }
    }
    files
}

/// `sed` only as a line printer: `-n` with `N`, `N,M`, `$` or `N,$` + `p`
/// scripts. Any other script can write (`w`), run (`e`) or edit in place.
fn sed(args: &[&str]) -> Result<(), String> {
    let mut quiet = false;
    let mut scripts: Vec<&str> = Vec::new();
    let mut explicit = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "-n" | "--quiet" | "--silent" => quiet = true,
            "-E" | "-r" | "--regexp-extended" => {}
            "-e" => {
                explicit = true;
                scripts.extend(it.next());
            }
            a if a.starts_with('-') && a.len() > 1 => {
                return Err(format!(
                    "uses sed option `{a}`; only `sed -n 'N,Mp'` is allowed here"
                ));
            }
            a if !explicit && scripts.is_empty() => scripts.push(a),
            _ => {}
        }
    }
    let prints = |script: &str| {
        script.split([';', '\n']).all(|part| {
            let part = part.trim();
            let Some(range) = part.strip_suffix('p') else {
                return false;
            };
            let address =
                |a: &str| a == "$" || (!a.is_empty() && a.chars().all(|c| c.is_ascii_digit()));
            match range.split_once(',') {
                Some((from, to)) => address(from) && address(to),
                None => address(range),
            }
        })
    };
    if quiet && !scripts.is_empty() && scripts.iter().all(|s| prints(s)) {
        Ok(())
    } else {
        Err("is not a plain `sed -n 'N,Mp'` line print".into())
    }
}

/// git subcommands that only read.
const GIT_READERS: &[&str] = &[
    "annotate",
    "blame",
    "cat-file",
    "check-attr",
    "check-ignore",
    "cherry",
    "count-objects",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "for-each-ref",
    "grep",
    "help",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "merge-base",
    "name-rev",
    "range-diff",
    "rev-list",
    "rev-parse",
    "shortlog",
    "show",
    "show-branch",
    "show-ref",
    "status",
    "var",
    "version",
    "whatchanged",
];

/// Options `git branch` and `git tag` list with.
const LIST_FLAGS: &[&str] = &[
    "-a",
    "--all",
    "-r",
    "--remotes",
    "-v",
    "-vv",
    "--verbose",
    "--show-current",
    "--no-color",
    "--color",
    "-i",
    "--ignore-case",
    "--omit-empty",
    "--no-column",
    "--column",
];

/// Listing filters of `git branch` and `git tag` that take a value.
const LIST_FILTERS: &[&str] = &[
    "--contains",
    "--no-contains",
    "--merged",
    "--no-merged",
    "--points-at",
    "--sort",
    "--format",
];

fn git(args: &[&str]) -> Result<(), String> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match *arg {
            "-C" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            "--no-pager"
            | "-P"
            | "--no-optional-locks"
            | "--literal-pathspecs"
            | "--no-replace-objects"
            | "--bare" => i += 1,
            a if a.starts_with("--git-dir=")
                || a.starts_with("--work-tree=")
                || a.starts_with("--namespace=") =>
            {
                i += 1;
            }
            a if a.starts_with('-') => {
                return Err(format!("uses git option `{a}`, which may change state"));
            }
            _ => break,
        }
    }
    let Some(sub) = args.get(i) else {
        return Ok(());
    };
    if git_reads(sub, &args[i + 1..]) {
        Ok(())
    } else {
        Err(format!("runs `git {sub}` in a way that may change state"))
    }
}

/// Whether `git <sub> <rest>` only reads.
fn git_reads(sub: &str, rest: &[&str]) -> bool {
    // Options that write a file or run a program even under a reader.
    // `--upload-pack`/`--exec` (ls-remote) run a program; `-O` may sit in
    // a cluster (`git grep -nOcmd`).
    let short = |letter: char| {
        rest.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(letter))
    };
    let writes = long(
        rest,
        &[
            "--output",
            "--ext-diff",
            "--open-files-in-pager",
            "--upload-pack",
            "--exec",
        ],
    ) || (sub == "grep" && short('O'))
        || (sub == "ls-remote" && short('u'));
    if writes {
        return false;
    }
    let first = rest.first().copied();
    match sub {
        s if GIT_READERS.contains(&s) => true,
        // Without `--list`, a name creates one; every listing option is
        // harmless to both.
        "branch" | "tag" => listing_only(rest, LIST_FLAGS, LIST_FILTERS),
        "worktree" => first == Some("list"),
        "remote" => {
            rest.iter().all(|a| matches!(*a, "-v" | "--verbose")) || first == Some("get-url")
        }
        "stash" | "notes" => matches!(first, Some("list" | "show")),
        "reflog" => !matches!(first, Some("expire" | "delete" | "drop" | "write")),
        "config" => config_reads(rest),
        _ => false,
    }
}

/// `git branch`/`git tag` that only lists: every option is a listing one,
/// and a name is given only with `--list`/`-l` (without it, a name creates).
fn listing_only(rest: &[&str], flags: &[&str], valued: &[&str]) -> bool {
    let mut list = false;
    let mut positional = false;
    let mut it = rest.iter().peekable();
    while let Some(a) = it.next() {
        match *a {
            "-l" | "--list" => list = true,
            a if flags.contains(&a) => {}
            a if valued.contains(&a) => {
                if it.peek().is_some_and(|next| !next.starts_with('-')) {
                    it.next();
                }
            }
            a if a.starts_with("--")
                && a.split_once('=')
                    .is_some_and(|(name, _)| valued.contains(&name) || flags.contains(&name)) => {}
            // `git tag -n3`: how many annotation lines to list.
            a if a.starts_with("-n") && a[2..].chars().all(|c| c.is_ascii_digit()) => {}
            a if a.starts_with('-') => return false,
            _ => positional = true,
        }
    }
    !positional || list
}

/// `git config` that reads: a get/list action first (after scope flags
/// that take no value), and no write form anywhere. Anywhere else a
/// `--get` or `list` can be a value (`git config core.x -- --get`, `git
/// config --file --get a.b v`) and the command sets it.
fn config_reads(rest: &[&str]) -> bool {
    const SCOPES: &[&str] = &[
        "--global",
        "--system",
        "--local",
        "--worktree",
        "--show-origin",
        "--show-scope",
        "--includes",
        "--no-includes",
        "--null",
        "-z",
        "--name-only",
    ];
    const READS: &[&str] = &[
        "--get",
        "--get-all",
        "--get-regexp",
        "--get-urlmatch",
        "--get-color",
        "--get-colorbool",
        "--list",
        "-l",
        "get",
        "list",
    ];
    const WRITES: &[&str] = &[
        "--add",
        "--unset",
        "--unset-all",
        "--replace-all",
        "--rename-section",
        "--remove-section",
        "-e",
        "--edit",
        "set",
        "unset",
        "rename-section",
        "remove-section",
        "edit",
    ];
    let action = rest.iter().find(|a| !SCOPES.contains(a));
    action.is_some_and(|a| READS.contains(a)) && !rest.iter().any(|a| WRITES.contains(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn plan_mode_is_read_from_agy_own_options() {
        assert!(plan_mode(&argv(&["agy", "--mode", "plan", "-i", "review"])));
        assert!(plan_mode(&argv(&[
            "/Users/x/.local/bin/agy",
            "--mode=plan"
        ])));
        assert!(plan_mode(&argv(&["agy", "-mode", "plan"])));
        assert!(plan_mode(&argv(&[
            "agy",
            "--prompt-interactive",
            "x",
            "--mode",
            "PLAN"
        ])));
        // The last one wins.
        assert!(!plan_mode(&argv(&[
            "agy", "--mode", "plan", "--mode", "auto"
        ])));
        assert!(!plan_mode(&argv(&["agy", "--mode", "auto"])));
        assert!(!plan_mode(&argv(&["agy", "--mode", "accept-edits"])));
        assert!(!plan_mode(&argv(&["agy"])));
        // Inside a prompt, or as another option's value, it is not the mode.
        assert!(!plan_mode(&argv(&["agy", "-i", "--mode plan"])));
        assert!(!plan_mode(&argv(&[
            "agy",
            "--prompt-interactive",
            "--mode",
            "plan"
        ])));
        assert!(!plan_mode(&argv(&["agy", "--", "--mode", "plan"])));
        // Not agy at all.
        assert!(!plan_mode(&argv(&["claude", "--mode", "plan"])));
        assert!(!plan_mode(&argv(&[])));
    }

    #[test]
    fn the_nearest_agy_ancestor_decides() {
        use std::collections::HashMap;
        // hook (40) <- sh (30) <- agy (20) <- aas (10) <- launchd (1)
        let table: HashMap<u32, (Option<u32>, Vec<String>)> = [
            (40, (Some(30), argv(&["tend", "hook", "agy"]))),
            (
                30,
                (
                    Some(20),
                    argv(&["sh", "-c", "tend hook agy --event pre_tool_use"]),
                ),
            ),
            (
                20,
                (Some(10), argv(&["agy", "--mode", "plan", "-i", "review"])),
            ),
            (
                10,
                (
                    Some(1),
                    argv(&["aas", "e", "x@agy", "--", "--mode", "auto"]),
                ),
            ),
        ]
        .into();
        let lookup = |pid| table.get(&pid).cloned();
        assert!(read_only_agy_above(40, lookup));

        let mut auto = table.clone();
        auto.insert(20, (Some(10), argv(&["agy", "--mode", "auto"])));
        assert!(!read_only_agy_above(40, |pid| auto.get(&pid).cloned()));

        // No agy above: a hook run by hand.
        let mut none = table.clone();
        none.remove(&20);
        assert!(!read_only_agy_above(40, |pid| none.get(&pid).cloned()));
        // A loop ends the walk.
        let looped: HashMap<u32, (Option<u32>, Vec<String>)> =
            [(5, (Some(5), argv(&["tend"])))].into();
        assert!(!read_only_agy_above(5, |pid| looped.get(&pid).cloned()));
    }

    fn allowed(command: &str) -> bool {
        classify_command(command).is_ok()
    }

    #[test]
    fn read_only_commands_are_allowed() {
        for command in [
            "git diff",
            "git diff --stat && echo \"--- SHOW STAT ---\" && git show --stat a5805c9",
            "pwd && git diff --stat",
            "git status --short; git log --oneline -20",
            "git -C /tmp/repo --no-pager log -p -- src/main.rs",
            "git branch",
            "git branch -a -vv",
            "git branch --list 'fix/*'",
            "git branch --contains HEAD",
            "git tag",
            "git tag -l 'v0.10.*' --sort=-v:refname",
            "git worktree list --porcelain",
            "git remote -v",
            "git config --get remote.origin.url",
            "git config --list --show-origin",
            "git stash list",
            "git merge-base HEAD origin/main",
            "git ls-files | wc -l",
            "git grep -n 'fn main' -- '*.rs'",
            "rg -n 'TODO|FIXME' crates/ 2>/dev/null | head -50",
            "rg foo >/dev/null 2>&1 || echo missing",
            "grep -rn hello . | sort | uniq -c",
            "find . -name '*.rs' -type f | head",
            "fd -e rs src",
            "sed -n '10,40p' src/lib.rs",
            "sed -n -e 1p -e '$p' Cargo.toml",
            "cat Cargo.toml | jq . 2>/dev/null; ls -la",
            "cd /tmp/repo && git log -1",
            "wc -l < src/lib.rs",
            "tail -n 20 log.txt\nhead -5 README.md",
            "git log --format='%h %s' -5 # newest first",
            "diff a.txt b.txt; stat a.txt; du -sh .; tree -L 2",
            "which agy && date +%Y-%m-%d",
            "echo $HOME ${PWD}",
        ] {
            assert!(
                allowed(command),
                "should allow: {command} ({:?})",
                classify_command(command)
            );
        }
    }

    #[test]
    fn commands_that_may_change_state_are_denied() {
        for command in [
            "git branch -D x",
            "git branch -d old",
            "git branch new-branch",
            "git branch -m a b",
            "git branch --contains HEAD -D x",
            "git tag v1.0",
            "git tag -d v1.0",
            "git push",
            "git commit -am test",
            "git checkout main",
            "git stash",
            "git stash pop",
            "git worktree add ../x",
            "git remote add up url",
            "git config user.name x",
            "git config --get a --unset b",
            "git -c core.pager='sh -c x' log",
            "git diff --output=patch.txt",
            "git diff --ext-diff",
            "git grep -O foo",
            "git reflog expire --all",
            "find . -delete",
            "find . -name '*.tmp' -exec rm {} \\;",
            "fd -x rm",
            "cat a > b",
            "cat a >> b",
            "echo hi >| b",
            "echo x &> out.log",
            "git diff | tee x",
            "rg foo $(rm x)",
            "rg foo \"$(rm x)\"",
            "rg foo `rm x`",
            "sed -i 's/a/b/' f",
            "sed -i.bak -n 1p f",
            "sed -n 'w out' f",
            "sed 's/a/b/' f",
            "sed -n '1e rm x' f",
            "sort -o out in",
            "uniq in out",
            "rg --pre ./x foo",
            "date -s 2020-01-01",
            "awk '{print > \"f\"}' a",
            "python3 -c 'import os; print(os.listdir())'",
            "python3 -c '\nimport json\nprint(1)\n'",
            "node -e 'console.log(1)'",
            "./script.sh",
            "/bin/rm x",
            "rm -rf build",
            "npm test",
            "cargo build",
            "FOO=1 git log",
            "(cd x && rm y)",
            "cat <<EOF > f\nhi\nEOF",
            "diff <(ls a) <(ls b)",
            "git status\nrm -rf target",
            "git log &&\ngit push",
            "touch x",
            "mkdir y",
            "echo 'unterminated",
        ] {
            assert!(!allowed(command), "should deny: {command}");
        }
    }

    #[test]
    fn shell_expansions_cannot_smuggle_a_writing_option() {
        // Each of these runs a program or writes a file in bash or zsh
        // (checked live) while its words, read literally, look harmless.
        for command in [
            "git diff ${u:---output=/tmp/x}",
            "git diff \"${u:---output=/tmp/x}\"",
            "git diff {--output=/tmp/x,HEAD}",
            "git diff $'--output=/tmp/x'",
            "git diff $\"--output=/tmp/x\"",
            "git diff $X",
            "find . {-delete,}",
            "find . *",
            "git diff \"--out\\\nput=/tmp/x\"",
            "echo \"${(e):-\\$(touch /tmp/x)}\"",
            "echo \"${x:=\\$(touch /tmp/x)}\" \"${x@P}\"",
            "echo $[1]",
            "printf -v 'a[$(touch /tmp/x)]' x",
            "printf $'-v' 'a[$(touch /tmp/x)]' x",
            "test -v 'a[$(touch /tmp/x)]'",
            "$'rm' x",
            "git log !$",
            "echo hi # ; touch /tmp/x",
            "git log -1 # '\n' ; touch /tmp/x",
        ] {
            assert!(!allowed(command), "should deny: {command}");
        }
        for command in [
            "echo $HOME ${PWD} \"$USER\"",
            "git log @{u}.. --oneline",
            "git reflog show HEAD@{1}",
            "git log -- src/*.rs",
            "ls *.rs",
            "test -f Cargo.toml && echo yes",
            "printf '%s\\n' a b",
            "git log -5 # newest first",
            "test -d src || echo different",
        ] {
            assert!(
                allowed(command),
                "should allow: {command} ({:?})",
                classify_command(command)
            );
        }
    }

    #[test]
    fn abbreviated_and_clustered_writing_options_are_denied() {
        for command in [
            "sort --out=/tmp/x in",
            "sort -S 1 --compress-program=sh in",
            "sort --compress=sh in",
            "git grep --open-files-in-pager='touch /tmp/x' a",
            "git grep --open-fil='touch /tmp/x' a",
            "git grep -nO'touch /tmp/x' a",
            "git ls-remote --upload-pack='touch /tmp/x' .",
            "git ls-remote --upl='touch /tmp/x' .",
            "git ls-remote --exec='touch /tmp/x' .",
            "git ls-remote -qu 'touch /tmp/x' .",
            "git diff --ext",
            "git reflog write HEAD a b msg",
            "tree -ao out",
            "tree -R -L 1 -H .",
            "file --comp m",
        ] {
            assert!(!allowed(command), "should deny: {command}");
        }
        for command in [
            "git log --oneline --exit-code",
            "git ls-remote --heads origin",
            "git ls-files --exclude-standard -o",
            "sort -rn",
            "tree -L 2 -a",
        ] {
            assert!(
                allowed(command),
                "should allow: {command} ({:?})",
                classify_command(command)
            );
        }
    }

    #[test]
    fn second_review_bypasses_are_denied() {
        // Each of these wrote a file or ran a command in bash or zsh
        // (checked live).
        for command in [
            // `\'` inside `$'…'` does not end it, so the rest is code.
            "echo $'\\'' ; touch /tmp/x ; echo \\'",
            "echo $'\\'' ; touch /tmp/x ; echo $'\\''",
            // zsh evaluates a numeric conversion's argument as arithmetic.
            "printf '%d' 'path[$(touch /tmp/x)]'",
            "printf -- '%5.1f' 'path[$(touch /tmp/x)]'",
            "printf '%*s' 'path[$(touch /tmp/x)]' x",
            "printf '%(%F)T'",
            // A dashed second file is uniq's output.
            "uniq -- -a /tmp/x",
            "uniq /etc/hosts -x",
            "uniq -c in -- out",
            // A get/list word as a value: these set config or write a file.
            "git config core.x -- --get",
            "git config core.y list",
            "git config --file=/tmp/x a.b get",
            "git config --file --get a.b v",
            "rg --hostname-bin=/bin/sh --hyperlink-format=default x",
            "rg --hostname-bin /bin/sh x",
        ] {
            assert!(!allowed(command), "should deny: {command}");
        }
        for command in [
            "echo $'a\\tb'",
            "printf '%s\\n' a b",
            "printf -- '%-10s|%5s %%\\n' a b",
            "printf '%1$s %b %c %q' a b c d",
            "uniq -c in",
            "uniq in",
            "sort f | uniq -c",
            "git config --get remote.origin.url",
            "git config --global --get user.name",
            "git config --list --show-origin",
            "git config get user.name",
            "git config list",
            "rg --pre-glob '*.gz' x",
        ] {
            assert!(
                allowed(command),
                "should allow: {command} ({:?})",
                classify_command(command)
            );
        }
    }

    #[test]
    fn manage_task_only_lists_and_reads_status() {
        let task = |args: Value| decide(&payload("manage_task", args));
        for args in [
            serde_json::json!({ "Action": "list" }),
            serde_json::json!({ "Action": "status", "TaskId": "t1" }),
            serde_json::json!({ "Action": "ACTION_STATUS", "TaskId": "t1" }),
        ] {
            assert_eq!(task(args.clone()), Decision::Allow, "{args}");
        }
        // Typing into a task drives it (a pager's `!cmd`).
        for args in [
            serde_json::json!({ "Action": "send_input", "TaskId": "t1", "Input": "!touch /tmp/x\n" }),
            serde_json::json!({ "Action": "kill", "TaskId": "t1" }),
            serde_json::json!({}),
        ] {
            assert!(matches!(task(args.clone()), Decision::Deny(_)), "{args}");
        }
    }

    #[test]
    fn writes_stay_plain_files_directly_in_the_artifact_directory() {
        let dir = "/home/u/.gemini/antigravity-cli/brain/c";
        let write = |args: Value| decide(&payload("write_file", args));
        assert_eq!(
            write(serde_json::json!({ "Path": format!("{dir}/task.md") })),
            Decision::Allow
        );
        // A git directory built there would run code on `git -C … status`.
        for path in [
            format!("{dir}/r/config"),
            format!("{dir}/r/objects/x"),
            format!("{dir}/.git"),
            format!("{dir}/.gitattributes"),
            // `HEAD` + `commondir` make the directory a git directory whose
            // `config.worktree` git reads.
            format!("{dir}/HEAD"),
            format!("{dir}/commondir"),
            format!("{dir}/head"),
            dir.to_string(),
        ] {
            assert!(
                matches!(
                    write(serde_json::json!({ "Path": path })),
                    Decision::Deny(_)
                ),
                "{path}"
            );
        }
        // A harmless `Path` cannot vouch for a `TargetFile` elsewhere.
        assert!(matches!(
            decide(&payload(
                "replace_file_content",
                serde_json::json!({ "Path": format!("{dir}/a.md"), "TargetFile": "/repo/src/main.rs" }),
            )),
            Decision::Deny(_)
        ));
        assert!(matches!(
            write(serde_json::json!({ "Path": ["/repo/x"] })),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn tend_mcp_tools_that_drive_agents_are_denied() {
        let call = |tool: &str, arguments: Value| {
            decide(&payload(
                "call_mcp_tool",
                serde_json::json!({ "ServerName": "tend", "ToolName": tool, "Arguments": arguments }),
            ))
        };
        for (tool, arguments) in [
            (
                "tend_start_agent",
                serde_json::json!({ "brief": "rm -rf ." }),
            ),
            ("tend_start_work", serde_json::json!({})),
            (
                "tend_send_prompt",
                serde_json::json!({ "pane": "%1", "text": "x" }),
            ),
            ("tend_swap_account", serde_json::json!({})),
            (
                "tend_manage_tmux",
                serde_json::json!({ "action": "terminate_agent" }),
            ),
            ("tend_manage_tmux", serde_json::json!({})),
            ("tend_work_queue", serde_json::json!({ "action": "add" })),
            (
                "tend_call_peer",
                serde_json::json!({ "intent": "task", "execute": true }),
            ),
            ("tend_dispatch_work", serde_json::json!({})),
            ("", serde_json::json!({})),
        ] {
            assert!(
                matches!(call(tool, arguments), Decision::Deny(_)),
                "{tool} must be denied"
            );
        }
        for (tool, arguments) in [
            ("tend_reply", serde_json::json!({})),
            ("tend_file_result", serde_json::json!({})),
            ("tend_status", serde_json::json!({})),
            (
                "tend_manage_tmux",
                serde_json::json!({ "action": "list_work" }),
            ),
            (
                "tend_manage_tmux",
                serde_json::json!("{\"action\":\"show_work\"}"),
            ),
            ("tend_call_peer", serde_json::json!({ "intent": "review" })),
        ] {
            assert_eq!(call(tool, arguments), Decision::Allow, "{tool}");
        }
        assert!(matches!(
            decide(&payload(
                "call_mcp_tool",
                serde_json::json!({ "ServerName": "tend-evil", "ToolName": "tend_reply" }),
            )),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn quotes_keep_operators_literal() {
        // A quoted pipe or semicolon is a pattern, not a separator.
        assert!(allowed("rg 'a|b;c' src"));
        assert!(allowed("grep -E \"x && y\" f"));
        // Single quotes make `$(` literal; double quotes do not.
        assert!(allowed("rg '\\$\\(' f"));
        assert!(!allowed("echo \"$(id)\""));
        // A quoted `>` is text.
        assert!(allowed("echo 'a > b'"));
    }

    fn payload(tool: &str, args: Value) -> String {
        serde_json::json!({
            "toolCall": { "id": "call_1", "name": tool, "args": args },
            "stepIdx": 3,
            "conversationId": "c",
            "artifactDirectoryPath": "/home/u/.gemini/antigravity-cli/brain/c",
            "hookEventName": "PreToolUse",
            "cwd": "",
        })
        .to_string()
    }

    #[test]
    fn every_tool_call_gets_a_decision() {
        let run = |cmd: &str| {
            decide(&payload(
                "run_command",
                serde_json::json!({ "CommandLine": cmd, "WaitMsBeforeAsync": 5000 }),
            ))
        };
        assert_eq!(run("git diff --stat"), Decision::Allow);
        let Decision::Deny(reason) = run("git commit -am test") else {
            panic!("commit must be denied");
        };
        assert!(reason.starts_with("Tend: this agy session is read-only (--mode plan)"));
        assert!(reason.contains("git commit -am test"), "{reason}");

        let read = payload("read_file", serde_json::json!({ "Path": "/etc/hosts" }));
        assert_eq!(decide(&read), Decision::Allow);
        assert_eq!(
            decide(&payload("update_steps", serde_json::json!({}))),
            Decision::Allow
        );
        assert_eq!(
            decide(&payload(
                "manage_task",
                serde_json::json!({ "Action": "list" })
            )),
            Decision::Allow
        );

        let write = payload(
            "write_file",
            serde_json::json!({ "Path": "/repo/x.txt", "Content": "hi" }),
        );
        assert!(matches!(decide(&write), Decision::Deny(_)));
        let edit = payload(
            "edit_file",
            serde_json::json!({ "Path": "/repo/a.txt", "Target": "a", "Replacement": "b" }),
        );
        assert!(matches!(decide(&edit), Decision::Deny(_)));
        // Plan mode keeps its own plan in the artifact directory.
        let plan = payload(
            "write_file",
            serde_json::json!({ "Path": "/home/u/.gemini/antigravity-cli/brain/c/plan.md" }),
        );
        assert_eq!(decide(&plan), Decision::Allow);
        let escape = payload(
            "write_file",
            serde_json::json!({ "Path": "/home/u/.gemini/antigravity-cli/brain/c/../../x" }),
        );
        assert!(matches!(decide(&escape), Decision::Deny(_)));
    }

    #[test]
    fn only_tends_mcp_server_and_known_readers_pass() {
        let tend = payload(
            "call_mcp_tool",
            serde_json::json!({ "ServerName": "tend", "ToolName": "tend_reply", "Arguments": {} }),
        );
        assert_eq!(decide(&tend), Decision::Allow);
        let other = payload(
            "call_mcp_tool",
            serde_json::json!({ "ServerName": "github", "ToolName": "create_issue" }),
        );
        assert!(matches!(decide(&other), Decision::Deny(_)));

        assert!(matches!(
            decide(&payload("invoke_subagent", serde_json::json!({}))),
            Decision::Deny(_)
        ));
        assert!(matches!(
            decide(&payload("browser_click_element", serde_json::json!({}))),
            Decision::Deny(_)
        ));
        assert!(matches!(decide("not json"), Decision::Deny(_)));
        assert!(matches!(
            decide(&payload("run_command", serde_json::json!({}))),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn the_reply_is_the_strict_pre_tool_use_shape() {
        let allow: Value = serde_json::from_str(&Decision::Allow.to_json()).unwrap();
        assert_eq!(allow, serde_json::json!({ "decision": "auto_approve" }));
        let deny: Value = serde_json::from_str(&Decision::Deny("no".into()).to_json()).unwrap();
        assert_eq!(
            deny,
            serde_json::json!({ "decision": "deny", "reason": "no" })
        );
    }
}
