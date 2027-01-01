//! Which conversation a running agent process is on, read from evidence that
//! names that exact process rather than taken from the registry.
//!
//! Claude Code writes `<config dir>/sessions/<pid>.json` for each running
//! interactive session: its pid, the conversation (`sessionId`) and
//! `procStart`, the process's start time. On Linux `procStart` is field 22 of
//! `/proc/<pid>/stat` (clock ticks since boot) written as a decimal string;
//! on macOS it is `ps -o lstart` read in UTC (`Thu Nov 12 05:42:03 2026`).
//! Either way a file left behind by an exited process whose pid was reused
//! does not match the new one. Where the start time cannot be read the
//! conversation stays unknown: a pid alone is not an identity.
//!
//! Codex keeps the rollout it appends to open for the life of the thread
//! (`<CODEX_HOME>/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`),
//! so the thread a TUI process is on is the one its own open rollout names.
//!
//! A swap stops and relaunches the agent, so a guess is worse than nothing:
//! an unreadable process, a missing file and files that disagree all come
//! back as something other than [`Conversation::Verified`].

use std::path::{Path, PathBuf};

/// A session file is a few hundred bytes; anything larger is not one.
const MAX_SESSION_FILE: u64 = 64 * 1024;
/// Only `CLAUDE_CONFIG_DIR` is wanted out of a process environment.
#[cfg(target_os = "linux")]
const MAX_ENVIRON: u64 = 1024 * 1024;

/// One `<config dir>/sessions/<pid>.json`, as far as identity goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSessionFile {
    pub pid: u32,
    pub session_id: String,
    /// Kept as written: compared as a string, never converted.
    pub proc_start: String,
}

/// What the evidence says about the conversation a process is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conversation {
    /// Every file naming this exact process agrees on this id.
    Verified(String),
    /// Files naming this exact process name different ids.
    Conflict(Vec<String>),
    /// Nothing ties a conversation to this process; the reason says why.
    Unknown(String),
    /// The process was seen to change while it was being read. Unlike
    /// [`Conversation::Unknown`] this is evidence against the plan, never a
    /// reason to fall back to the registry.
    Unstable(String),
}

/// Read a session file's identity fields. `None` for anything malformed.
#[must_use]
pub fn parse_claude_session(bytes: &[u8]) -> Option<ClaudeSessionFile> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let pid = u32::try_from(value.get("pid")?.as_u64()?).ok()?;
    let session_id = value.get("sessionId")?.as_str()?;
    uuid::Uuid::parse_str(session_id).ok()?;
    let proc_start = match value.get("procStart")? {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Number(number) => number.to_string(),
        _ => return None,
    };
    Some(ClaudeSessionFile {
        pid,
        session_id: session_id.to_owned(),
        proc_start,
    })
}

/// The conversation `pid`, started at `start`, is on according to `files`.
/// Only files for that pid *and* that start time count; mirrored copies of
/// one file (account profiles sharing a directory) are one answer.
#[must_use]
pub fn claude_conversation_from(
    pid: u32,
    start: Option<&str>,
    files: &[ClaudeSessionFile],
) -> Conversation {
    let Some(start) = start else {
        return Conversation::Unknown("the process start time cannot be read here".into());
    };
    let mut ids: Vec<&str> = files
        .iter()
        .filter(|file| file.pid == pid && same_start(&file.proc_start, start))
        .map(|file| file.session_id.as_str())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    match ids.as_slice() {
        [] => Conversation::Unknown("no session file names this process".into()),
        [id] => Conversation::Verified((*id).to_owned()),
        _ => Conversation::Conflict(ids.into_iter().map(str::to_owned).collect()),
    }
}

/// A process's start time: on Linux the decimal Claude writes as
/// `procStart`, elsewhere `epoch:<unix seconds>`, which [`same_start`]
/// compares with the `lstart` text Claude writes there. `None` where it
/// cannot be read.
#[must_use]
pub fn process_start(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        linux_start_ticks(&stat)
    }
    #[cfg(not(target_os = "linux"))]
    {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let wanted = Pid::from_u32(pid);
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[wanted]),
            true,
            ProcessRefreshKind::nothing(),
        );
        // A process that could not be read comes back with a zero start:
        // that is no identity at all.
        system
            .process(wanted)
            .map(sysinfo::Process::start_time)
            .filter(|start| *start > 0)
            .map(|start| format!("epoch:{start}"))
    }
}

/// Whether a session file's `procStart` is the start [`process_start`] read.
/// Linux writes the same decimal both ways. On macOS Claude writes
/// `ps -o lstart` in UTC, which is compared to the second.
fn same_start(written: &str, start: &str) -> bool {
    if written == start {
        return true;
    }
    let Some(seconds) = start
        .strip_prefix("epoch:")
        .and_then(|s| s.parse::<i64>().ok())
    else {
        return false;
    };
    lstart_utc(written) == Some(seconds)
}

