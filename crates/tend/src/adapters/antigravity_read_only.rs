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
//!   plan there); Tend's own reporting MCP tools are allowed (a reviewer
//!   reports through them); every other tool is denied.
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
        let base = [
            args["Cwd"].as_str(),
            value["cwd"].as_str(),
            value["workspacePaths"][0].as_str(),
        ]
        .into_iter()
        .flatten()
        .map(Path::new)
        .find(|dir| dir.is_absolute());
        let checked = classify_command(command).and_then(|()| {
            lex(command)
                .map_err(|what| format!("`{}` uses {what}", clip(command)))
                .and_then(|segments| git_dirs_are_plain(&segments, base, is_git_dir_inside))
        });
        return match checked {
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
                "{READ_ONLY}; Tend's `{name}` is not one of its reporting tools (tend_reply, \
                 tend_update_request, tend_inbox, tend_wait, tend_status, tend_guide, \
                 tend_file_result, tend_request_attention without host/pane/spawn). Report \
                 what you found with tend_reply or tend_file_result instead."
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

/// The most directories one command line may make Tend consider.
const MAX_DIRS: usize = 64;

/// Whether every directory `git` could run in on this command line — the
/// call's `Cwd` (`base`), each `cd` target, each `-C` — stays clear of a git
/// directory Tend cannot vouch for ([`is_git_dir_inside`]).
///
/// A reviewed tree can carry a bare repository as plain tracked files
/// (`fx/evil.git/{HEAD,config,refs/…}`): git finds it before the real
/// `.git` above it, and its `config` runs code on a read — `core.fsmonitor`
/// on `git status`, `diff.external` on `git diff`, a textconv on `git log
/// -p`. So `git -C fx/evil.git status` and `cd fx/evil.git && git status`
/// are refused, as is any `cd` into one (a shell kept between calls would
/// carry it to the next `git`). A `cd` Tend cannot resolve (`cd -`, a
/// relative one with no known base or under `CDPATH`) makes a later `git`
/// on the line a deny. Every `cd` is resolved from every directory seen so
/// far, since one inside a pipeline or after a failing command may not
/// take effect.
fn git_dirs_are_plain(
    segments: &[Vec<String>],
    base: Option<&Path>,
    git_dir_inside: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    use std::path::PathBuf;
    let cdpath = std::env::var_os("CDPATH").is_some_and(|v| !v.is_empty());
    let mut seen: Vec<Option<PathBuf>> = vec![base.map(Path::to_path_buf)];
    let resolve = |from: &Option<PathBuf>, to: &str| -> Option<PathBuf> {
        let to = Path::new(to);
        if to.is_absolute() {
            Some(to.to_path_buf())
        } else {
            from.as_ref().map(|from| from.join(to))
        }
    };
    let refuse = |dir: &Path| {
        Err(format!(
            "`{}` is inside a git directory that is not the repository's own `.git` (its \
             config could run code); read its files with cat or rg instead",
            dir.display()
        ))
    };
    for words in segments {
        let Some((program, args)) = words.split_first() else {
            continue;
        };
        match program.as_str() {
            "cd" => {
                let targets: Vec<Option<PathBuf>> = match args.first().map(String::as_str) {
                    None => vec![dirs::home_dir()],
                    Some(to) if to.starts_with(['-', '+']) => vec![None],
                    Some(to) if cdpath && !to.starts_with('.') && !to.starts_with('/') => {
                        vec![None]
                    }
                    Some(to) => seen.iter().map(|from| resolve(from, to)).collect(),
                };
                for target in targets {
                    if let Some(dir) = &target {
                        if git_dir_inside(dir) {
                            return refuse(dir);
                        }
                    }
                    if !seen.contains(&target) {
                        seen.push(target);
                    }
                }
                if seen.len() > MAX_DIRS {
                    return Err("changes directory too many times".into());
                }
            }
            "git" => {
                let mut chain = Vec::new();
                let mut i = 0;
                while let Some(word) = args.get(i) {
                    match word.as_str() {
                        "--no-pager" => i += 1,
                        "-C" => {
                            chain.extend(args.get(i + 1));
                            i += 2;
                        }
                        _ => break,
                    }
                }
                for from in &seen {
                    let dir = chain.iter().fold(from.clone(), |dir, to| resolve(&dir, to));
                    let Some(dir) = dir else {
                        return Err(
                            "runs git where Tend cannot tell the directory; give the command \
                             an absolute Cwd or `git -C <absolute dir>`"
                                .into(),
                        );
                    };
                    if git_dir_inside(&dir) {
                        return refuse(&dir);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether git, run in `dir`, would take a directory other than a work
/// tree's `.git` as its repository: walking up from `dir` as git does, a
/// directory that looks like a git directory (`HEAD` beside `refs`,
/// `objects` or `commondir`) comes before any `.git`. `.git` itself cannot
/// be a tracked file or written by a read-only session, so a `.git` entry
/// ends the walk. A directory that does not exist is fine: neither `cd`
/// nor `git -C` gets into it.
///
/// Both readings of a `..` are checked: the physical one `git -C` takes
/// and the shell's logical one (`cd fx/evil.git/link/..` is `fx/evil.git`
/// to the shell, whatever `link` points at).
fn is_git_dir_inside(dir: &Path) -> bool {
    let mut logical = std::path::PathBuf::new();
    for part in dir.components() {
        match part {
            Component::ParentDir => {
                logical.pop();
            }
            Component::CurDir => {}
            part => logical.push(part),
        }
    }
    [dir, logical.as_path()]
        .iter()
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .any(|dir| git_dir_above(&dir))
}

fn git_dir_above(dir: &Path) -> bool {
    for ancestor in dir.ancestors() {
        if std::fs::symlink_metadata(ancestor.join(".git")).is_ok() {
            return false;
        }
        if std::fs::symlink_metadata(ancestor.join("HEAD")).is_ok()
            && ["refs", "objects", "commondir"]
                .iter()
                .any(|part| std::fs::symlink_metadata(ancestor.join(part)).is_ok())
        {
            return true;
        }
    }
    false
}

/// File names git reads as part of a git directory. A file of one of these
/// names in the artifact directory could help turn it into one.
const GIT_DIR_NAMES: &[&str] = &[
    "HEAD",
    "ORIG_HEAD",
    "FETCH_HEAD",
    "MERGE_HEAD",
    "config",
    "config.worktree",
    "commondir",
    "gitdir",
    "index",
    "packed-refs",
];

/// `path` is a file directly in `dir`, both absolute with no `..` to climb
/// out, whose name does not start with a dot, has an extension (`plan.md`)
/// and is not one git reads in a git directory. Not deeper, not a dotfile
/// and not a bare name: files in subdirectories could build a git directory
/// (`config` with `core.fsmonitor`, `objects/`, `refs/`), and `HEAD` +
/// `commondir` alone make `dir` a git directory sharing a real repository's
/// objects, whose `config.worktree` (read when that repository sets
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
                !name.starts_with('.')
                    && (!cfg!(windows) || !windows_alias(name))
                    && name.rfind('.').is_some_and(|dot| dot > 0)
                    && !GIT_DIR_NAMES
                        .iter()
                        .any(|git| git.eq_ignore_ascii_case(name))
            })
}

/// Whether Windows opens `name` as some other file: it drops trailing dots
/// and spaces (`HEAD.` is `HEAD`), and `:` names a stream of the file before
/// it.
fn windows_alias(name: &str) -> bool {
    name.ends_with(['.', ' ']) || name.contains(':')
}

/// Tend MCP tools a read-only session may call: reading its own inbox,
/// waiting, and reporting. Nothing that starts, stops, types into,
/// re-accounts or messages another agent, or hands anyone a task.
const TEND_READ_TOOLS: &[&str] = &[
    "tend_reply",
    "tend_update_request",
    "tend_inbox",
    "tend_wait",
    "tend_status",
    "tend_guide",
    "tend_file_result",
    "tend_request_attention",
];

fn tend_tool_reads(name: &str, arguments: &Value) -> bool {
    if !TEND_READ_TOOLS.contains(&name) {
        return false;
    }
    if name != "tend_request_attention" {
        return true;
    }
    // agy may pass the arguments as an object or as JSON text.
    let parsed;
    let arguments = match arguments.as_str() {
        Some(text) => {
            let Ok(value) = serde_json::from_str::<Value>(text) else {
                return false;
            };
            parsed = value;
            &parsed
        }
        None => arguments,
    };
    // Asking the person is reporting; naming a host, a pane or something
    // to spawn would route it somewhere else.
    match arguments {
        Value::Null => true,
        Value::Object(fields) => !fields.keys().any(|key| {
            let key = key.to_ascii_lowercase();
            key.contains("host") || key.contains("pane") || key.contains("spawn")
        }),
        _ => false,
    }
}

/// Whether a shell command line only reads. Safe by construction rather
/// than by listing what is dangerous:
///
/// 1. [`lex`] refuses every shell feature that could make the words the
///    program sees differ from the words Tend read — expansions, globs,
///    escapes, subshells, redirections other than a few fixed `/dev/null`
///    ones — so what is checked is what runs.
/// 2. Each command must be on [`read_only`]'s list, and every option it is
///    given must be on that command's own allowlist, spelled exactly (no
///    abbreviations); a word that starts with `-` is always checked as an
///    option, wherever it stands.
///
/// `Err` says why not, for the model to read.
pub fn classify_command(command: &str) -> Result<(), String> {
    let segments = lex(command).map_err(|what| format!("`{}` uses {what}", clip(command)))?;
    if segments.is_empty() {
        return Err("the command line is empty".into());
    }
    for words in &segments {
        if let Err(why) = read_only(words) {
            return Err(format!("`{}` {why}", clip(&words.join(" "))));
        }
    }
    Ok(())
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

/// The only redirections accepted, each a whole word of its own.
const REDIRECTIONS: &[&str] = &["2>/dev/null", ">/dev/null", "2>&1"];

/// Characters a word may hold outside quotes. Everything else — `$`, a
/// backtick, `\`, `{ }`, `( )`, `< >`, `* ? [ ]`, `~`, `#`, `!`, a lone
/// `&`, non-ASCII, control characters — is refused there.
fn bare(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '-' | '_' | '.' | '/' | ':' | ',' | '@' | '+' | '%' | '^' | '='
        )
}

/// Split a command line into its simple commands' words, quotes removed,
/// separated by `&&`, `||`, `;`, `|` and newlines. `Err` names the first
/// shell construct that is refused.
///
/// - Outside quotes only [`bare`] characters, blanks, separators and the
///   [`REDIRECTIONS`] are accepted, and a word may not start with `=`
///   (zsh's `=cmd`) or `^` (a zsh extended-glob negation, which could
///   expand to any file name, an option-like one included).
/// - Single quotes are literal in sh, bash and zsh: anything but `\` (fish
///   reads `\'` there) and control characters may stand inside them. Two
///   single-quoted strings may not touch (`'a''b'` is `a'b` under zsh's
///   `RC_QUOTES`).
/// - Double quotes may not hold `$`, a backtick, `\` or `!` (the only
///   characters a shell still reads there); globs and separators inside
///   them are literal.
fn lex(command: &str) -> Result<Vec<Vec<String>>, String> {
    let chars: Vec<char> = command.chars().collect();
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let end_word = |word: &mut Option<String>, words: &mut Vec<String>| {
        if let Some(w) = word.take() {
            words.push(w);
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if word.is_none() {
            if let Some(len) = redirection_at(&chars, i) {
                i += len;
                continue;
            }
        }
        match c {
            ' ' | '\t' => end_word(&mut word, &mut words),
            '\n' | ';' | '|' | '&' => {
                if c == '&' && next != Some('&') {
                    return Err("`&` other than `&&` (a background job or redirection)".into());
                }
                end_word(&mut word, &mut words);
                if !words.is_empty() {
                    segments.push(std::mem::take(&mut words));
                }
                if (c == '|' && next == Some('|')) || c == '&' {
                    i += 1;
                }
            }
            '\'' => {
                let close = chars[i + 1..]
                    .iter()
                    .position(|ch| *ch == '\'')
                    .map(|n| i + 1 + n)
                    .ok_or("an unterminated quote")?;
                let inner = &chars[i + 1..close];
                if let Some(bad) = inner
                    .iter()
                    .find(|ch| **ch == '\\' || (ch.is_control() && **ch != '\n' && **ch != '\t'))
                {
                    return Err(refused(*bad, "inside single quotes"));
                }
                if chars.get(close + 1) == Some(&'\'') {
                    return Err("two single-quoted strings back to back".into());
                }
                word.get_or_insert_with(String::new).extend(inner);
                i = close;
            }
            '"' => {
                let close = chars[i + 1..]
                    .iter()
                    .position(|ch| *ch == '"')
                    .map(|n| i + 1 + n)
                    .ok_or("an unterminated quote")?;
                let inner = &chars[i + 1..close];
                if let Some(bad) = inner.iter().find(|ch| {
                    matches!(**ch, '$' | '`' | '\\' | '!')
                        || (ch.is_control() && **ch != '\n' && **ch != '\t')
                }) {
                    return Err(refused(*bad, "inside double quotes"));
                }
                word.get_or_insert_with(String::new).extend(inner);
                i = close;
            }
            c if bare(c) => {
                let starts = word.as_deref().is_none_or(str::is_empty);
                if starts && matches!(c, '=' | '^') {
                    return Err(format!("a word starting with `{c}`"));
                }
                word.get_or_insert_with(String::new).push(c);
            }
            c => return Err(refused(c, "outside quotes")),
        }
        i += 1;
    }
    end_word(&mut word, &mut words);
    if !words.is_empty() {
        segments.push(words);
    }
    Ok(segments)
}

/// The length of the [`REDIRECTIONS`] word at `i`, if one starts there and
/// ends at a blank, a separator or the end of the line.
fn redirection_at(chars: &[char], i: usize) -> Option<usize> {
    REDIRECTIONS.iter().find_map(|token| {
        let len = token.chars().count();
        let matches = chars.len() >= i + len && chars[i..i + len].iter().copied().eq(token.chars());
        let ends = chars
            .get(i + len)
            .is_none_or(|c| matches!(c, ' ' | '\t' | '\n' | ';' | '|' | '&'));
        (matches && ends).then_some(len)
    })
}

fn refused(c: char, place: &str) -> String {
    let what = match c {
        '$' => "`$` (expansion)",
        '`' => "a backtick (command substitution)",
        '\\' => "`\\` (an escape)",
        '(' | ')' => "a parenthesis (subshell or substitution)",
        '{' | '}' => "a brace (brace expansion or a group)",
        '<' | '>' => "a redirection other than 2>/dev/null, >/dev/null or 2>&1",
        '*' | '?' | '[' | ']' => "a glob (quote the pattern)",
        '~' => "`~` (tilde expansion; quote it or spell the path out)",
        '#' => "`#` (a comment)",
        '!' => "`!` (history expansion; it is literal only inside single quotes)",
        c if c.is_control() => "a control character",
        c if !c.is_ascii() => "a non-ASCII character (quote it)",
        _ => "a shell character Tend does not accept",
    };
    format!("{what} {place}")
}

/// What one command accepts. Every word starting with `-` must be one of
/// these options, spelled exactly; any other word is a positional.
#[derive(Default)]
struct Options {
    /// Whole words accepted as they are: `--stat`, `-vv`, `-uno`.
    flags: &'static [&'static [&'static str]],
    /// Letters that may stand alone or be bundled (`-la`).
    short: &'static str,
    /// Letters that take a value, attached (`-n5`) when [`Self::attached`]
    /// or as the next word (`-n 5`).
    short_valued: &'static str,
    /// Long options that take a value as `--name=value`.
    long_eq: &'static [&'static [&'static str]],
    /// Long options that take a value as the next word as well.
    long_sep: &'static [&'static str],
    /// Long options whose value, when the next word is not an option, is
    /// that word (git's `--contains [<commit>]`).
    long_optional: &'static [&'static str],
    /// Long options that take two values (`jq --arg name value`).
    long_pair: &'static [&'static str],
    /// `-<N>` is a count (`head -5`, `git log -3`).
    numeric: bool,
    /// Whether a short option's value may be attached (`-n5`). tree before
    /// 2.0 reads a value from the next word and the rest of the cluster as
    /// more options (`-Io x y` is `-I x -o y`), so it may not.
    attached: bool,
}

impl Options {
    /// The positionals of `args`, or which option is not accepted. A
    /// separate value never starts with `-`, so a word a program may read
    /// as an option is always checked as one. After `--` no word may start
    /// with `-` either: a program that does not know `--` would read it as
    /// an option, one that does as an operand (`uniq -- -c out`).
    fn parse<'w>(&self, args: &[&'w str]) -> Result<Vec<&'w str>, String> {
        let mut positionals = Vec::new();
        let mut ended = false;
        let mut i = 0;
        // The word at `i` as `option`'s value; `i` moves past it.
        let value = |i: &mut usize, option: &str| -> Result<(), String> {
            let word = args.get(*i);
            *i += 1;
            match word {
                Some(v) if !v.starts_with('-') => Ok(()),
                Some(v) => Err(format!(
                    "gives `{option}` the value `{v}`, which reads like an option"
                )),
                None => Err(format!("gives `{option}` no value")),
            }
        };
        while let Some(&a) = args.get(i) {
            i += 1;
            if !a.starts_with('-') || a == "-" {
                positionals.push(a);
                continue;
            }
            if ended {
                return Err(format!("passes `{a}` after `--`; drop the leading `-`"));
            }
            if a == "--" {
                ended = true;
                continue;
            }
            if self.flags.iter().any(|set| set.contains(&a)) {
                continue;
            }
            let unknown = || {
                Err(format!(
                    "uses option `{a}`, which is not on its read-only list"
                ))
            };
            if let Some(long) = a.strip_prefix("--") {
                if let Some((name, _)) = long.split_once('=') {
                    let name = format!("--{name}");
                    if self.long_eq.iter().any(|set| set.contains(&name.as_str())) {
                        continue;
                    }
                } else if self.long_sep.contains(&a) {
                    value(&mut i, a)?;
                    continue;
                } else if self.long_pair.contains(&a) {
                    value(&mut i, a)?;
                    value(&mut i, a)?;
                    continue;
                } else if self.long_optional.contains(&a) {
                    if args.get(i).is_some_and(|next| !next.starts_with('-')) {
                        i += 1;
                    }
                    continue;
                }
                return unknown();
            }
            let cluster = &a[1..];
            if self.numeric && cluster.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let first = cluster.chars().next().unwrap_or('-');
            if self.short_valued.contains(first) {
                if cluster.len() == first.len_utf8() {
                    value(&mut i, a)?;
                    continue;
                }
                if self.attached {
                    continue;
                }
            } else if cluster.chars().all(|c| self.short.contains(c)) {
                continue;
            }
            return unknown();
        }
        Ok(positionals)
    }
}

/// How many positionals a command takes.
fn count(positionals: &[&str], min: usize, max: usize) -> Result<(), String> {
    let n = positionals.len();
    if n < min {
        Err(format!("needs at least {min} argument(s)"))
    } else if n > max {
        Err(format!("takes at most {max} argument(s) here"))
    } else {
        Ok(())
    }
}

const ANY: usize = usize::MAX;

/// Why one simple command may change state, or `Ok` when it only reads.
// One arm per allowed command, each its whole allowlist: kept together so
// the list reads as the policy.
#[allow(clippy::too_many_lines)]
fn read_only(words: &[String]) -> Result<(), String> {
    let Some(program) = words.first() else {
        return Ok(());
    };
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let args = args.as_slice();
    let program = program.as_str();
    if program.contains('/') {
        return Err("runs a program by path, which Tend cannot check is read-only".into());
    }
    if program.contains('=') {
        return Err("sets an environment variable; run the command without it".into());
    }
    let parse = |options: Options, min: usize, max: usize| {
        let positionals = options.parse(args)?;
        count(&positionals, min, max)
    };
    let o = || Options {
        attached: true,
        ..Options::default()
    };
    match program {
        "git" => git(args),
        "sed" => sed(args),
        "find" => find(args),
        // echo prints its words and nothing else.
        "echo" => Ok(()),
        "true" => count(args, 0, 0),
        "pwd" => parse(Options { short: "LP", ..o() }, 0, 0),
        "cd" => parse(o(), 0, 1),
        "date" => match args {
            [] => Ok(()),
            [format] if format.starts_with('+') => Ok(()),
            _ => Err("may set the clock; only `date` or `date +FORMAT` is allowed".into()),
        },
        "ls" => parse(
            Options {
                short: "1aAdFhilLnprRStuUcgGo",
                ..o()
            },
            0,
            ANY,
        ),
        "cat" => parse(
            Options {
                short: "nbsAvET",
                ..o()
            },
            0,
            ANY,
        ),
        "head" | "tail" => {
            let files = Options {
                short_valued: "nc",
                numeric: true,
                ..o()
            }
            .parse(args)?;
            // A `+5f` operand is the obsolete `-n +5 -f` to BSD tail.
            if files.iter().any(|f| f.starts_with('+')) {
                Err("passes a `+` word, which tail reads as an obsolete option".into())
            } else {
                Ok(())
            }
        }
        "wc" => parse(
            Options {
                short: "lcwm",
                ..o()
            },
            0,
            ANY,
        ),
        "grep" => parse(
            Options {
                short: "nirRlLcvwEFohHsqxI",
                short_valued: "ABCem",
                long_eq: &[&["--include", "--exclude", "--exclude-dir", "--color"]],
                ..o()
            },
            1,
            ANY,
        ),
        "rg" => parse(
            Options {
                short: "nilcwFSuoLsxvqN",
                short_valued: "ABCegtTmdM",
                flags: &[&[
                    "--files",
                    "--hidden",
                    "--no-ignore",
                    "--no-heading",
                    "--heading",
                    "--files-with-matches",
                    "--count",
                    "--fixed-strings",
                    "--ignore-case",
                    "--smart-case",
                    "--line-number",
                    "--word-regexp",
                    "--only-matching",
                    "--follow",
                    "--no-messages",
                    "--column",
                ]],
                long_eq: &[&[
                    "--glob",
                    "--iglob",
                    "--type",
                    "--type-not",
                    "--max-count",
                    "--max-depth",
                    "--sort",
                    "--sortr",
                    "--context",
                    "--before-context",
                    "--after-context",
                    "--color",
                ]],
                long_sep: &["--glob", "--iglob", "--type", "--max-depth", "--sort"],
                ..o()
            },
            0,
            ANY,
        ),
        "sort" => parse(
            Options {
                short: "nrufbhV",
                short_valued: "kt",
                ..o()
            },
            0,
            ANY,
        ),
        "uniq" => uniq(args),
        "cut" => parse(
            Options {
                short_valued: "dfcb",
                ..o()
            },
            0,
            ANY,
        ),
        "tr" => parse(
            Options {
                short: "dsc",
                ..o()
            },
            1,
            2,
        ),
        "jq" => parse(
            Options {
                short: "rcesSnjC",
                flags: &[&[
                    "--raw-output",
                    "--compact-output",
                    "--slurp",
                    "--sort-keys",
                    "--exit-status",
                    "--null-input",
                    "--tab",
                ]],
                long_pair: &["--arg"],
                ..o()
            },
            0,
            ANY,
        ),
        "diff" => parse(
            Options {
                short: "urq",
                ..o()
            },
            2,
            2,
        ),
        "stat" => parse(
            Options {
                short: "L",
                short_valued: "cf",
                ..o()
            },
            1,
            ANY,
        ),
        "du" => parse(
            Options {
                short: "shakc",
                short_valued: "d",
                ..o()
            },
            0,
            ANY,
        ),
        "file" | "dirname" => parse(o(), 1, ANY),
        "which" => parse(Options { short: "as", ..o() }, 1, ANY),
        "basename" => parse(o(), 1, 2),
        "nl" => parse(
            Options {
                short_valued: "bnw",
                ..o()
            },
            0,
            ANY,
        ),
        "tree" => parse(
            Options {
                short: "ad",
                short_valued: "LI",
                attached: false,
                ..Options::default()
            },
            0,
            ANY,
        ),
        "printf" => Err(
            "is not allowed: zsh evaluates a numeric argument as arithmetic, which can run \
             code; use echo"
                .into(),
        ),
        "python" | "python3" | "node" | "ruby" | "perl" | "bash" | "sh" | "zsh" | "deno"
        | "bun" | "awk" | "gawk" | "osascript" | "env" | "xargs" => Err(
            "runs other code, which Tend cannot check is read-only; use cat, jq, rg or \
             sed -n to read files instead"
                .into(),
        ),
        _ => Err("is not a command Tend knows to be read-only".into()),
    }
}

/// `uniq` with at most one file, as the last word: a second operand is its
/// output file, and BSD `uniq` reads every word after the first file as an
/// operand (`uniq in -c` writes `-c`).
fn uniq(args: &[&str]) -> Result<(), String> {
    let options = Options {
        short: "cdui",
        attached: true,
        ..Options::default()
    };
    let positionals = options.parse(args)?;
    count(&positionals, 0, 1)?;
    match positionals.first() {
        Some(file) if args.last() != Some(file) || args.contains(&"--") => {
            Err("may take a second word as its output file; give the file last".into())
        }
        _ => Ok(()),
    }
}

/// `sed` only as a line printer: `sed -n 'N,Mp' file…`. Any other script
/// can write (`w`), run (`e`) or edit in place.
fn sed(args: &[&str]) -> Result<(), String> {
    let prints = |script: &str| {
        let Some(range) = script.strip_suffix('p') else {
            return false;
        };
        let number = |a: &str| !a.is_empty() && a.chars().all(|c| c.is_ascii_digit());
        match range.split_once(',') {
            Some((from, to)) => number(from) && number(to),
            None => number(range),
        }
    };
    match args {
        ["-n", script, files @ ..]
            if prints(script) && files.iter().all(|f| !f.starts_with('-')) =>
        {
            Ok(())
        }
        _ => Err("is not a plain `sed -n 'N,Mp' file` line print".into()),
    }
}

/// `find` with paths, then only testing predicates: nothing that runs,
/// deletes or writes (`-exec`, `-delete`, `-fprint`, …).
fn find(args: &[&str]) -> Result<(), String> {
    const FLAGS: &[&str] = &["-print", "-print0", "-not", "-o", "-a"];
    const VALUED: &[&str] = &[
        "-name",
        "-iname",
        "-path",
        "-ipath",
        "-type",
        "-maxdepth",
        "-mindepth",
        "-newer",
        "-size",
        "-mtime",
    ];
    let start = args
        .iter()
        .position(|a| a.starts_with('-'))
        .unwrap_or(args.len());
    let mut it = args[start..].iter();
    while let Some(a) = it.next() {
        if FLAGS.contains(a) {
            continue;
        }
        if !VALUED.contains(a) {
            return Err(format!(
                "uses find `{a}`, which is not on its read-only list"
            ));
        }
        let Some(value) = it.next() else {
            return Err(format!("gives find `{a}` no value"));
        };
        // `-size -10k`, `-mtime +7`: a signed number is the only value that
        // may start with `-`.
        let signed = |v: &str| {
            let digits = v.trim_start_matches(['-', '+']);
            let digits = digits.trim_end_matches(|c: char| c.is_ascii_alphabetic());
            v.len() - digits.len() <= 2
                && !digits.is_empty()
                && digits.chars().all(|c| c.is_ascii_digit())
        };
        if value.starts_with('-') && !(matches!(*a, "-size" | "-mtime") && signed(value)) {
            return Err(format!(
                "gives find `{a}` the value `{value}`, which reads like an option"
            ));
        }
    }
    Ok(())
}

/// Options of git's diff output, shared by `diff`, `show` and `log`.
const GIT_DIFF_FLAGS: &[&str] = &[
    "-p",
    "-u",
    "--patch",
    "-s",
    "--no-patch",
    "--raw",
    "--stat",
    "--shortstat",
    "--numstat",
    "--name-only",
    "--name-status",
    "--summary",
    "--compact-summary",
    "--dirstat",
    "--cached",
    "--staged",
    "--color",
    "--no-color",
    "-w",
    "-b",
    "--ignore-all-space",
    "--ignore-space-change",
    "--ignore-blank-lines",
    "--word-diff",
    "--color-words",
    "--minimal",
    "--patience",
    "--histogram",
    "-R",
    "--exit-code",
    "--quiet",
    "--check",
    "--full-index",
    "--no-renames",
    "-M",
    "--find-renames",
    "--relative",
    "--no-prefix",
    "--abbrev",
    "-z",
    "-W",
    "--function-context",
    "--merge-base",
    "--pickaxe-all",
    "--pickaxe-regex",
    "--no-ext-diff",
    "--no-textconv",
];

const GIT_DIFF_EQ: &[&str] = &[
    "--stat",
    "--diff-filter",
    "--unified",
    "--color",
    "--word-diff",
    "--relative",
    "--abbrev",
    "--find-renames",
    "--dirstat",
    "--diff-algorithm",
];

/// Options of git's revision walk and log formatting.
const GIT_LOG_FLAGS: &[&str] = &[
    "--oneline",
    "--graph",
    "--decorate",
    "--no-decorate",
    "--all",
    "--pretty",
    "--follow",
    "--first-parent",
    "--reverse",
    "--no-merges",
    "--merges",
    "--abbrev-commit",
    "--no-abbrev-commit",
    "--branches",
    "--tags",
    "--remotes",
    "--left-right",
    "--cherry-pick",
    "--cherry-mark",
    "--cherry",
    "--boundary",
    "--ancestry-path",
    "--simplify-by-decoration",
    "--topo-order",
    "--date-order",
    "--author-date-order",
    "--source",
    "--full-history",
    "--no-walk",
    "--regexp-ignore-case",
    "--extended-regexp",
    "--fixed-strings",
    "--all-match",
    "--invert-grep",
    "--parents",
    "--children",
    "--mailmap",
    "--use-mailmap",
    "--relative-date",
];

const GIT_LOG_EQ: &[&str] = &[
    "--decorate",
    "--format",
    "--pretty",
    "--since",
    "--until",
    "--after",
    "--before",
    "--author",
    "--committer",
    "--grep",
    "--date",
    "--max-count",
    "--skip",
    "--branches",
    "--tags",
    "--remotes",
    "--exclude",
];

fn git_log() -> Options {
    Options {
        flags: &[GIT_DIFF_FLAGS, GIT_LOG_FLAGS],
        short: "pusRbwzWMiEF",
        short_valued: "nSGU",
        long_eq: &[GIT_DIFF_EQ, GIT_LOG_EQ],
        numeric: true,
        attached: true,
        ..Options::default()
    }
}

/// `git` with only `-C <dir>` and `--no-pager` before a reading
/// subcommand, each with its own option allowlist. `-c`, `--output`,
/// `--ext-diff`, `--textconv`, `-O`, `--open-files-in-pager`, `--exec`,
/// `--upload-pack` are in none of them.
#[allow(clippy::too_many_lines)]
fn git(args: &[&str]) -> Result<(), String> {
    let mut i = 0;
    loop {
        match args.get(i).copied() {
            Some("--no-pager") => i += 1,
            Some("-C") => match args.get(i + 1) {
                Some(dir) if !dir.starts_with('-') => i += 2,
                _ => return Err("gives git `-C` no directory".into()),
            },
            Some(a) if a.starts_with('-') => {
                return Err(format!(
                    "uses git option `{a}`; only `-C <dir>` and `--no-pager` are allowed before \
                     the subcommand"
                ));
            }
            Some(_) => break,
            None => return Err("names no git subcommand".into()),
        }
    }
    let sub = args[i];
    let rest = &args[i + 1..];
    let o = |options: Options| options.parse(rest).map(drop);
    let base = || Options {
        attached: true,
        ..Options::default()
    };
    let result = match sub {
        "log" | "show" => o(git_log()),
        "diff" => o(Options {
            flags: &[GIT_DIFF_FLAGS],
            short: "pusRbwzWM",
            short_valued: "SGU",
            long_eq: &[GIT_DIFF_EQ],
            ..base()
        }),
        "rev-list" => o(Options {
            flags: &[GIT_LOG_FLAGS, &["--count", "--objects"]],
            short_valued: "n",
            long_eq: &[GIT_LOG_EQ],
            numeric: true,
            ..base()
        }),
        "status" => o(Options {
            flags: &[&[
                "--short",
                "--branch",
                "--porcelain",
                "--porcelain=v1",
                "--porcelain=v2",
                "--long",
                "-u",
                "-uno",
                "-unormal",
                "-uall",
                "--ignored",
                "--show-stash",
                "--ahead-behind",
                "--no-ahead-behind",
                "--no-renames",
                "--find-renames",
            ]],
            short: "sbvz",
            long_eq: &[&["--untracked-files", "--ignored", "--find-renames"]],
            ..base()
        }),
        "rev-parse" => o(Options {
            flags: &[&[
                "--show-toplevel",
                "--abbrev-ref",
                "--short",
                "--verify",
                "--quiet",
                "--git-dir",
                "--git-common-dir",
                "--absolute-git-dir",
                "--is-inside-work-tree",
                "--is-bare-repository",
                "--show-prefix",
                "--show-cdup",
                "--symbolic-full-name",
                "--show-superproject-working-tree",
                "--all",
                "--branches",
                "--tags",
            ]],
            short: "q",
            long_eq: &[&["--short", "--abbrev-ref"]],
            ..base()
        }),
        "merge-base" => o(Options {
            flags: &[&[
                "--is-ancestor",
                "--all",
                "--octopus",
                "--fork-point",
                "--independent",
            ]],
            short: "a",
            ..base()
        }),
        "ls-files" => o(Options {
            flags: &[&[
                "--cached",
                "--deleted",
                "--modified",
                "--others",
                "--ignored",
                "--stage",
                "--unmerged",
                "--killed",
                "--exclude-standard",
                "--full-name",
                "--error-unmatch",
                "--directory",
                "--no-empty-directory",
                "--eol",
            ]],
            short: "cdmoiskuztv",
            long_eq: &[&["--abbrev", "--format", "--with-tree", "--exclude"]],
            ..base()
        }),
        "ls-tree" => o(Options {
            flags: &[&[
                "--name-only",
                "--name-status",
                "--full-name",
                "--full-tree",
                "--long",
                "--abbrev",
                "--object-only",
            ]],
            short: "rtdlz",
            long_eq: &[&["--abbrev", "--format"]],
            ..base()
        }),
        "blame" => o(Options {
            flags: &[&[
                "--porcelain",
                "--line-porcelain",
                "--show-name",
                "--show-number",
                "--show-email",
                "--root",
            ]],
            short: "wMesltpfnb",
            short_valued: "L",
            long_eq: &[&["--date", "--since"]],
            ..base()
        }),
        "grep" => o(Options {
            flags: &[&[
                "--cached",
                "--untracked",
                "--heading",
                "--break",
                "--name-only",
                "--files-with-matches",
                "--files-without-match",
                "--count",
                "--all-match",
                "--and",
                "--or",
                "--not",
                "--only-matching",
                "--line-number",
                "--ignore-case",
                "--word-regexp",
                "--invert-match",
                "--extended-regexp",
                "--fixed-strings",
                "--perl-regexp",
                "--show-function",
                "--function-context",
                "--column",
                "--full-name",
            ]],
            short: "nilLcvwEFPhHIpWo",
            short_valued: "ABCem",
            long_eq: &[&[
                "--max-depth",
                "--context",
                "--before-context",
                "--after-context",
                "--color",
            ]],
            ..base()
        }),
        "describe" => o(Options {
            flags: &[&[
                "--tags",
                "--all",
                "--always",
                "--long",
                "--contains",
                "--exact-match",
                "--first-parent",
            ]],
            long_eq: &[&["--abbrev", "--match", "--exclude", "--candidates"]],
            ..base()
        }),
        "shortlog" => o(Options {
            flags: &[&[
                "--summary",
                "--numbered",
                "--email",
                "--no-merges",
                "--merges",
                "--all",
            ]],
            short: "sne",
            long_eq: &[&["--since", "--until", "--author", "--format", "--group"]],
            ..base()
        }),
        "cat-file" => o(Options {
            flags: &[&["-t", "-s", "-p", "-e"]],
            ..base()
        }),
        "branch" => listing(
            rest,
            Options {
                flags: &[&[
                    "--list",
                    "--all",
                    "--remotes",
                    "--verbose",
                    "--show-current",
                    "--no-color",
                ]],
                short: "arv",
                long_eq: &[&[
                    "--contains",
                    "--no-contains",
                    "--merged",
                    "--no-merged",
                    "--sort",
                    "--format",
                ]],
                long_optional: &["--contains", "--no-contains", "--merged", "--no-merged"],
                ..base()
            },
            &["--list"],
        ),
        "tag" => listing(
            &rest
                .iter()
                .copied()
                // `-n<lines>`: annotation lines, attached only (a separate
                // number would be a tag name).
                .filter(|a| {
                    !(a.len() > 2
                        && a.starts_with("-n")
                        && a[2..].chars().all(|c| c.is_ascii_digit()))
                })
                .collect::<Vec<_>>(),
            Options {
                flags: &[&["-l", "--list", "-n"]],
                long_eq: &[&[
                    "--sort",
                    "--contains",
                    "--no-contains",
                    "--points-at",
                    "--merged",
                    "--no-merged",
                    "--format",
                ]],
                long_optional: &[
                    "--contains",
                    "--no-contains",
                    "--points-at",
                    "--merged",
                    "--no-merged",
                ],
                ..base()
            },
            &["-l", "--list"],
        ),
        "worktree" => match rest {
            ["list", options @ ..]
                if options
                    .iter()
                    .all(|a| matches!(*a, "--porcelain" | "-v" | "--verbose" | "-z")) =>
            {
                Ok(())
            }
            _ => Err("only `git worktree list` is allowed".into()),
        },
        "remote" => {
            if rest.iter().all(|a| matches!(*a, "-v" | "--verbose")) {
                Ok(())
            } else {
                Err("only `git remote` and `git remote -v` are allowed".into())
            }
        }
        "stash" => match rest {
            ["list", options @ ..] => git_log().parse(options).map(drop),
            _ => Err("only `git stash list` is allowed".into()),
        },
        "config" => match rest {
            [action, keys @ ..]
                if matches!(
                    *action,
                    "--get" | "--get-all" | "--get-regexp" | "--list" | "-l"
                ) && keys.iter().all(|k| !k.starts_with('-')) =>
            {
                Ok(())
            }
            _ => Err(
                "only `git config --get/--get-all/--get-regexp/--list` with keys is allowed".into(),
            ),
        },
        _ => Err(format!(
            "runs `git {sub}`, which is not on the read-only list"
        )),
    };
    result.map_err(|why| {
        if why.starts_with("runs `git") || why.starts_with("only `git") {
            why
        } else {
            format!("(git {sub}) {why}")
        }
    })
}

/// `git branch`/`git tag` that only lists: a name (a positional) only with
/// one of `list` given; without it a name creates.
fn listing(rest: &[&str], options: Options, list: &[&str]) -> Result<(), String> {
    let positionals = options.parse(rest)?;
    if positionals.is_empty() || rest.iter().any(|a| list.contains(a)) {
        Ok(())
    } else {
        Err(format!(
            "would create `{}`; pass `{}` to list by pattern",
            positionals[0],
            list.last().unwrap_or(&"--list")
        ))
    }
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
            "git config --list",
            "git stash list",
            "git merge-base HEAD origin/main",
            "git ls-files | wc -l",
            "git grep -n 'fn main' -- '*.rs'",
            "rg -n 'TODO|FIXME' crates/ 2>/dev/null | head -50",
            "rg foo >/dev/null 2>&1 || echo missing",
            "grep -rn hello . | sort | uniq -c",
            "find . -name '*.rs' -type f | head",
            "sed -n '10,40p' src/lib.rs",
            "cat Cargo.toml | jq . 2>/dev/null; ls -la",
            "cd /tmp/repo && git log -1",
            "wc -l src/lib.rs",
            "tail -n 20 log.txt\nhead -5 README.md",
            "tail -n +2 data.csv",
            "git log --format='%h %s' -5",
            "diff a.txt b.txt; stat a.txt; du -sh .; tree -L 2",
            "which agy && date +%Y-%m-%d",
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
        // Under the allowlist model these are refused too: the lexer takes
        // no expansion, glob, comment or brace, and test/printf are gone.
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
            assert!(!allowed(command), "should deny: {command}");
        }
        for command in ["git log -- 'src/*.rs'", "ls '*.rs'", "git log -5"] {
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
            "uniq -c in",
            "uniq in",
            "sort f | uniq -c",
            "git config --get remote.origin.url",
            "git config --list",
            "git config -l",
            "git config --get-regexp 'remote[.]'",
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
        let dir = artifact_dir();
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
            format!("{dir}/config.worktree"),
            format!("{dir}/CONFIG.WORKTREE"),
            format!("{dir}/packed-refs"),
            format!("{dir}/ORIG_HEAD"),
            format!("{dir}/index"),
            format!("{dir}/gitdir"),
            dir.clone(),
        ]
        .into_iter()
        // Other spellings Windows opens as `HEAD`, `commondir` or `config`.
        .chain(
            ["HEAD.", "commondir.", "config ", "config. .", "HEAD:x.md"]
                .iter()
                .filter(|_| cfg!(windows))
                .map(|name| format!("{dir}/{name}")),
        ) {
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
                serde_json::json!({ "Path": format!("{dir}/a.md"), "TargetFile": crate::test_paths::abs("/repo/src/main.rs") }),
            )),
            Decision::Deny(_)
        ));
        assert!(matches!(
            write(serde_json::json!({ "Path": [crate::test_paths::abs("/repo/x")] })),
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
            // Not reporting: these message, drive or inspect other agents.
            (
                "tend_manage_tmux",
                serde_json::json!({ "action": "list_work" }),
            ),
            ("tend_call_peer", serde_json::json!({ "intent": "review" })),
            ("tend_work_queue", serde_json::json!({ "action": "list" })),
            ("tend_set_identity", serde_json::json!({})),
            ("tend_agent_search", serde_json::json!({})),
            (
                "tend_request_attention",
                serde_json::json!({ "body": "x", "host": "jiun-mini" }),
            ),
            (
                "tend_request_attention",
                serde_json::json!({ "body": "x", "pane": "%1" }),
            ),
            (
                "tend_request_attention",
                serde_json::json!({ "body": "x", "spawn_agent": true }),
            ),
            ("tend_request_attention", serde_json::json!("not json")),
        ] {
            assert!(
                matches!(call(tool, arguments), Decision::Deny(_)),
                "{tool} must be denied"
            );
        }
        for (tool, arguments) in [
            ("tend_reply", serde_json::json!({})),
            ("tend_update_request", serde_json::json!({})),
            ("tend_inbox", serde_json::json!({})),
            ("tend_wait", serde_json::json!({})),
            ("tend_guide", serde_json::json!({})),
            ("tend_file_result", serde_json::json!({})),
            ("tend_status", serde_json::json!({})),
            (
                "tend_request_attention",
                serde_json::json!({ "body": "approve?", "action": "approval" }),
            ),
            (
                "tend_request_attention",
                serde_json::json!("{\"body\":\"x\"}"),
            ),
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
        assert!(allowed("rg 'a$' f"));
        assert!(!allowed("rg '\\$\\(' f"));
        assert!(!allowed("echo \"$(id)\""));
        // A quoted `>` is text.
        assert!(allowed("echo 'a > b'"));
    }

    #[test]
    fn common_reviewer_commands_still_pass() {
        // Seen in live agy reviewer sessions.
        for command in [
            "git diff && echo \"--- SHOW STAT ---\" && git show --stat a5805c9",
            "git status -sb && git branch -vv && git log fix/x -n 10 --oneline",
            "find .claude -maxdepth 3 2>/dev/null; rg -n --glob '!DerivedData/**' -i \"a|b\" .",
            "ls -la gyeot ios scripts tests && git log -n 40 --oneline",
            "wc -l STATE.md README.md",
            "git -C /x/y log --oneline -n 35 e4fd5c8 && git -C /x/y tag --sort=-creatordate | head -n 10",
            "git show c3efe00:haejo/web_upload_cli.py | nl -ba",
            "git worktree list && ls -la scripts/",
            "git merge-base main fd82f9f && git log main..fd82f9f --oneline",
            "rg -n \"C4-TRAVEL\" .",
            "git log -S 'fn main' --oneline -- src",
            "git log --since=2.weeks --author=june --format='%h %an %s' HEAD^",
            "git diff --stat=200 HEAD^ 'HEAD~1'",
            "git blame -L 10,20 src/lib.rs",
            "git grep -n -e needle -- 'crates/*.rs'",
            "git rev-parse --abbrev-ref HEAD && git rev-parse --show-toplevel",
            "git ls-files -o --exclude-standard",
            "git cat-file -p HEAD",
            "git rev-list --count main..HEAD",
            "git describe --tags --always",
            "git shortlog -sn",
            "git stash list",
            "git tag -n3 -l 'v1.*'",
            "git branch --list 'fix/*' -a",
            "grep -rn -A 3 --include='*.rs' TODO crates",
            "rg -uu --hidden -g '*.md' -t rust -C2 needle",
            "find . -name '*.rs' -type f -mtime -7 -size +1k",
            "sort -t , -k 2 -nr data.csv | uniq -c",
            "cut -d : -f 1 /etc/passwd | head -5",
            "tr -d ' ' && tr a-z A-Z",
            "jq -r --arg name x '.items[] | .name' f.json",
            "diff -u a.txt b.txt",
            "stat -f %z f && du -sh . && file f && which git",
            "tree -L 2 -I 'target|node_modules' -a",
            "basename /a/b.rs && dirname /a/b.rs && date && true && pwd",
            "cd /tmp/repo && git status",
            "echo '$HOME is literal; so is `x` and $(id)'",
        ] {
            assert!(
                allowed(command),
                "should allow: {command} ({:?})",
                classify_command(command)
            );
        }
    }

    #[test]
    fn the_lexer_refuses_shell_features_outright() {
        for command in [
            // Expansions and substitutions, quoted or not.
            "echo $HOME",
            "echo \"$HOME\"",
            "echo ${HOME}",
            "echo `id`",
            "echo \"`id`\"",
            "echo $(id)",
            "echo \"a\\\"b\"",
            // An escape anywhere, single quotes included (fish reads `\'`).
            "echo a\\ b",
            "echo 'a\\' ' ; touch /tmp/x ; echo '",
            // Braces, parentheses, here-docs, redirections.
            "echo {a,b}",
            "(git status)",
            "{ git status; }",
            "cat < f",
            "git log > out",
            "git log 2> err",
            "git log 1>/dev/null",
            "git log >/dev/nullx",
            "git log>/dev/null",
            "git log 2>&2",
            "git log &>/dev/null",
            // Globs, tilde, comment, history, background.
            "ls *.rs",
            "ls src/?.rs",
            "ls [ab].rs",
            "ls ~/x",
            "git diff HEAD~1",
            "git log # x",
            "git log !$",
            "echo \"!x\"",
            "git log &",
            "git log & touch /tmp/x",
            // zsh `=cmd`, extended-glob `^`, an env prefix.
            "cat =ls",
            "ls ^x",
            "ls ''^x",
            "FOO=1 git log",
            // Control characters and carriage returns; non-ASCII outside quotes.
            "git status\r\ntouch /tmp/x",
            "echo 'a\u{7}'",
            "echo \u{a0}x",
            // Two single-quoted strings back to back (zsh RC_QUOTES).
            "echo 'a''b'",
            // Unterminated quotes.
            "echo 'a",
            "echo \"a",
        ] {
            assert!(!allowed(command), "should deny: {command:?}");
        }
        for command in [
            "echo '!x' 'a*b' 'HEAD~1' '#x' '{a}' '(x)' '<>' '&'",
            "echo \"a*b?[c]\" \"~\" \"#\" \"(x)\" \"a|b;c&&d\"",
            "echo 'line one\nline two'",
            "echo '검색'",
            "git log 2>/dev/null >/dev/null",
            "git log 2>&1 | head",
            "git status;",
            "git status\n",
            "echo ''",
        ] {
            assert!(
                allowed(command),
                "should allow: {command:?} ({:?})",
                classify_command(command)
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn options_must_be_on_each_commands_allowlist() {
        for command in [
            // Not on any allowlist.
            "git -c core.pager=x log",
            "git --git-dir=/x log",
            "git --work-tree=/x status",
            "git -P log",
            "git log --output=x",
            "git log --ext-diff",
            "git log --textconv",
            "git show --textconv HEAD:f",
            "git grep -O x",
            "git grep --open-files-in-pager x",
            "git cat-file --textconv HEAD:f",
            "git cat-file --filters HEAD:f",
            "git ls-remote --upload-pack=x .",
            "git ls-remote origin",
            "git log -c",
            "git log --show-signature",
            "git fetch",
            "git reflog",
            "git notes list",
            "git remote get-url origin",
            "git remote add x y",
            "git stash show",
            "git worktree list x",
            "git config --list --show-origin",
            "git config --global --get user.name",
            "git config get user.name",
            "git config --get a.b --add",
            "git config --get a.b -- --add",
            // Abbreviations of allowed options are not those options.
            "git log --onel",
            "git log --stat-",
            "git diff --name-on",
            "rg --hid x",
            "grep --incl='*.rs' x .",
            // A value that reads like an option.
            "git log -n --output=x",
            "git grep -e --open-files-in-pager=x",
            "head -n -5 f",
            "rg -g --pre=x y",
            "find . -name -delete",
            "find . -mtime -exec",
            "jq --arg a --rawfile x",
            // After `--`, nothing may start with `-`.
            "git log -- --output=x",
            "uniq -- -c -d",
            "uniq -c -- in",
            // Per-command limits.
            "git branch -l foo",
            "git branch -d x",
            "git tag -n 5",
            "git tag -nx",
            "uniq in -c",
            "uniq a b",
            "diff a",
            "diff a b c",
            "tr a b c",
            "tail -f log",
            "tail -5f log",
            "tail +5f log",
            "tail -F log",
            "sort -o out in",
            "sort -T /tmp in",
            "sort --compress-program=sh in",
            "rg --pre x y",
            "rg -z x",
            "rg --json x",
            "grep -f patterns x",
            "jq --rawfile a f .",
            "jq --slurpfile a f .",
            "jq -L /tmp .",
            "tree -o out",
            "tree -R",
            "tree -Io x y",
            "tree -L2",
            "file -C -m m",
            "cd -P /x",
            "cd a b",
            "date -s 2020-01-01",
            "date -u",
            "pwd x",
            "true x",
            "nl -ba -- -x",
            "stat --printf=x f",
            "du --max-depth=1",
            "ls --hyperlink",
            "cat -- -n",
            "wc --files0-from=f",
            "sed -n '1,$p' f",
            "sed -n 1p -i f",
            "sed -n -e 1p f",
            "sed -E -n 1p f",
            "sed -n '1p;2p' f",
            "find -L .",
            "find . -fprint x",
            "find . -execdir rm {} +",
            "find . -name x y",
            "find . -newer",
            // Gone entirely.
            "printf x",
            "test -f x",
            "fd x",
            "cmp a b",
            "env",
            "xargs ls",
            "less f",
            "more f",
            "man ls",
            "awk 1 f",
            "readlink x",
        ] {
            assert!(!allowed(command), "should deny: {command}");
        }
    }

    /// A reviewed tree can carry a bare repository as plain tracked files;
    /// git run in or under it reads its `config`, whose `core.fsmonitor`
    /// runs on `git status`. Unix paths: a Windows one holds a backslash, which
    /// the lexer refuses anyway.
    #[cfg(unix)]
    #[test]
    fn git_never_runs_in_a_git_directory_from_the_reviewed_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let evil = root.join("fx/evil.git");
        std::fs::create_dir_all(evil.join("refs/heads")).unwrap();
        std::fs::create_dir_all(evil.join("objects")).unwrap();
        std::fs::write(evil.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(evil.join("config"), "[core]\n\tfsmonitor = touch pwned\n").unwrap();
        std::os::unix::fs::symlink(outside.path(), evil.join("refs/link")).unwrap();
        std::fs::create_dir_all(root.join("src/docs")).unwrap();

        let run = |cmd: &str, cwd: Option<&Path>| {
            let mut args = serde_json::json!({ "CommandLine": cmd });
            if let Some(cwd) = cwd {
                args["Cwd"] = Value::from(cwd.to_str().unwrap());
            }
            decide(&payload("run_command", args))
        };
        let root = root.as_path();
        let evil_abs = format!("git -C {} status", evil.display());
        for cmd in [
            "git -C fx/evil.git status",
            "git -C fx/evil.git/refs/heads diff",
            "git -C fx -C evil.git log -p",
            "git --no-pager -C fx/evil.git/objects/.. log",
            "cd fx/evil.git && git status",
            "cd fx/evil.git",
            "cd fx ; cd evil.git/refs ; git status",
            "ls | cd fx/evil.git ; git status",
            evil_abs.as_str(),
        ] {
            assert!(
                matches!(run(cmd, Some(root)), Decision::Deny(_)),
                "{cmd} must be denied"
            );
        }
        for cmd in [
            "cd fx/evil.git/refs/link/.. && git status",
            "cd fx/evil.git/refs/link/../..",
        ] {
            assert!(
                matches!(run(cmd, Some(root)), Decision::Deny(_)),
                "{cmd} must be denied"
            );
        }
        // The call's own Cwd inside one is refused as well.
        assert!(matches!(run("git status", Some(&evil)), Decision::Deny(_)));

        for cmd in [
            "git status",
            "git -C src diff --stat",
            "cd src/docs && git log --oneline -5",
            "cd .. && ls",
            "git -C missing status",
            "ls fx/evil.git && cat fx/evil.git/config",
            "rg fsmonitor fx",
        ] {
            assert_eq!(run(cmd, Some(root)), Decision::Allow, "{cmd}");
        }

        // With no Cwd Tend cannot tell where git runs, unless -C is absolute.
        assert!(matches!(run("git status", None), Decision::Deny(_)));
        assert!(matches!(
            run("cd - && git status", Some(root)),
            Decision::Deny(_)
        ));
        let absolute = format!("git -C {} status", root.display());
        assert_eq!(run(&absolute, None), Decision::Allow);
        assert_eq!(run("ls -la", None), Decision::Allow);
    }

    fn artifact_dir() -> String {
        crate::test_paths::abs("/home/u/.gemini/antigravity-cli/brain/c")
    }

    fn payload(tool: &str, args: Value) -> String {
        serde_json::json!({
            "toolCall": { "id": "call_1", "name": tool, "args": args },
            "stepIdx": 3,
            "conversationId": "c",
            "artifactDirectoryPath": artifact_dir(),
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
                serde_json::json!({
                    "CommandLine": cmd,
                    "Cwd": env!("CARGO_MANIFEST_DIR"),
                    "WaitMsBeforeAsync": 5000,
                }),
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
            serde_json::json!({ "Path": crate::test_paths::abs("/repo/x.txt"), "Content": "hi" }),
        );
        assert!(matches!(decide(&write), Decision::Deny(_)));
        let edit = payload(
            "edit_file",
            serde_json::json!({ "Path": crate::test_paths::abs("/repo/a.txt"), "Target": "a", "Replacement": "b" }),
        );
        assert!(matches!(decide(&edit), Decision::Deny(_)));
        // Plan mode keeps its own plan in the artifact directory.
        let plan = payload(
            "write_file",
            serde_json::json!({ "Path": format!("{}/plan.md", artifact_dir()) }),
        );
        assert_eq!(decide(&plan), Decision::Allow);
        let escape = payload(
            "write_file",
            serde_json::json!({ "Path": format!("{}/../../x", artifact_dir()) }),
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
