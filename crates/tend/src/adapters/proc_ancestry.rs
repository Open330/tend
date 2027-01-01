//! Process ancestry helpers — walk parent PID chain to recover information
//! the immediate caller's environment didn't carry.
//!
//! The motivating case: Claude Code's SDK (`claude --dangerously-skip-permissions`)
//! spawns sub-process Claude sessions whose environment **does not inherit
//! `TMUX_PANE`**. When their `Stop` / `UserPromptSubmit` hooks fire the
//! `tend hook claude` shell-out doesn't see a pane id, so the agent is
//! recorded with `pane: None` — invisible to `tend watch`'s attach action.
//!
//! Walking the ancestor chain almost always finds the SDK's parent, which is
//! the interactive `zsh` (or other shell) running inside a real tmux pane.
//! Matching that PID against `tmux list-panes`' `pane_pid` recovers the
//! correct attachment without changing how the SDK invokes itself.
//!
//! Linux reads one parent at a time via `/proc/<pid>/status`. macOS/BSD use
//! the crate's shared one-shot `ps` process snapshot from the hook adapter,
//! then feed its in-memory parent lookup into [`ancestor_in_set`].

use std::collections::HashSet;
use std::hash::BuildHasher;

/// Maximum number of parent links to follow when walking ancestry.
///
/// Real-world depth from a hook command up to the pane shell is 3–5
/// hops; 32 is well above any plausible working tree and bounds CPU /
/// I/O even if `/proc` returns garbage in a loop.
const MAX_DEPTH: usize = 32;

/// Read the parent PID of `pid` from `/proc/<pid>/status` on Linux.
/// Returns `None` for any failure (file missing, permission denied,
/// malformed content, non-Linux target).
#[cfg(target_os = "linux")]
pub fn parent_pid(pid: u32) -> Option<u32> {
    let content = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    parse_ppid_from_status(&content)
}

/// Portable fallback for hosts without Linux `/proc`. This path is only used
/// for the MCP ancestry recovery; hook reconciliation already takes a shared
/// one-shot process snapshot on macOS/BSD. A failed or unavailable `ps`
/// degrades cleanly to no ancestry match.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn parent_pid(pid: u32) -> Option<u32> {
    let output = std::process::Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

/// Windows keeps a child's parent pid after that parent has exited and its
/// pid has been reused, so this answers only while the process holding the pid
/// was created no later than the child. Hooks walk a whole snapshot first (see
/// `hook.rs`).
#[cfg(windows)]
pub fn parent_pid(pid: u32) -> Option<u32> {
    windows::parent_pid(pid)
}

#[cfg(windows)]
mod windows;

#[cfg(not(any(unix, windows)))]
pub fn parent_pid(_pid: u32) -> Option<u32> {
    None
}

/// Parse the `PPid:` field out of `/proc/<pid>/status` content.
///
/// Pulled out for direct testing — `parent_pid` itself is hard to unit
/// test because it touches the real filesystem.
#[cfg(target_os = "linux")]
pub(crate) fn parse_ppid_from_status(content: &str) -> Option<u32> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

/// Walk the parent chain starting at `start_pid` and return the first
/// ancestor PID present in `pids`. Returns `None` if nothing matches
/// within [`MAX_DEPTH`] hops or the chain terminates first.
///
/// `parent_of` is injected so tests can simulate arbitrary process trees
/// without touching `/proc`. Production code passes [`parent_pid`].
pub fn ancestor_in_set<F, S>(start_pid: u32, pids: &HashSet<u32, S>, parent_of: F) -> Option<u32>
where
    F: Fn(u32) -> Option<u32>,
    S: BuildHasher,
{
    let mut cur = start_pid;
    for _ in 0..MAX_DEPTH {
        let parent = parent_of(cur)?;
        // PID 1 is init; nothing to learn beyond that. Also guards
        // against pathological loops that report self-parent.
        if parent <= 1 || parent == cur {
            return None;
        }
        if pids.contains(&parent) {
            return Some(parent);
        }
        cur = parent;
    }
    None
}