/// `Thu Nov 12 05:42:03 2026` (`ps -o lstart`, read in UTC) as Unix
/// seconds. A single-digit day may be padded with a space.
fn lstart_utc(text: &str) -> Option<i64> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let [_weekday, month, day, clock, year] = words.as_slice() else {
        return None;
    };
    let month = match *month {
        "Jan" => time::Month::January,
        "Feb" => time::Month::February,
        "Mar" => time::Month::March,
        "Apr" => time::Month::April,
        "May" => time::Month::May,
        "Jun" => time::Month::June,
        "Jul" => time::Month::July,
        "Aug" => time::Month::August,
        "Sep" => time::Month::September,
        "Oct" => time::Month::October,
        "Nov" => time::Month::November,
        "Dec" => time::Month::December,
        _ => return None,
    };
    let mut hms = clock.split(':').map(str::parse::<u8>);
    let (Some(Ok(hour)), Some(Ok(minute)), Some(Ok(second)), None) =
        (hms.next(), hms.next(), hms.next(), hms.next())
    else {
        return None;
    };
    let date = time::Date::from_calendar_date(year.parse().ok()?, month, day.parse().ok()?).ok()?;
    let clock = time::Time::from_hms(hour, minute, second).ok()?;
    Some(date.with_time(clock).assume_utc().unix_timestamp())
}

/// Field 22 of a `/proc/<pid>/stat` line. The command name (field 2) may
/// hold spaces and parentheses, so fields are counted after its last `)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn linux_start_ticks(stat: &str) -> Option<String> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // Fields 3.. follow the name; field 22 is the 20th of them.
    let ticks = rest.split_whitespace().nth(19)?;
    ticks.parse::<u64>().ok()?;
    Some(ticks.to_owned())
}

/// Where Claude may have written this process's session file: its own
/// `CLAUDE_CONFIG_DIR` first, then this process's, `~/.claude` and the
/// aas account profiles. Duplicates (symlinks,
/// the same directory twice) are listed once.
#[must_use]
pub fn claude_roots(pid: u32) -> Vec<PathBuf> {
    known_claude_roots(
        process_env(pid, "CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .into_iter()
            .collect(),
    )
}

/// [`claude_roots`] without a process to ask: `roots` first, then the rest.
#[must_use]
pub fn known_claude_roots(mut roots: Vec<PathBuf>) -> Vec<PathBuf> {
    roots.extend(std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from));
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".claude"));
        // aas keeps its profiles in the platform's data directory
        // (`~/Library/Application Support` on macOS) or `~/.config`.
        // `asx` is the retired name of the same directory.
        let mut bases = vec![
            home.join(".config/aas/profiles"),
            home.join(".config/asx/profiles"),
        ];
        bases.extend(dirs::data_dir().map(|data| data.join("aas/profiles")));
        bases.extend(dirs::data_dir().map(|data| data.join("asx/profiles")));
        for base in bases {
            if let Ok(profiles) = std::fs::read_dir(base) {
                let mut found: Vec<PathBuf> =
                    profiles.flatten().map(|entry| entry.path()).collect();
                found.sort();
                roots.extend(found);
            }
        }
    }
    let mut seen = Vec::new();
    roots.retain(|root| {
        let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    roots
}

/// Every readable `sessions/<pid>.json` under `roots`. Missing, oversized
/// and malformed files are skipped.
#[must_use]
pub fn read_claude_sessions(pid: u32, roots: &[PathBuf]) -> Vec<ClaudeSessionFile> {
    roots
        .iter()
        .filter_map(|root| {
            read_bounded(
                &root.join("sessions").join(format!("{pid}.json")),
                MAX_SESSION_FILE,
            )
        })
        .filter_map(|bytes| parse_claude_session(&bytes))
        .collect()
}

/// The conversation the running Claude process `pid` is on. The start time
/// is read again after the files, so a process that exited (and a pid that
/// was reused) in between is not taken for the one that was read about.
#[must_use]
pub fn claude_conversation(pid: u32) -> Conversation {
    let before = process_start(pid);
    let files = read_claude_sessions(pid, &claude_roots(pid));
    let answer = claude_conversation_from(pid, before.as_deref(), &files);
    if before.is_some() && process_start(pid) != before {
        return Conversation::Unstable("the process changed while it was being read".into());
    }
    answer
}

/// One variable out of a same-user process's environment. Never logged or
/// kept; `None` when unreadable.
fn process_env(pid: u32, name: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    let bytes = read_bounded(Path::new(&format!("/proc/{pid}/environ")), MAX_ENVIRON)?;
    #[cfg(not(target_os = "linux"))]
    let bytes = crate::accounts::process_environ_raw(pid)?;
    let prefix = format!("{name}=");
    bytes
        .split(|byte| *byte == 0)
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .find_map(|entry| entry.strip_prefix(&prefix))
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The Codex thread a rollout path names: `rollout-<time>-<thread id>.jsonl`
/// directly under a `sessions/YYYY/MM/DD` tree. Anything else (an archived
/// rollout, another file the process has open) names none.
#[must_use]
pub fn rollout_thread_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    uuid::Uuid::parse_str(id).ok()?;
    // `.../sessions/2026/11/10/rollout-...`: three date levels, then `sessions`.
    let sessions = path.ancestors().nth(4)?;
    (sessions.file_name()? == "sessions").then(|| id.to_owned())
}

/// The thread a Codex process is on according to the files it has open.
/// `None`: its open files could not be listed.
#[must_use]
pub fn codex_conversation_from(open: Option<&[PathBuf]>) -> Conversation {
    let Some(open) = open else {
        return Conversation::Unknown("the process's open files cannot be read here".into());
    };
    let mut ids: Vec<String> = open
        .iter()
        .filter_map(|path| rollout_thread_id(path))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    match ids.len() {
        0 => Conversation::Unknown("the process has no rollout open".into()),
        1 => Conversation::Verified(ids.remove(0)),
        _ => Conversation::Conflict(ids),
    }
}

/// The thread the running Codex process `pid` is on, from the rollout it
/// has open. Read like [`claude_conversation`]: the start time before and
/// after, so a pid reused in between is not taken for this one.
#[must_use]
pub fn codex_conversation(pid: u32) -> Conversation {
    inspect_codex_rollout(pid).0
}

/// The verified thread and its open rollout, including for a non-default
/// `CODEX_HOME`. An ambiguous or changing descriptor set provides no path.
#[must_use]
pub fn codex_open_rollout(pid: u32) -> Option<(String, PathBuf)> {
    match inspect_codex_rollout(pid) {
        (Conversation::Verified(id), Some(path)) => Some((id, path)),
        _ => None,
    }
}

/// Inspect only the launched process and its own Codex descendants. A
/// profile shim or npm's Node launcher can be the direct child.
pub fn codex_thread_for_launch(root: u32, since: time::OffsetDateTime) -> Option<String> {
    let start = process_start(root)?;
    let is_codex = |command: &str| {
        crate::discovery::classify_command(command) == Some(crate::AgentKind::Codex)
    };
    let argv = crate::process_snapshot::process_argv(root)?;
    let pid = if argv.first().is_some_and(|command| is_codex(command)) {
        root
    } else {
        let mut candidates: Vec<_> = crate::process_tree::read_descendants(root)
            .into_iter()
            .filter(|process| is_codex(&process.comm))
            .collect();
        candidates.sort_unstable_by_key(|process| process.depth);
        match candidates.as_slice() {
            [first, second, ..] if first.depth == second.depth => return None,
            [first, ..] => first.pid,
            [] => return None,
        }
    };
    let (id, path) = codex_open_rollout(pid)?;
    let record = rollout_meta(&path)?;
    let created = time::OffsetDateTime::parse(
        record.pointer("/payload/timestamp")?.as_str()?,
        &time::format_description::well_known::Rfc3339,
    )
    .ok()?;
    (created >= since && process_start(root).as_ref() == Some(&start)).then_some(id)
}

fn inspect_codex_rollout(pid: u32) -> (Conversation, Option<PathBuf>) {
    let before = process_start(pid);
    if before.is_none() {
        return (
            Conversation::Unknown("the process start time cannot be read here".into()),
            None,
        );
    }
    let open = open_files(pid);
    let answer = match codex_conversation_from(open.as_deref()) {
        // The file name is the claim; the rollout's own first record has
        // to agree before it is taken as the thread.
        Conversation::Verified(id) => {
            let paths = open_rollouts(open.as_deref()).unwrap_or_default();
            if paths
                .iter()
                .all(|path| rollout_meta_id(path).as_deref() == Some(id.as_str()))
            {
                let path = match paths.as_slice() {
                    [path] => Some((*path).clone()),
                    _ => None,
                };
                (Conversation::Verified(id), path)
            } else {
                (
                    Conversation::Unknown(
                        "the open rollout's session record does not name it".into(),
                    ),
                    None,
                )
            }
        }
        other => (other, None),
    };
    // A `/new` or `/resume` in this same process swaps its rollout without
    // changing its start: listed again after the record was read, the
    // rollouts it has open must be the ones the answer came from.
    let again = open_files(pid);
    if process_start(pid) != before
        || open_rollouts(open.as_deref()) != open_rollouts(again.as_deref())
    {
        return (
            Conversation::Unstable("the process changed while it was being read".into()),
            None,
        );
    }
    answer
}

/// The rollouts among `open`, sorted, for comparing two listings.
fn open_rollouts(open: Option<&[PathBuf]>) -> Option<Vec<&PathBuf>> {
    let mut rollouts: Vec<&PathBuf> = open?
        .iter()
        .filter(|path| rollout_thread_id(path).is_some())
        .collect();
    rollouts.sort();
    rollouts.dedup();
    Some(rollouts)
}

/// The thread id a rollout's first record (`session_meta`) names. That
/// record carries the base instructions, so it is read up to 1 MiB.
fn rollout_meta_id(path: &Path) -> Option<String> {
    let record = rollout_meta(path)?;
    let id = record.pointer("/payload/id")?.as_str()?;
    uuid::Uuid::parse_str(id).ok()?;
    Some(id.to_owned())
}

fn rollout_meta(path: &Path) -> Option<serde_json::Value> {
    use std::io::{BufRead, Read};
    const MAX_META: u64 = 1024 * 1024;
    let file = open_regular(path)?;
    let mut line = String::new();
    std::io::BufReader::new(file.take(MAX_META))
        .read_line(&mut line)
        .ok()?;
    if !line.ends_with('\n') {
        return None;
    }
    let record: serde_json::Value = serde_json::from_str(&line).ok()?;
    (record.get("type")?.as_str()? == "session_meta").then_some(record)
}

/// `path` opened for reading only if it is a regular file. Opened without
/// following a final symlink and without blocking, so a FIFO or device put
/// at a rollout's name is refused instead of waited on.
fn open_regular(path: &Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// The paths of the regular files `pid` has open, or `None` when they
/// cannot be listed.
#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    Some(
        entries
            .flatten()
            // `stat` through the descriptor: never blocks, whatever it is.
            .filter(|entry| std::fs::metadata(entry.path()).is_ok_and(|meta| meta.is_file()))
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .filter(|path| path.is_absolute())
            .collect(),
    )
}