/// Whether `start_pid` runs beneath Codex's **shared** `app-server`.
///
/// Codex 0.160+ attaches every TUI to one background `codex app-server
/// --managed-daemon` (`features.daemon_auto_start`). That server runs the
/// hooks, MCP servers, and shell commands of *every* attached thread, and all
/// of them inherit the environment of whichever pane happened to start the
/// server first. Its `$TMUX_PANE`/`$RMUX_PANE` therefore name an unrelated
/// pane, and trusting them makes one Codex speak as another. Callers use this
/// to distrust the inherited pane and identify the thread by its session id.
///
/// An `app-server` whose parent is an ordinary `codex` invocation is private
/// to that TUI (it lives in the TUI's pane), so its environment stays valid.
pub fn under_shared_codex_app_server(start_pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        shared_codex_app_server_in_ancestry(start_pid, parent_pid, |pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .ok()
                .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Ask for each ancestor alone instead of reading the whole process
        // table: hooks and IPC calls run this once per event, and a full
        // `ps -axo args` pass costs tens of milliseconds on a busy Mac.
        // The walk asks each pid for its parent and then its argv; one
        // query answers both.
        let seen = std::cell::RefCell::new(std::collections::HashMap::new());
        let lookup = |pid: u32| {
            seen.borrow_mut()
                .entry(pid)
                .or_insert_with(|| crate::process_snapshot::parent_and_cmdline(pid))
                .clone()
        };
        shared_codex_app_server_in_ancestry(
            start_pid,
            |pid| lookup(pid).and_then(|(parent, _)| parent),
            |pid| lookup(pid).map(|(_, cmdline)| cmdline),
        )
    }
}

/// [`under_shared_codex_app_server`] for this process, computed once. A hook
/// process asks twice (launch claim and pane resolution); its ancestry
/// cannot change in between.
pub fn self_under_shared_codex_app_server() -> bool {
    static ANSWER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANSWER.get_or_init(|| under_shared_codex_app_server(std::process::id()))
}

fn shared_codex_app_server_in_ancestry<P, A>(start_pid: u32, parent_of: P, argv_of: A) -> bool
where
    P: Fn(u32) -> Option<u32>,
    A: Fn(u32) -> Option<String>,
{
    let mut cur = start_pid;
    for _ in 0..MAX_DEPTH {
        let Some(parent) = parent_of(cur) else {
            return false;
        };
        if parent <= 1 || parent == cur {
            return false;
        }
        if let Some(argv) =
            argv_of(parent).filter(|argv| codex_subcommand(argv) == Some("app-server"))
        {
            // A managed daemon can remain a child of the first attached TUI.
            // Other TUIs still share it, so its inherited pane is not theirs.
            if argv
                .split(|c: char| c == '\0' || c.is_whitespace())
                .any(|arg| arg == "--managed-daemon")
            {
                return true;
            }
            // Owned by a TUI (`codex`, `codex resume …`) → private server.
            let owner = parent_of(parent).and_then(&argv_of);
            return !owner.is_some_and(|argv| {
                codex_subcommand(&argv).is_some_and(|sub| sub != "app-server")
            });
        }
        cur = parent;
    }
    false
}

/// Who runs a command, as far as the processes above it tell.
///
/// This catches an agent that acts for the person in passing. It is no
/// security boundary: a program of the same user can always step out of its
/// own process tree. In particular a command whose parent became launchd or
/// init (`nohup … &`, a double fork, a new `tmux` window) reads as
/// [`Caller::Person`], whether an agent or an SSH session started it.
///
/// Windows does not reparent orphans, so a broken chain is refused there; a
/// new rmux window, a program opened through Explorer and a forged parent
/// (`PROC_THREAD_ATTRIBUTE_PARENT_PROCESS`) still read as the person, and an
/// SSH session never does (`windows.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// An agent process is above it.
    Agent,
    /// No agent and, on macOS, no SSH session is above it, up to the root of
    /// the process tree. On Linux an SSH session reads as this too. On Windows
    /// it means the chain reached the desktop or an rmux server.
    Person,
    /// macOS: no agent is above it, but it came in over SSH with a terminal.
    /// A person does that, and so can an agent: one on another host
    /// (`ssh -tt`), or one on this host through `ssh -tt localhost`, whose
    /// process is not above the command either.
    PersonOverSsh,
    /// macOS and Windows: as [`Caller::PersonOverSsh`], without a terminal that
    /// can be told. A script of
    /// the person's, a Fleet relay and an agent all start one alike.
    SshNoTerminal,
}