/// The paths of the regular files `pid` has open, from `lsof`, or `None`
/// when they cannot be listed in time.
#[cfg(all(unix, not(target_os = "linux")))]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    use std::process::{Command, Stdio};
    const LSOF_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
    let mut child = Command::new("lsof")
        // -b/-w: never block on a kernel call or warn; -a: AND the
        // selections; -Ftn: each file's type (`t`) and path (`n`).
        .args([
            "-b",
            "-w",
            "-n",
            "-P",
            "-a",
            "-p",
            &pid.to_string(),
            "-d",
            "^txt",
            "-Ftn",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drained on its own thread so a long listing never fills the pipe
    // and stalls `lsof` until the deadline.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut text).map(|_| text)
    });
    let deadline = std::time::Instant::now() + LSOF_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let text = reader.join().ok()?.ok()?;
    Some(parse_lsof_names(&text))
}

#[cfg(windows)]
fn open_files(_pid: u32) -> Option<Vec<PathBuf>> {
    None
}

/// The regular files in `lsof -Ftn` output: per descriptor (`f`), its type
/// (`t`) and path (`n`); only `tREG` paths are kept.
#[cfg_attr(not(all(unix, not(target_os = "linux"))), allow(dead_code))]
fn parse_lsof_names(text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut regular = false;
    for line in text.lines() {
        match line.split_at_checked(1) {
            Some(("f" | "p", _)) => regular = false,
            Some(("t", kind)) => regular = kind == "REG",
            Some(("n", path)) if regular && path.starts_with('/') => {
                paths.push(PathBuf::from(path));
            }
            _ => {}
        }
    }
    paths
}

/// Whether a conversation has been written down where a resume would look
/// for it. An agent that was started and never prompted has a session id
/// but nothing saved under it: resuming that id fails ("No conversation
/// found") and leaves the pane at its shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    /// A transcript or rollout for the conversation exists.
    Yes,
    /// Where this agent writes was read, and nothing is saved there.
    No,
    /// It cannot be told; a swap resumes as it always did.
    Unknown,
}

/// Whether Claude's conversation `session_id` has a transcript
/// (`<config dir>/projects/<dir>/<id>.jsonl`). `No` only when the config
/// dir holding this exact process's `sessions/<pid>.json` (pid, id and
/// start time all matching) was found and every project dir was read.
#[must_use]
pub fn claude_saved(pid: u32, session_id: &str) -> Saved {
    let Some(start) = process_start(pid) else {
        return Saved::Unknown;
    };
    let saved = claude_saved_in(pid, &start, session_id, &claude_roots(pid));
    // The process may have been replaced while it was read.
    if process_start(pid).as_deref() != Some(start.as_str()) {
        return Saved::Unknown;
    }
    saved
}

/// [`claude_saved`] for the process `pid` started at `start`, over `roots`.
#[must_use]
pub fn claude_saved_in(pid: u32, start: &str, session_id: &str, roots: &[PathBuf]) -> Saved {
    if uuid::Uuid::parse_str(session_id).is_err() {
        return Saved::Unknown;
    }
    let own = roots.iter().any(|root| {
        read_bounded(
            &root.join("sessions").join(format!("{pid}.json")),
            MAX_SESSION_FILE,
        )
        .and_then(|bytes| parse_claude_session(&bytes))
        .is_some_and(|file| {
            file.pid == pid && file.session_id == session_id && same_start(&file.proc_start, start)
        })
    });
    if !own {
        return Saved::Unknown;
    }
    claude_transcript_in(session_id, roots)
}

/// Whether a transcript for `session_id` is under any of `roots`, read
/// without a process: `No` only when every root was read in full.
#[must_use]
pub fn claude_transcript_in(session_id: &str, roots: &[PathBuf]) -> Saved {
    if uuid::Uuid::parse_str(session_id).is_err() || roots.is_empty() {
        return Saved::Unknown;
    }
    let name = format!("{session_id}.jsonl");
    let mut unknown = false;
    for root in roots {
        let projects = match std::fs::read_dir(root.join("projects")) {
            Ok(projects) => projects,
            // A config dir that has never saved a conversation has no
            // `projects` yet.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                unknown = true;
                continue;
            }
        };
        for project in projects {
            let Ok(project) = project else {
                unknown = true;
                continue;
            };
            match std::fs::symlink_metadata(project.path().join(&name)) {
                Ok(_) => return Saved::Yes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                // Not a directory (a stray file in `projects`) holds nothing.
                Err(_) if project.file_type().is_ok_and(|kind| kind.is_file()) => {}
                Err(_) => unknown = true,
            }
        }
    }
    if unknown {
        Saved::Unknown
    } else {
        Saved::No
    }
}

/// What a new Claude conversation's own transcript says its first turn did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstTurn {
    /// One prompt, answered only by Claude's synthetic usage-limit error:
    /// the provider refused it before any model or tool work.
    RejectedForLimit,
    /// Anything else: work done, a second prompt, a real answer.
    Other,
    /// No transcript found, or it could not be read.
    Unknown,
}

/// The largest transcript read for [`claude_first_turn`]: a refused first
/// turn is a few kilobytes.
const FIRST_TURN_LIMIT: u64 = 256 * 1024;