/// Who runs `start_pid`: whether an agent process (`claude`, `codex`, …) is
/// among its ancestors, as for a command an agent's tool call runs, however
/// deep. `None` when that cannot be told, as when the chain could not be read
/// to its end.
#[must_use]
pub fn caller_in_ancestry(start_pid: u32) -> Option<Caller> {
    #[cfg(target_os = "linux")]
    {
        let agent = agent_in_ancestry_with(start_pid, parent_pid, |pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .ok()
                .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        })?;
        Some(if agent { Caller::Agent } else { Caller::Person })
    }
    #[cfg(windows)]
    {
        caller_in_ancestry_since(start_pid, windows::born(start_pid)?)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let seen = std::cell::RefCell::new(std::collections::HashMap::new());
        let lookup = |pid: u32| {
            seen.borrow_mut()
                .entry(pid)
                .or_insert_with(|| {
                    // Another user's process answers with no parent.
                    crate::process_snapshot::parent_and_cmdline(pid)
                        .filter(|(parent, _)| parent.is_some())
                        .or_else(|| terminal_root_parent_and_cmdline(pid))
                })
                .clone()
        };
        caller_with(
            start_pid,
            |pid| lookup(pid).and_then(|(parent, _)| parent),
            |pid| lookup(pid).map(|(_, cmdline)| cmdline),
            || has_terminal(start_pid),
        )
    }
}

/// When `pid` was created, which with the pid names one process. Windows
/// reuses pids quickly, so a caller noted at connect is checked against this
/// later. `None` elsewhere, and when it cannot be read.
#[must_use]
pub fn process_born(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        windows::born(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

/// [`caller_in_ancestry`] for the process of `start_pid` created at `born`
/// ([`process_born`]).
#[cfg(windows)]
#[must_use]
pub fn caller_in_ancestry_since(start_pid: u32, born: u64) -> Option<Caller> {
    windows::caller(start_pid, born)
}

/// [`caller_in_ancestry`] over injected lookups.
#[cfg(all(unix, not(target_os = "linux")))]
fn caller_with<P, A, T>(start_pid: u32, parent_of: P, argv_of: A, terminal: T) -> Option<Caller>
where
    P: Fn(u32) -> Option<u32>,
    A: Fn(u32) -> Option<String>,
    T: Fn() -> bool,
{
    let over_ssh = std::cell::Cell::new(false);
    let agent = agent_in_ancestry_with(start_pid, parent_of, |pid| {
        let argv = argv_of(pid)?;
        if is_sshd(&argv) {
            over_ssh.set(true);
        }
        Some(argv)
    })?;
    Some(match (agent, over_ssh.get()) {
        (true, _) => Caller::Agent,
        (false, false) => Caller::Person,
        (false, true) if terminal() => Caller::PersonOverSsh,
        (false, true) => Caller::SshNoTerminal,
    })
}

/// [`crate::process_snapshot::parent_and_cmdline`] for the root process every
/// SSH or Terminal session hangs from. macOS refuses that direct query across
/// users, so a person there could never be told from an agent; `ps` is setuid
/// root and may read it. Any other unreadable ancestor stays `None`, and the
/// caller still refuses.
#[cfg(all(unix, not(target_os = "linux")))]
fn terminal_root_parent_and_cmdline(pid: u32) -> Option<(Option<u32>, String)> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-ww", "-o", "uid=,ppid=,args=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_terminal_root(&String::from_utf8_lossy(&output.stdout))
}

/// `ps -o uid=,ppid=,args=` for one process, when it is root's `sshd` or
/// `login`.
#[cfg(all(unix, not(target_os = "linux")))]
fn parse_terminal_root(row: &str) -> Option<(Option<u32>, String)> {
    let (uid, row) = row.trim().split_once(char::is_whitespace)?;
    let (parent, cmdline) = row.trim().split_once(char::is_whitespace)?;
    let cmdline = cmdline.trim();
    let program = cmdline.split_whitespace().next()?;
    (uid == "0" && (is_sshd(cmdline) || crate::shell::program_name(program) == "login"))
        .then_some((Some(parent.parse().ok()?), cmdline.to_owned()))
}

/// Whether a process title is `sshd`'s. Its own `@notty` does not say whether
/// this command has a terminal, since a shared connection names the terminals
/// of its other sessions ([`has_terminal`] asks).
#[cfg(all(unix, not(target_os = "linux")))]
fn is_sshd(cmdline: &str) -> bool {
    let program = cmdline.split_whitespace().next().unwrap_or_default();
    matches!(
        crate::shell::program_name(program.trim_end_matches(':')),
        "sshd" | "sshd-session"
    )
}

/// Whether `pid` has a controlling terminal.
#[cfg(all(unix, not(target_os = "linux")))]
fn has_terminal(pid: u32) -> bool {
    std::process::Command::new("/bin/ps")
        .args(["-o", "tty=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|output| {
            let tty = String::from_utf8_lossy(&output.stdout);
            output.status.success() && !tty.trim().is_empty() && !tty.contains('?')
        })
}

/// Whether a command line (NUL- or space-separated) runs an agent: any of
/// its words names an agent program, so a path with spaces in it or a
/// launcher in front (`node …/cli.js`, `aas exec`) still counts, or it runs
/// an agent's package. A word that only looks like one (an argument named
/// `codex`) refuses a person too; that is the safe side.
fn runs_an_agent(argv: &str) -> bool {
    const PACKAGES: [&str; 4] = [
        "@anthropic-ai/claude-code",
        "/claude/versions/",
        "@openai/codex",
        "/codex/codex-",
    ];
    argv.split(|c: char| c == '\0' || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .any(|word| crate::discovery::classify_command(word).is_some())
        || PACKAGES.iter().any(|package| argv.contains(package))
}

/// Whether an agent is among `start_pid`'s ancestors, over injected lookups.
pub fn agent_in_ancestry_with<P, A>(start_pid: u32, parent_of: P, argv_of: A) -> Option<bool>
where
    P: Fn(u32) -> Option<u32>,
    A: Fn(u32) -> Option<String>,
{
    let mut cur = start_pid;
    for _ in 0..MAX_DEPTH {
        let parent = parent_of(cur)?;
        if parent <= 1 || parent == cur {
            return Some(false);
        }
        let argv = argv_of(parent)?;
        if runs_an_agent(&argv) {
            return Some(true);
        }
        cur = parent;
    }
    None
}

/// Codex global options that take their value as the next argument.
#[doc(hidden)]
pub const CODEX_VALUE_OPTIONS: &[&str] = &[
    "-c",
    "--config",
    "--enable",
    "--disable",
    "-i",
    "--image",
    "-m",
    "--model",
    "--local-provider",
    "-p",
    "--profile",
    "-s",
    "--sandbox",
    "-a",
    "--ask-for-approval",
    "-C",
    "--cd",
    "--add-dir",
];

/// For a `codex …` command line (NUL- or space-separated), the first argument
/// after the program and its global options, or `""` when there is none.
/// `None` when the program is not `codex`.
///
/// Options come before the subcommand, so `codex -c key=value app-server`
/// is an app-server, not a `-c` command.
pub fn codex_subcommand(command_line: &str) -> Option<&str> {
    let mut args = command_line
        .split(|c: char| c == '\0' || c.is_whitespace())
        .filter(|arg| !arg.is_empty());
    let program = args.next()?;
    (crate::shell::program_name(program) == "codex").then(|| {
        while let Some(arg) = args.next() {
            if !arg.starts_with('-') {
                return arg;
            }
            if CODEX_VALUE_OPTIONS.contains(&arg) {
                args.next();
            }
        }
        ""
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_anywhere_above_the_caller_is_found_and_a_broken_chain_is_not_a_no() {
        // tend <- zsh -c <- claude <- zsh <- tmux, as an agent's tool call.
        let tree: HashMap<u32, (u32, &str)> = [
            (50, (40, "tend review close x --host h")),
            (40, (30, "/bin/zsh -c tend review close")),
            (30, (20, "/Users/me/.local/bin/claude --resume abc")),
            (20, (10, "-zsh")),
            (10, (1, "tmux new-session")),
        ]
        .into_iter()
        .collect();
        let parent = |pid: u32| tree.get(&pid).map(|(parent, _)| *parent);
        let argv = |pid: u32| tree.get(&pid).map(|(_, argv)| (*argv).to_owned());
        assert_eq!(agent_in_ancestry_with(50, parent, argv), Some(true));
        // The person's shell: nothing above it is an agent.
        assert_eq!(agent_in_ancestry_with(20, parent, argv), Some(false));
        // A path with spaces, NUL-separated as Linux gives it, and an agent
        // behind a launcher.
        let spaced = |pid: u32| match pid {
            30 => Some("/opt/My Tools/codex\0app-server\0--managed-daemon".to_owned()),
            _ => argv(pid),
        };
        assert_eq!(agent_in_ancestry_with(50, parent, spaced), Some(true));
        let node = |pid: u32| match pid {
            30 => Some(
                "node /opt/lib/node_modules/@anthropic-ai/claude-code/cli.js --resume x".to_owned(),
            ),
            _ => argv(pid),
        };
        assert_eq!(agent_in_ancestry_with(50, parent, node), Some(true));
        let native = |pid: u32| match pid {
            30 => Some("/Users/me/.local/share/claude/versions/2.1.330 --resume x".to_owned()),
            _ => argv(pid),
        };
        assert_eq!(agent_in_ancestry_with(50, parent, native), Some(true));
        // A parent that cannot be read cannot be told.
        let unreadable = |pid: u32| (pid != 30).then(|| argv(pid)).flatten();
        assert_eq!(agent_in_ancestry_with(50, parent, unreadable), None);
    }
    use std::collections::HashMap;

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_ppid_from_realistic_status_blob() {
        let blob = "\
Name:\tbash
Umask:\t0022
State:\tS (sleeping)
Tgid:\t12345
Ngid:\t0
Pid:\t12345
PPid:\t12340
TracerPid:\t0
";
        assert_eq!(parse_ppid_from_status(blob), Some(12340));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_ppid_field_returns_none() {
        let blob = "Name:\tno-ppid-here\nPid:\t1\n";
        assert_eq!(parse_ppid_from_status(blob), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn malformed_ppid_value_returns_none() {
        let blob = "PPid:\tnot-a-number\n";
        assert_eq!(parse_ppid_from_status(blob), None);
    }

    /// Walk a synthetic 5-deep chain and confirm we stop at the first
    /// ancestor inside `pids`. Mirrors the SDK case: hook → sh → claude →
    /// zsh (pane shell, the match) → tmux server.
    #[test]
    fn ancestor_in_set_finds_first_match_in_chain() {
        let chain = [(100, 99), (99, 98), (98, 97), (97, 96), (96, 1)];
        let parent_of = |pid: u32| {
            chain
                .iter()
                .find(|(child, _)| *child == pid)
                .map(|(_, p)| *p)
        };
        let pids: HashSet<u32> = [97].into_iter().collect();
        assert_eq!(ancestor_in_set(100, &pids, parent_of), Some(97));
    }

    #[test]
    fn ancestor_in_set_returns_none_when_no_match() {
        let chain = [(50, 49), (49, 48), (48, 1)];
        let parent_of = |pid: u32| {
            chain
                .iter()
                .find(|(child, _)| *child == pid)
                .map(|(_, p)| *p)
        };
        let pids: HashSet<u32> = [999].into_iter().collect();
        assert_eq!(ancestor_in_set(50, &pids, parent_of), None);
    }

    #[test]
    fn ancestor_in_set_stops_at_init() {
        // Even if PID 1 is in the set, treat it as the chain terminator.
        let parent_of = |pid: u32| if pid == 5 { Some(1) } else { None };
        let pids: HashSet<u32> = [1].into_iter().collect();
        assert_eq!(ancestor_in_set(5, &pids, parent_of), None);
    }

    #[test]
    fn ancestor_in_set_breaks_self_parent_loops() {
        // A pathological /proc state where a pid reports itself as its
        // own parent must not spin forever or panic.
        let parent_of = |pid: u32| Some(pid);
        let pids: HashSet<u32> = [42].into_iter().collect();
        assert_eq!(ancestor_in_set(42, &pids, parent_of), None);
    }

    #[test]
    fn ancestor_in_set_caps_at_max_depth() {
        // A long unmatched chain should give up rather than hammer
        // `/proc` indefinitely. Each hop returns `prev - 1`.
        let parent_of = |pid: u32| if pid > 1 { Some(pid - 1) } else { None };
        let pids: HashSet<u32> = [0].into_iter().collect();
        assert_eq!(ancestor_in_set(10_000, &pids, parent_of), None);
    }

    fn tree(entries: &[(u32, u32, &str)]) -> (HashMap<u32, u32>, HashMap<u32, String>) {
        (
            entries.iter().map(|(pid, ppid, _)| (*pid, *ppid)).collect(),
            entries
                .iter()
                .map(|(pid, _, argv)| (*pid, (*argv).to_string()))
                .collect(),
        )
    }

    fn shared(entries: &[(u32, u32, &str)], start: u32) -> bool {
        let (parents, argv) = tree(entries);
        shared_codex_app_server_in_ancestry(
            start,
            |pid| parents.get(&pid).copied(),
            |pid| argv.get(&pid).cloned(),
        )
    }

    /// The live layout that made every Codex speak as `%9`: the managed
    /// daemon is a child of the daemon's update loop, not of any TUI.
    #[test]
    fn managed_app_server_children_are_shared() {
        let entries = [
            (
                100,
                1,
                "/opt/codex/bin/codex\0app-server\0daemon\0pid-update-loop",
            ),
            (
                200,
                100,
                "/opt/codex/bin/codex\0app-server\0--listen\0unix://\0--managed-daemon",
            ),
            (300, 200, "tend\0mcp"),
            (310, 200, "/bin/sh\0-c\0tend hook codex --event Stop"),
            (311, 310, "tend\0hook\0codex"),
        ];
        assert!(shared(&entries, 300));
        assert!(shared(&entries, 311));
    }

    #[test]
    fn managed_daemon_is_shared_even_while_its_original_tui_is_the_parent() {
        for tui in [
            "codex\0--yolo",
            "codex\0--yolo\0review this project",
            "codex\0resume\0thread-1",
        ] {
            let entries = [
                (100, 1, tui),
                (
                    200,
                    100,
                    "codex\0app-server\0--listen\0unix://\0--managed-daemon",
                ),
                (300, 200, "tend\0mcp"),
                (310, 200, "sh\0-c\0tend hook codex"),
                (311, 310, "tend\0hook\0codex"),
            ];
            assert!(shared(&entries, 300), "{tui:?}");
            assert!(shared(&entries, 311), "{tui:?}");
            let mut private = entries;
            private[1].2 = "codex\0app-server\0--listen\0unix://";
            assert!(
                !shared(&private, 311),
                "private TUI-owned server must stay private"
            );
        }
    }

    #[test]
    fn app_server_reparented_to_init_is_shared() {
        let entries = [
            (200, 1, "codex app-server --listen unix://"),
            (300, 200, "tend mcp"),
        ];
        assert!(shared(&entries, 300));
    }

    #[test]
    fn tui_owned_or_pane_processes_are_not_shared() {
        let entries = [
            (10, 1, "-zsh"),
            (20, 10, "node /usr/bin/codex --yolo"),
            (
                21,
                20,
                "/vendor/bin/codex --yolo resume 01a0f037-0aec-77b0-8782-647a69e14f08",
            ),
            (22, 21, "codex app-server"),
            (30, 22, "tend mcp"),
            (40, 21, "tend mcp"),
            (50, 10, "claude"),
            (51, 50, "tend mcp"),
        ];
        assert!(
            !shared(&entries, 30),
            "a TUI's private server keeps its pane env"
        );
        assert!(!shared(&entries, 40));
        assert!(!shared(&entries, 51));
    }

    /// The SSH and Terminal case: root owns `sshd-session` and `login`, and
    /// macOS answers nothing about them to the direct query.
    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_terminals_root_ancestor_is_read_past_the_user_boundary() {
        assert_eq!(
            parse_terminal_root("    0     1 sshd-session: me [postauth]\n"),
            Some((Some(1), "sshd-session: me [postauth]".to_owned()))
        );
        assert_eq!(
            parse_terminal_root("    0   812 login -fp me"),
            Some((Some(812), "login -fp me".to_owned()))
        );
        for row in [
            "  0  9 sudo -u me claude --resume a",
            "  0  9 /usr/sbin/cron",
            "  0  9 (claude)",
            "  0  9 (login)",
            // Not root's: anyone can name a program `login`.
            "  501  9 login -fp me",
            "  501  9 sshd-session: me@ttys001",
            "  0  9 ",
            "",
        ] {
            assert_eq!(parse_terminal_root(row), None, "{row}");
        }
        assert!(terminal_root_parent_and_cmdline(1).is_none(), "launchd");

        assert!(is_sshd("sshd-session: me@notty  "));
        assert!(is_sshd("/usr/sbin/sshd -D"));
        assert!(!is_sshd("ssh me@host"));
        assert!(!has_terminal(1), "launchd has none");
    }

    /// An SSH terminal is its own answer, never a plain person.
    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn a_person_over_ssh_is_told_from_one_at_this_host() {
        let answer = |entries: &[(u32, u32, &str)], terminal: bool| {
            caller_with(
                50,
                |pid| entries.iter().find(|e| e.0 == pid).map(|e| e.1),
                |pid| entries.iter().find(|e| e.0 == pid).map(|e| e.2.to_owned()),
                || terminal,
            )
        };
        let ssh = [
            (50, 40, "tend review decline"),
            (40, 30, "-zsh"),
            (30, 20, "sshd-session: me@ttys001"),
            (20, 1, "sshd-session: me [priv]"),
        ];
        assert_eq!(answer(&ssh, true), Some(Caller::PersonOverSsh));
        assert_eq!(answer(&ssh, false), Some(Caller::SshNoTerminal));

        let mut agent = ssh;
        agent[1].2 = "claude --resume a";
        assert_eq!(answer(&agent, true), Some(Caller::Agent));
        assert_eq!(answer(&agent, false), Some(Caller::Agent));

        let terminal_app = [
            (50, 40, "tend review decline"),
            (40, 30, "-zsh"),
            (30, 20, "login -fp me"),
            (
                20,
                1,
                "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal",
            ),
        ];
        assert_eq!(answer(&terminal_app, true), Some(Caller::Person));
        assert_eq!(answer(&terminal_app[..2], true), None, "a broken chain");
    }

    /// Prints this run's own answer, to compare over `ssh`, `ssh -tt` and a
    /// Terminal tab: `cargo test … this_process -- --ignored --nocapture`.
    #[cfg(unix)]
    #[test]
    #[ignore = "reports the environment it runs in"]
    fn this_process_reports_whether_an_agent_runs_it() {
        println!("caller: {:?}", caller_in_ancestry(std::process::id()));
    }

    #[test]
    fn codex_subcommand_requires_the_codex_program() {
        assert_eq!(
            codex_subcommand("/x/bin/codex\0app-server\0--listen"),
            Some("app-server")
        );
        assert_eq!(codex_subcommand("codex"), Some(""));
        assert_eq!(codex_subcommand("tend app-server"), None);
        assert_eq!(codex_subcommand("/x/codex-code-mode-host app-server"), None);
        assert_eq!(codex_subcommand(""), None);
    }

    #[test]
    fn codex_subcommand_skips_global_options() {
        assert_eq!(
            codex_subcommand("codex -c features.code_mode_host=true app-server --listen unix://"),
            Some("app-server")
        );
        assert_eq!(
            codex_subcommand("codex\0--profile\0work\0--yolo\0resume\0id"),
            Some("resume")
        );
        assert_eq!(
            codex_subcommand("codex --config=a=b app-server"),
            Some("app-server")
        );
        assert_eq!(codex_subcommand("codex --yolo --no-alt-screen"), Some(""));
        assert_eq!(codex_subcommand("codex -m gpt-5 -c x=y"), Some(""));
    }
}