/// Read `session_id`'s transcript under `roots` for [`FirstTurn`], as the
/// refusal of exactly `prompt`. Fails closed: the transcript must be the
/// only one with that id across `roots` (one file, however many roots
/// reach it) and written no earlier than `not_before` (this launch).
#[must_use]
pub fn claude_first_turn(
    session_id: &str,
    roots: &[PathBuf],
    prompt: &str,
    not_before: std::time::SystemTime,
) -> FirstTurn {
    if uuid::Uuid::parse_str(session_id).is_err() {
        return FirstTurn::Unknown;
    }
    let name = format!("{session_id}.jsonl");
    let mut found: Vec<PathBuf> = Vec::new();
    // As in [`claude_transcript_in`]: only a path that is plainly missing
    // counts as holding nothing; anything unreadable leaves it unknown.
    for root in roots {
        let projects = match std::fs::read_dir(root.join("projects")) {
            Ok(projects) => projects,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return FirstTurn::Unknown,
        };
        for project in projects {
            let Ok(project) = project else {
                return FirstTurn::Unknown;
            };
            let path = project.path().join(&name);
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => {
                    let Ok(real) = std::fs::canonicalize(&path) else {
                        return FirstTurn::Unknown;
                    };
                    if !found.contains(&real) {
                        found.push(real);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                // A stray file in `projects` holds nothing.
                Err(_) if project.file_type().is_ok_and(|kind| kind.is_file()) => {}
                // Not a file, or unreadable: it may be the transcript.
                _ => return FirstTurn::Unknown,
            }
        }
    }
    let [path] = found.as_slice() else {
        return FirstTurn::Unknown;
    };
    let fresh = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| modified >= not_before);
    if !fresh {
        return FirstTurn::Unknown;
    }
    match read_bounded(path, FIRST_TURN_LIMIT) {
        Some(bytes) => first_turn_of(&String::from_utf8_lossy(&bytes), prompt),
        None => FirstTurn::Unknown,
    }
}

/// [`FirstTurn`] of transcript `text` (JSON lines): its one user record is
/// exactly `prompt`, and the refusal comes after it.
#[must_use]
pub fn first_turn_of(text: &str, prompt: &str) -> FirstTurn {
    let mut prompts = 0;
    let mut refused = false;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            return FirstTurn::Unknown;
        };
        match entry["type"].as_str() {
            Some("user") => {
                let content = &entry["message"]["content"];
                let said = match content {
                    serde_json::Value::String(text) => Some(text.clone()),
                    serde_json::Value::Array(blocks)
                        if blocks.iter().all(|block| block["type"] == "text") =>
                    {
                        Some(
                            blocks
                                .iter()
                                .filter_map(|block| block["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        )
                    }
                    // A tool result: work was done.
                    _ => None,
                };
                // Not tend's prompt (the person typed one), or a second one.
                if said.as_deref().map(str::trim) != Some(prompt.trim()) || refused {
                    return FirstTurn::Other;
                }
                prompts += 1;
            }
            Some("assistant") => {
                let synthetic_limit = entry["isApiErrorMessage"] == true
                    && entry["error"] == "rate_limit"
                    && entry["message"]["model"] == "<synthetic>";
                if !synthetic_limit || prompts == 0 {
                    return FirstTurn::Other;
                }
                refused = true;
            }
            // Bookkeeping lines (summaries, snapshots, system notes).
            _ => {}
        }
    }
    if refused && prompts == 1 {
        FirstTurn::RejectedForLimit
    } else {
        FirstTurn::Other
    }
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "96f5e88c-62df-42a7-914e-e206355969fb";
    const B: &str = "01a18182-0bf0-7801-97bf-c91154132258";

    fn file(pid: u32, id: &str, start: &str) -> ClaudeSessionFile {
        ClaudeSessionFile {
            pid,
            session_id: id.into(),
            proc_start: start.into(),
        }
    }

    /// The shape Claude Code 2.1 writes, trimmed to what identity needs.
    #[test]
    fn a_claude_session_file_reads_its_identity() {
        let json = format!(
            r#"{{"pid":157653,"sessionId":"{A}","cwd":"/w","procStart":"51554631","tmux":"webapp:@232.%490","status":"idle"}}"#
        );
        assert_eq!(
            parse_claude_session(json.as_bytes()),
            Some(file(157_653, A, "51554631"))
        );
        assert_eq!(
            parse_claude_session(br#"{"pid":1,"sessionId":"x","procStart":"1"}"#),
            None
        );
        assert_eq!(parse_claude_session(br#"{"pid":1,"sessionId":"x"}"#), None);
        assert_eq!(parse_claude_session(b"not json"), None);
    }

    /// The start time read from `/proc` is the same decimal Claude writes.
    #[test]
    fn the_start_time_is_field_22_counted_after_the_command_name() {
        let stat =
            "157653 (claude (x) y) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 51554631 99";
        assert_eq!(linux_start_ticks(stat).as_deref(), Some("51554631"));
        assert_eq!(linux_start_ticks("1 (x) S 2"), None);
    }

    #[test]
    fn only_a_file_for_this_exact_process_counts() {
        let files = [file(7, A, "100"), file(7, A, "100")];
        // Mirrored copies of one file are one answer.
        assert_eq!(
            claude_conversation_from(7, Some("100"), &files),
            Conversation::Verified(A.into())
        );
        // A file left by an earlier process with the same pid is not this one.
        assert!(matches!(
            claude_conversation_from(7, Some("200"), &files),
            Conversation::Unknown(_)
        ));
        assert!(matches!(
            claude_conversation_from(8, Some("100"), &files),
            Conversation::Unknown(_)
        ));
        // Without a start time there is no identity to compare.
        assert!(matches!(
            claude_conversation_from(7, None, &files),
            Conversation::Unknown(_)
        ));
    }

    #[test]
    fn files_that_disagree_are_a_conflict_not_a_choice() {
        let files = [file(7, A, "100"), file(7, B, "100")];
        let Conversation::Conflict(ids) = claude_conversation_from(7, Some("100"), &files) else {
            panic!("two ids for one process must not resolve");
        };
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn oversized_files_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.json");
        std::fs::write(&path, vec![b' '; 70 * 1024]).unwrap();
        assert!(read_bounded(&path, MAX_SESSION_FILE).is_none());
        std::fs::write(&path, b"{}").unwrap();
        assert_eq!(
            read_bounded(&path, MAX_SESSION_FILE).as_deref(),
            Some(&b"{}"[..])
        );
    }

    #[test]
    fn session_files_are_found_under_each_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("profile");
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        std::fs::write(
            root.join("sessions/42.json"),
            format!(r#"{{"pid":42,"sessionId":"{A}","procStart":"9"}}"#),
        )
        .unwrap();
        let found = read_claude_sessions(42, &[dir.path().join("missing"), root]);
        assert_eq!(found, vec![file(42, A, "9")]);
    }

    /// This test's own process: on Linux its start time reads, and nothing
    /// names it, so it is unknown rather than guessed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_process_without_a_session_file_is_unknown() {
        let pid = std::process::id();
        assert!(process_start(pid).is_some());
        assert!(matches!(
            claude_conversation_from(pid, process_start(pid).as_deref(), &[]),
            Conversation::Unknown(_)
        ));
    }

    /// macOS: Claude writes `ps -o lstart` in UTC; tend reads the start in
    /// seconds. They are the same process only to the second.
    #[test]
    fn a_macos_proc_start_matches_the_same_second_only() {
        // Thu Nov 12 05:42:03 2026 UTC.
        let seconds = time::macros::datetime!(2026-11-12 05:42:03 UTC).unix_timestamp();
        let start = format!("epoch:{seconds}");
        assert!(same_start("Thu Nov 12 05:42:03 2026", &start));
        assert!(same_start(
            "Thu Nov  5 05:42:03 2026",
            &format!("epoch:{}", seconds - 7 * 86_400)
        ));
        assert!(!same_start("Thu Nov 12 05:42:04 2026", &start));
        // Read in local time (KST) it is another instant.
        assert!(!same_start("Thu Nov 12 14:42:03 2026", &start));
        assert!(!same_start("not a date", &start));
        assert!(!same_start("51554631", &start));
        // Linux writes the same decimal both ways.
        assert!(same_start("51554631", "51554631"));
        assert!(!same_start("51554631", "51554632"));
        let files = [file(7, A, "Thu Nov 12 05:42:03 2026")];
        assert_eq!(
            claude_conversation_from(7, Some(&start), &files),
            Conversation::Verified(A.into())
        );
    }

    /// This test's own process has a start time on every platform tend
    /// swaps on, so a session file can be matched to it.
    #[cfg(unix)]
    #[test]
    fn this_process_has_a_start_time() {
        let start = process_start(std::process::id()).expect("a start time");
        #[cfg(target_os = "linux")]
        assert!(start.parse::<u64>().is_ok());
        #[cfg(not(target_os = "linux"))]
        {
            let seconds: i64 = start.strip_prefix("epoch:").unwrap().parse().unwrap();
            let written = time::OffsetDateTime::from_unix_timestamp(seconds)
                .unwrap()
                .format(time::macros::format_description!(
                    "[weekday repr:short] [month repr:short] [day padding:space] [hour]:[minute]:[second] [year]"
                ))
                .unwrap();
            assert!(same_start(&written, &start), "{written} vs {start}");
        }
    }

    #[test]
    fn a_rollout_path_names_its_thread() {
        let path = Path::new(
            "/h/.codex/sessions/2026/11/10/rollout-2026-11-10T16-39-46-01a1c466-13a8-7d80-9b8c-752a2b822a25.jsonl",
        );
        assert_eq!(
            rollout_thread_id(path).as_deref(),
            Some("01a1c466-13a8-7d80-9b8c-752a2b822a25")
        );
        // Archived, misplaced, or not a rollout: no thread.
        for other in [
            "/h/.codex/archived_sessions/rollout-2026-11-10T16-39-46-01a1c466-13a8-7d80-9b8c-752a2b822a25.jsonl",
            "/h/.codex/sessions/2026/11/rollout-2026-11-10T16-39-46-01a1c466-13a8-7d80-9b8c-752a2b822a25.jsonl",
            "/h/.codex/sessions/2026/11/10/rollout-2026-11-10T16-39-46-not-a-uuid.jsonl",
            "/h/.codex/sessions/2026/11/10/history.jsonl",
            "/h/.codex/log/codex-tui.log",
        ] {
            assert_eq!(rollout_thread_id(Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn a_codex_process_is_on_the_one_rollout_it_has_open() {
        let rollout = |id: &str| {
            PathBuf::from(format!(
                "/h/.codex/sessions/2026/11/10/rollout-2026-11-10T16-39-46-{id}.jsonl"
            ))
        };
        let log = PathBuf::from("/h/.codex/log/codex-tui.log");
        assert_eq!(
            codex_conversation_from(Some(&[log.clone(), rollout(B), rollout(B)])),
            Conversation::Verified(B.into())
        );
        assert!(matches!(
            codex_conversation_from(Some(std::slice::from_ref(&log))),
            Conversation::Unknown(_)
        ));
        assert!(matches!(
            codex_conversation_from(None),
            Conversation::Unknown(_)
        ));
        assert!(matches!(
            codex_conversation_from(Some(&[rollout(A), rollout(B)])),
            Conversation::Conflict(_)
        ));
    }

    #[test]
    fn lsof_name_lines_are_paths() {
        let out = "p42\nf3\ntREG\nn/h/.codex/log/codex-tui.log\nf42\ntREG\nn/h/x y.jsonl\nf7\ntKQUEUE\nn[kqueue]\nf9\ntFIFO\nn/h/fifo.jsonl\nf10\nn/h/untyped\n";
        assert_eq!(
            parse_lsof_names(out),
            vec![
                PathBuf::from("/h/.codex/log/codex-tui.log"),
                PathBuf::from("/h/x y.jsonl")
            ]
        );
    }

    /// End to end on this host: a process holding a rollout open reads as
    /// on that thread, through `/proc/<pid>/fd` or `lsof`.
    #[cfg(unix)]
    #[test]
    fn an_open_rollout_is_read_from_the_live_process() {
        let dir = tempfile::tempdir().unwrap();
        let day = dir.path().join("sessions/2026/11/10");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-11-10T16-39-46-{B}.jsonl"));
        std::fs::write(
            &path,
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{B}\",\"source\":\"cli\"}}}}\n"
            ),
        )
        .unwrap();
        // A child of its own, so no other test's open files are in the way.
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("exec 3<\"$1\"; exec sleep 30")
            .arg("sh")
            .arg(&path)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut seen = codex_conversation(child.id());
        while seen != Conversation::Verified(B.into()) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            seen = codex_conversation(child.id());
        }
        let open = codex_open_rollout(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(seen, Conversation::Verified(B.into()));
        assert_eq!(
            open.map(|(id, opened)| (id, opened.canonicalize().unwrap())),
            Some((B.into(), path.canonicalize().unwrap()))
        );
    }

    #[test]
    fn a_rollout_is_on_the_thread_its_session_record_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.jsonl");
        let meta = |id: &str| {
            format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","source":"cli"}}}}"#)
        };
        std::fs::write(&path, format!("{}\n{{}}\n", meta(B))).unwrap();
        assert_eq!(rollout_meta_id(&path).as_deref(), Some(B));
        // A first record still being written, or another record type.
        std::fs::write(&path, meta(B)).unwrap();
        assert_eq!(rollout_meta_id(&path), None);
        std::fs::write(&path, "{\"type\":\"response_item\",\"payload\":{}}\n").unwrap();
        assert_eq!(rollout_meta_id(&path), None);
    }

    /// A FIFO at a rollout's name is refused, never waited on, and a
    /// symlink to a real rollout is not followed.
    #[cfg(unix)]
    #[test]
    fn a_fifo_or_symlink_at_a_rollout_name_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("r.jsonl");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let started = std::time::Instant::now();
        assert_eq!(rollout_meta_id(&fifo), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        let real = dir.path().join("real.jsonl");
        std::fs::write(
            &real,
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{B}\"}}}}\n"),
        )
        .unwrap();
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(rollout_meta_id(&real).as_deref(), Some(B));
        assert_eq!(rollout_meta_id(&link), None);
    }

    /// The same process switching rollouts between two listings (a `/new`)
    /// is not an answer.
    #[test]
    fn a_rollout_switch_between_listings_is_unstable() {
        let path = |id: &str| {
            PathBuf::from(format!(
                "/h/.codex/sessions/2026/11/10/rollout-2026-11-10T16-39-46-{id}.jsonl"
            ))
        };
        let log = PathBuf::from("/h/.codex/log/codex-tui.log");
        let a = [path(A), log.clone()];
        let a_again = [log.clone(), path(A), path(A)];
        let b = [path(B)];
        assert_eq!(open_rollouts(Some(&a)), open_rollouts(Some(&a_again)));
        assert_ne!(open_rollouts(Some(&a)), open_rollouts(Some(&b)));
        assert_ne!(open_rollouts(Some(&a)), open_rollouts(None));
    }

    #[test]
    fn a_claude_session_without_a_transcript_is_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("profile");
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        let session = format!(r#"{{"pid":42,"sessionId":"{A}","procStart":"7"}}"#);
        std::fs::write(root.join("sessions/42.json"), session).unwrap();
        let roots = [root.clone()];
        // Never prompted: a session file, no projects at all yet.
        assert_eq!(claude_saved_in(42, "7", A, &roots), Saved::No);
        // Another conversation's transcript is not this one.
        std::fs::create_dir_all(root.join("projects/-w")).unwrap();
        std::fs::write(root.join("projects/-w").join(format!("{B}.jsonl")), "{}\n").unwrap();
        assert_eq!(claude_saved_in(42, "7", A, &roots), Saved::No);
        // Its own transcript, in any project directory.
        std::fs::write(root.join("projects/-w").join(format!("{A}.jsonl")), "{}\n").unwrap();
        assert_eq!(claude_saved_in(42, "7", A, &roots), Saved::Yes);
        assert_eq!(claude_transcript_in(A, &roots), Saved::Yes);
    }

    #[test]
    fn a_claude_transcript_cannot_be_ruled_out_without_the_process_s_own_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("profile");
        std::fs::create_dir_all(root.join("projects/-w")).unwrap();
        // No session file names this process: where it writes is unknown.
        assert_eq!(
            claude_saved_in(42, "7", A, std::slice::from_ref(&root)),
            Saved::Unknown
        );
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        // One for another conversation, or left by an earlier process with
        // the same pid, does not count either.
        for file in [
            format!(r#"{{"pid":42,"sessionId":"{B}","procStart":"7"}}"#),
            format!(r#"{{"pid":42,"sessionId":"{A}","procStart":"6"}}"#),
        ] {
            std::fs::write(root.join("sessions/42.json"), file).unwrap();
            assert_eq!(
                claude_saved_in(42, "7", A, std::slice::from_ref(&root)),
                Saved::Unknown
            );
        }
        assert_eq!(claude_transcript_in("not-a-uuid", &[root]), Saved::Unknown);
        assert_eq!(claude_transcript_in(A, &[]), Saved::Unknown);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_project_is_not_an_absent_transcript() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("profile");
        let project = root.join("projects/-w");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(format!("{A}.jsonl")), "{}\n").unwrap();
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o000)).unwrap();
        let saved = claude_transcript_in(A, std::slice::from_ref(&root));
        std::fs::set_permissions(&project, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root can read anything; elsewhere the transcript cannot be seen.
        assert_ne!(saved, Saved::No);
    }

    #[test]
    fn only_a_lone_prompt_refused_for_the_limit_is_a_rejected_first_turn() {
        let prompt = r#"{"type":"user","message":{"role":"user","content":"fix the build"}}"#;
        let typed = r#"{"type":"user","message":{"role":"user","content":"something else"}}"#;
        let refused = r#"{"type":"assistant","message":{"model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"You've hit your limit · resets 3pm"}]},"error":"rate_limit","isApiErrorMessage":true}"#;
        let snapshot = r#"{"type":"file-history-snapshot","snapshot":{}}"#;
        assert_eq!(
            first_turn_of(
                &format!("{snapshot}\n{prompt}\n{refused}\n"),
                "fix the build"
            ),
            FirstTurn::RejectedForLimit
        );
        // A real answer, a tool's output, or a second prompt: work happened.
        let answer = r#"{"type":"assistant","message":{"model":"claude-opus-5-5","role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#;
        let tool = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"You've hit your limit · resets 3pm"}]}}"#;
        assert_eq!(
            first_turn_of(
                &format!("{prompt}\n{answer}\n{tool}\n{refused}"),
                "fix the build"
            ),
            FirstTurn::Other
        );
        assert_eq!(
            first_turn_of(&format!("{prompt}\n{refused}\n{prompt}"), "fix the build"),
            FirstTurn::Other
        );
        assert_eq!(first_turn_of(prompt, "fix the build"), FirstTurn::Other);
        // The person's own first prompt, refused, is not tend's to replay;
        // nor is a refusal before any prompt.
        assert_eq!(
            first_turn_of(&format!("{typed}\n{refused}"), "fix the build"),
            FirstTurn::Other
        );
        assert_eq!(
            first_turn_of(&format!("{refused}\n{prompt}"), "fix the build"),
            FirstTurn::Other
        );
        assert_eq!(first_turn_of("not json", "x"), FirstTurn::Unknown);
        assert_eq!(
            claude_first_turn("not-a-uuid", &[], "x", std::time::SystemTime::UNIX_EPOCH),
            FirstTurn::Unknown
        );
    }

    #[test]
    fn a_first_turn_needs_one_fresh_transcript_across_the_roots() {
        let id = "6f1c2b8e-2d4a-4c55-9a77-0f3b1c2d3e4f";
        let text = concat!(
            r#"{"type":"user","message":{"role":"user","content":"task"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"model":"<synthetic>","role":"assistant","content":[]},"error":"rate_limit","isApiErrorMessage":true}"#,
            "\n"
        );
        let write = |root: &Path| {
            std::fs::create_dir_all(root.join("projects/p")).unwrap();
            std::fs::write(root.join(format!("projects/p/{id}.jsonl")), text).unwrap();
        };
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        write(&one);
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let roots = [one.clone(), two.clone()];
        assert_eq!(
            claude_first_turn(id, &roots, "task", past),
            FirstTurn::RejectedForLimit
        );
        // Written before this launch: an old conversation's, not this one's.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(
            claude_first_turn(id, &roots, "task", later),
            FirstTurn::Unknown
        );
        // The same id in two account roots: ambiguous, so no proof.
        write(&two);
        assert_eq!(
            claude_first_turn(id, &roots, "task", past),
            FirstTurn::Unknown
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // A project that cannot be read may hold another copy.
            std::fs::remove_dir_all(two.join("projects/p")).unwrap();
            std::fs::create_dir_all(two.join("projects/q")).unwrap();
            std::fs::set_permissions(
                two.join("projects/q"),
                std::fs::Permissions::from_mode(0o000),
            )
            .unwrap();
            let blocked = claude_first_turn(id, &roots, "task", past);
            let readable = std::fs::read_dir(two.join("projects/q")).is_ok();
            std::fs::set_permissions(
                two.join("projects/q"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            // (Root reads it anyway; the check is for everyone else.)
            if !readable {
                assert_eq!(blocked, FirstTurn::Unknown);
            }
        }
        // One file reached through two roots is still one transcript.
        assert_eq!(
            claude_first_turn(id, &[one.clone(), one.join("..").join("one")], "task", past),
            FirstTurn::RejectedForLimit
        );
    }
}
