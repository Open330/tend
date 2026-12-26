//! Lightweight process-table snapshot shared by OS process-tree scanners.
//!
//! On Unix hosts that are not Linux the cheapest portable primitive is a
//! single `ps` pass over the whole process table. Callers then walk this in
//! memory instead of spawning `ps`/`pgrep` once per pane.
//!
//! Windows has neither `/proc` nor `ps`; its arm reads the same table through
//! `sysinfo`, which wraps the Win32 process APIs without unsafe code here.

use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub depth: u8,
    pub comm: String,
    pub cmdline: String,
}

// The whole-table snapshot is only walked on non-Linux hosts (Linux reads
// `/proc` directly), so on Linux every method here is legitimately unused.
// Suppress dead_code there rather than duplicate the type behind cfgs.
#[cfg_attr(target_os = "linux", allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub struct ProcessTable {
    by_pid: HashMap<u32, ProcessInfo>,
    children_by_parent: HashMap<u32, Vec<u32>>,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
impl ProcessTable {
    /// Nothing was read (a failed `ps`).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_pid.is_empty()
    }

    pub fn from_processes(processes: impl IntoIterator<Item = ProcessInfo>) -> Self {
        let mut table = Self::default();
        for mut process in processes {
            process.depth = 0;
            table
                .children_by_parent
                .entry(process.parent_pid)
                .or_default()
                .push(process.pid);
            table.by_pid.insert(process.pid, process);
        }
        table
    }

    pub fn children(&self, pid: u32) -> &[u32] {
        self.children_by_parent.get(&pid).map_or(&[], Vec::as_slice)
    }

    pub fn comm(&self, pid: u32) -> Option<&str> {
        self.by_pid.get(&pid).map(|process| process.comm.as_str())
    }

    pub fn get(&self, pid: u32) -> Option<&ProcessInfo> {
        self.by_pid.get(&pid)
    }

    pub fn processes(&self) -> impl Iterator<Item = &ProcessInfo> {
        self.by_pid.values()
    }

    pub fn descendants(&self, root: u32, max_depth: u8, max_nodes: usize) -> Vec<ProcessInfo> {
        self.descendants_walk(root, max_depth, max_nodes).0
    }

    /// [`Self::descendants`], and whether the walk reached every descendant:
    /// `false` when a process lay past `max_depth` or the walk stopped at
    /// `max_nodes` with more to visit.
    pub fn descendants_walk(
        &self,
        root: u32,
        max_depth: u8,
        max_nodes: usize,
    ) -> (Vec<ProcessInfo>, bool) {
        let mut whole = true;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut queue: VecDeque<(u32, u8)> = self
            .children(root)
            .iter()
            .copied()
            .map(|pid| (pid, 1))
            .collect();

        while let Some((pid, depth)) = queue.pop_front() {
            if !seen.insert(pid) {
                continue;
            }
            if depth > max_depth || out.len() >= max_nodes {
                whole = false;
                continue;
            }
            let Some(process) = self.by_pid.get(&pid) else {
                continue;
            };
            for child in self.children(pid) {
                queue.push_back((*child, depth.saturating_add(1)));
            }
            let mut process = process.clone();
            process.depth = depth;
            out.push(process);
        }
        (out, whole)
    }
}

/// Read only PID relationships for a hook ancestry walk on macOS/BSD.
///
/// This deliberately avoids the full `args` column used by workload scans:
/// hooks only need parent IDs, and may run many times during an agent turn.
/// One small `ps` snapshot is both cheaper and avoids needlessly reading
/// command-line arguments that can contain sensitive values.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn read_parent_pid_map() -> HashMap<u32, u32> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid="])
        .output()
        .ok();
    let Some(output) = output.filter(|o| o.status.success()) else {
        tracing::debug!("parent-pid snapshot unavailable: `ps -axo` did not succeed");
        return HashMap::new();
    };
    parse_parent_pid_map(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn parse_parent_pid_map(stdout: &str) -> HashMap<u32, u32> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (Some(pid), Some(parent_pid)) = (parts.next(), parts.next()) else {
                return None;
            };
            Some((pid.parse().ok()?, parent_pid.parse().ok()?))
        })
        .collect()
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn read_current_process_table() -> ProcessTable {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,args="])
        .output()
        .ok();
    let Some(output) = output.filter(|o| o.status.success()) else {
        // A failed/killed `ps` here silently degrades discovery and workload
        // detection (agents/workloads appear to vanish with nothing logged),
        // so leave a breadcrumb for `tend logs`/RUST_LOG debugging.
        tracing::debug!("process-table snapshot unavailable: `ps -axo` did not succeed");
        return ProcessTable::default();
    };
    parse_ps_table(&String::from_utf8_lossy(&output.stdout))
}

/// How long the reconciler waits for one process-table read. `ps` takes about
/// a tenth of a second even on a busy Mac, but now and then one stands still
/// for minutes.
#[cfg_attr(windows, allow(dead_code))]
pub const PROCESS_TABLE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// [`read_current_process_table`] that gives up after `deadline`. `None` when
/// the table was not read, so the caller can keep what it knew instead of
/// taking an empty table for a host with no processes.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn read_process_table_within(deadline: std::time::Duration) -> Option<ProcessTable> {
    static READER: BoundedReader = BoundedReader::new();
    read_process_table_with(&READER, deadline)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_process_table_with(
    reader: &'static BoundedReader,
    deadline: std::time::Duration,
) -> Option<ProcessTable> {
    let mut command = std::process::Command::new("ps");
    command.args(["-axo", "pid=,ppid=,args="]);
    let stdout = reader.read(command, deadline)?;
    Some(parse_ps_table(&String::from_utf8_lossy(&stdout)))
}

/// The table is read in-process here, with no child to wait for.
#[cfg(all(not(unix), not(target_os = "linux")))]
pub fn read_process_table_within(_deadline: std::time::Duration) -> Option<ProcessTable> {
    Some(read_current_process_table()).filter(|table| !table.is_empty())
}

/// Runs one command at a time and waits for its output no longer than a
/// deadline. The command is started, read and reaped on its own thread:
/// starting it can stand still as well, and a child stuck in the kernel does
/// not die when killed. While an abandoned one is still there no other is
/// started, so a stuck host does not collect them.
#[cfg(unix)]
pub(crate) struct BoundedReader(std::sync::Mutex<ReaderState>);

#[cfg(unix)]
struct ReaderState {
    last_id: u64,
    run: Option<ReaderRun>,
}

#[cfg(unix)]
struct ReaderRun {
    id: u64,
    since: std::time::Instant,
    warned: Option<std::time::Instant>,
    /// Set once started; taken out again to be reaped.
    child: Option<std::process::Child>,
}

#[cfg(unix)]
impl BoundedReader {
    /// How often a command that does not end is logged again.
    const WARN_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

    pub(crate) const fn new() -> Self {
        Self(std::sync::Mutex::new(ReaderState {
            last_id: 0,
            run: None,
        }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ReaderState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The standard output of `command`; `None` when it failed, did not end
    /// within `deadline`, or an earlier one has not ended.
    pub(crate) fn read(
        &'static self,
        command: std::process::Command,
        deadline: std::time::Duration,
    ) -> Option<Vec<u8>> {
        /// Frees the reader however its thread ends.
        struct Free(&'static BoundedReader, u64);
        impl Drop for Free {
            fn drop(&mut self) {
                let mut state = self.0.state();
                if state.run.as_ref().is_some_and(|run| run.id == self.1) {
                    state.run = None;
                }
            }
        }

        let free = Free(self, self.begin(deadline)?);
        let id = free.1;
        let (send, receive) = std::sync::mpsc::channel();
        // A thread that cannot be started drops `free` with its closure.
        std::thread::Builder::new()
            .name("bounded-read".into())
            .spawn(move || {
                let stdout = free.0.run(id, command);
                drop(free);
                let _ = send.send(stdout);
            })
            .ok()?;
        if let Ok(stdout) = receive.recv_timeout(deadline) {
            if stdout.is_none() {
                tracing::debug!("process-table read failed: `ps` did not succeed");
            }
            return stdout;
        }
        let mut state = self.state();
        if let Some(run) = state.run.as_mut().filter(|run| run.id == id) {
            if let Some(child) = &mut run.child {
                let _ = child.kill();
            }
            run.warn();
        }
        None
    }

    /// Claim the reader for a new run, or `None` while an earlier one is
    /// there. One past `deadline` is killed (again: it may have started only
    /// after its caller gave up), and forgotten once its child is gone, even
    /// if something else still holds its pipe open.
    fn begin(&self, deadline: std::time::Duration) -> Option<u64> {
        let mut state = self.state();
        if let Some(run) = &mut state.run {
            let mut gone = false;
            if run.since.elapsed() >= deadline {
                if let Some(child) = &mut run.child {
                    let _ = child.kill();
                    gone = matches!(child.try_wait(), Ok(Some(_)));
                }
                run.warn();
            }
            if !gone {
                return None;
            }
        }
        state.last_id += 1;
        let id = state.last_id;
        state.run = Some(ReaderRun {
            id,
            since: std::time::Instant::now(),
            warned: None,
            child: None,
        });
        Some(id)
    }

    fn run(&self, id: u64, mut command: std::process::Command) -> Option<Vec<u8>> {
        use std::io::Read as _;
        let mut child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take();
        // Only a run whose child is known is ever forgotten, so this one is
        // still the current run.
        self.state().run.as_mut()?.child = Some(child);
        let mut bytes = Vec::new();
        let read = stdout.is_some_and(|mut stdout| stdout.read_to_end(&mut bytes).is_ok());
        // Taken out first: waiting must not hold the lock a caller needs.
        let mut child = self
            .state()
            .run
            .as_mut()
            .filter(|run| run.id == id)?
            .child
            .take()?;
        let status = child.wait().ok()?;
        (read && status.success()).then_some(bytes)
    }
}

#[cfg(unix)]
impl ReaderRun {
    fn warn(&mut self) {
        if self
            .warned
            .is_none_or(|at| at.elapsed() >= BoundedReader::WARN_EVERY)
        {
            self.warned = Some(std::time::Instant::now());
            tracing::warn!(
                waited_secs = self.since.elapsed().as_secs(),
                "`ps` has not answered; keeping what the last process scan found",
            );
        }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn parse_ps_table(stdout: &str) -> ProcessTable {
    let processes = stdout.lines().filter_map(|line| {
        let mut parts = line.split_whitespace();
        let (Some(pid), Some(parent_pid), Some(argv0)) = (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let (Ok(pid), Ok(parent_pid)) = (pid.parse(), parent_pid.parse()) else {
            return None;
        };
        let cmdline = std::iter::once(argv0)
            .chain(parts)
            .collect::<Vec<_>>()
            .join(" ");
        Some(ProcessInfo {
            pid,
            parent_pid,
            depth: 0,
            comm: argv0.to_string(),
            cmdline,
        })
    });
    ProcessTable::from_processes(processes)
}

// --- Windows ------------------------------------------------------------------
//
// rmux reports each pane's shell pid (`#{pane_pid}`) but only ever the shell as
// `#{pane_current_command}`: a console has no foreground process group to ask.
// The agent running in that shell is found here instead, as its child.

#[cfg(windows)]
fn system_processes(with_cmd: bool) -> sysinfo::System {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut system = System::new();
    let kind = if with_cmd {
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always)
    } else {
        ProcessRefreshKind::nothing()
    };
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    system
}

#[cfg(windows)]
pub fn read_parent_pid_map() -> HashMap<u32, u32> {
    system_processes(false)
        .processes()
        .values()
        .filter_map(|process| Some((process.pid().as_u32(), process.parent()?.as_u32())))
        .collect()
}

#[cfg(windows)]
pub fn read_current_process_table() -> ProcessTable {
    let system = system_processes(true);
    let processes = system.processes().values().map(|process| {
        let argv: Vec<String> = process
            .cmd()
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        // `comm` mirrors `ps`'s argv[0]; a process whose command line could
        // not be read (another user's, a protected one) still has a name.
        let comm = argv
            .first()
            .cloned()
            .unwrap_or_else(|| process.name().to_string_lossy().into_owned());
        let cmdline = if argv.is_empty() {
            comm.clone()
        } else {
            argv.join(" ")
        };
        ProcessInfo {
            pid: process.pid().as_u32(),
            parent_pid: process.parent().map_or(0, sysinfo::Pid::as_u32),
            depth: 0,
            comm,
            cmdline,
        }
    });
    ProcessTable::from_processes(processes)
}

/// One process's argv as the process holds it, or `None` once it has
/// exited or its command line is unreadable.
#[cfg(target_os = "linux")]
pub fn process_argv(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    // NUL-terminated words; an empty one is an argument too (`-n ""`).
    let raw = raw.strip_suffix(&[0]).unwrap_or(&raw);
    if raw.is_empty() {
        return None;
    }
    Some(
        raw.split(|byte| *byte == 0)
            .map(|word| String::from_utf8_lossy(word).into_owned())
            .collect(),
    )
}

/// One process's argv (its image name when the command line is unreadable),
/// or `None` once it has exited.
#[cfg(not(target_os = "linux"))]
pub fn process_argv(pid: u32) -> Option<Vec<String>> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let process = system.process(pid)?;
    let argv: Vec<String> = process
        .cmd()
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    Some(if argv.is_empty() {
        vec![process.name().to_string_lossy().into_owned()]
    } else {
        argv
    })
}

/// One process's argv with every argument kept — an empty one too — or
/// `None` where that cannot be promised. Linux reads `/proc`.
#[cfg(target_os = "linux")]
pub fn process_argv_exact(pid: u32) -> Option<Vec<String>> {
    process_argv(pid)
}

/// One process's argv with every argument kept, or `None` where that
/// cannot be promised. sysinfo reads `KERN_PROCARGS2` but skips an empty
/// argument (`-n ""`), which would move the next word into its flag's
/// value; `ps` prints the same argv joined with one space each, an empty
/// one as an extra space. So the argv is kept only when `ps -o args=`
/// for the pid has exactly as many spaces as the argv joined.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn process_argv_exact(pid: u32) -> Option<Vec<String>> {
    let argv = process_argv(pid)?;
    let output = std::process::Command::new("/bin/ps")
        .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let shown = String::from_utf8_lossy(&output.stdout);
    let shown = shown.strip_suffix('\n').unwrap_or(&shown);
    argv_is_whole(&argv, shown).then_some(argv)
}

/// Windows hands the command line whole; sysinfo splits it as the C
/// runtime does, an empty `""` argument kept.
#[cfg(windows)]
pub fn process_argv_exact(pid: u32) -> Option<Vec<String>> {
    process_argv(pid)
}

/// Whether `argv` lost no argument against `shown`, the same argv as `ps`
/// prints it. `ps` escapes a newline or tab (`\\012`), never a space,
/// so a lost empty argument always shows as one more space.
#[cfg_attr(not(all(unix, not(target_os = "linux"))), allow(dead_code))]
fn argv_is_whole(argv: &[String], shown: &str) -> bool {
    !argv.is_empty() && argv.join(" ").matches(' ').count() == shown.matches(' ').count()
}

/// One process's parent pid and its argv joined with spaces (its image name
/// when the command line is unreadable), or `None` once it has exited. A
/// single-process query: no `ps` spawn and no whole-table read, for
/// callers that walk a short ancestor chain.
#[cfg(not(target_os = "linux"))]
pub(crate) fn parent_and_cmdline(pid: u32) -> Option<(Option<u32>, String)> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let process = system.process(pid)?;
    let argv: Vec<String> = process
        .cmd()
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let cmdline = if argv.is_empty() {
        process.name().to_string_lossy().into_owned()
    } else {
        argv.join(" ")
    };
    Some((process.parent().map(sysinfo::Pid::as_u32), cmdline))
}

/// One process's parent pid and its argv as separate words (empty when the
/// command line is unreadable), or `None` once it has exited. The
/// single-process query of [`parent_and_cmdline`], for a caller that must
/// tell an option from a word inside a prompt.
#[cfg(not(target_os = "linux"))]
pub(crate) fn parent_and_argv(pid: u32) -> Option<(Option<u32>, Vec<String>)> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let process = system.process(pid)?;
    let argv = process
        .cmd()
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    Some((process.parent().map(sysinfo::Pid::as_u32), argv))
}

/// The executable path of `pid` (its image name when the path is
/// unreadable), or `None` once it has exited. No process is spawned.
#[cfg(not(target_os = "linux"))]
pub fn process_executable(pid: u32) -> Option<String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let process = system.process(pid)?;
    Some(process.exe().map_or_else(
        || process.name().to_string_lossy().into_owned(),
        |path| path.to_string_lossy().into_owned(),
    ))
}

/// When `pid` started, in Unix seconds, or `None` once it has exited.
#[cfg(windows)]
pub fn start_time(pid: u32) -> Option<u64> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system.process(pid).map(sysinfo::Process::start_time)
}

/// Whether `pid` names a live process.
#[cfg(windows)]
pub fn pid_exists(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system.process(pid).is_some()
}

#[cfg(not(any(unix, windows)))]
pub fn read_parent_pid_map() -> HashMap<u32, u32> {
    tracing::debug!("parent-pid snapshot unavailable: no process source on this platform");
    HashMap::new()
}

#[cfg(not(any(unix, windows)))]
pub fn read_current_process_table() -> ProcessTable {
    tracing::debug!("process-table snapshot unavailable: no process source on this platform");
    ProcessTable::default()
}

#[cfg(test)]
mod tests {
    use super::argv_is_whole;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| (*w).to_owned()).collect()
    }

    /// sysinfo drops `""`; `ps` shows it as a second space.
    #[test]
    fn an_argv_that_lost_an_empty_argument_is_not_whole() {
        assert!(argv_is_whole(
            &words(&["sh", "-c", "x", "a b"]),
            "sh -c x a b"
        ));
        assert!(!argv_is_whole(
            &words(&["sh", "-c", "x", "a"]),
            "sh -c x  a"
        ));
        // An escaped newline adds no space.
        assert!(argv_is_whole(
            &words(&["claude", "one\ntwo"]),
            "claude one\\012two"
        ));
        assert!(!argv_is_whole(&[], ""));
    }

    /// A real child with an empty argument and a spaced one: the exact
    /// read keeps both, or declines.
    #[cfg(unix)]
    #[test]
    fn the_exact_argv_of_a_child_keeps_every_argument_or_none() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 5; :", "zero", "", "two words", "--intent"])
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let read = super::process_argv_exact(child.id());
        let _ = child.kill();
        let _ = child.wait();
        if let Some(argv) = read {
            assert_eq!(
                argv[argv.len() - 4..],
                words(&["zero", "", "two words", "--intent"]),
                "{argv:?}"
            );
        }
        // Nothing lost: read whole.
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 5; :", "zero", "two words", "--intent"])
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let read = super::process_argv_exact(child.id());
        let _ = child.kill();
        let _ = child.wait();
        let argv = read.expect("an argv with nothing to lose reads whole");
        assert_eq!(
            argv[argv.len() - 3..],
            words(&["zero", "two words", "--intent"]),
            "{argv:?}"
        );
    }
    use super::*;

    #[cfg(unix)]
    fn shell(script: &str) -> std::process::Command {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_stands_still_is_given_up_and_the_next_one_reads() {
        use std::time::{Duration, Instant};
        static READER: BoundedReader = BoundedReader::new();
        let started = Instant::now();
        assert_eq!(
            READER.read(shell("exec sleep 60"), Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        // The killed child is reaped on its own thread, which frees the
        // reader; until then a read is skipped, not queued.
        let deadline = Instant::now() + Duration::from_secs(20);
        let read = loop {
            let read = READER.read(shell("echo read"), Duration::from_secs(2));
            if read.is_some() || Instant::now() >= deadline {
                break read;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(read.as_deref(), Some(b"read\n".as_slice()));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_command_reads_nothing_rather_than_an_empty_table() {
        use std::time::Duration;
        static READER: BoundedReader = BoundedReader::new();
        let wait = Duration::from_secs(20);
        assert_eq!(READER.read(shell("echo partial; exit 1"), wait), None);
        assert_eq!(
            READER.read(std::process::Command::new("/nonexistent/ps"), wait),
            None
        );
        assert_eq!(READER.read(shell("exit 0"), wait), Some(Vec::new()));
    }

    /// What outlives a killed command and holds its pipe does not hold the
    /// reader.
    #[cfg(unix)]
    #[test]
    fn a_pipe_kept_open_does_not_keep_the_reader() {
        use std::time::{Duration, Instant};
        static READER: BoundedReader = BoundedReader::new();
        // The background sleep inherits the pipe and is not killed.
        let stuck = shell("sleep 30 & exec sleep 30");
        assert_eq!(READER.read(stuck, Duration::from_millis(500)), None);
        let deadline = Instant::now() + Duration::from_secs(20);
        let read = loop {
            let read = READER.read(shell("echo read"), Duration::from_secs(2));
            if read.is_some() || Instant::now() >= deadline {
                break read;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(read.as_deref(), Some(b"read\n".as_slice()));
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn the_bounded_table_holds_this_process() {
        static READER: BoundedReader = BoundedReader::new();
        let table = read_process_table_with(&READER, std::time::Duration::from_secs(60)).unwrap();
        assert!(table.get(std::process::id()).is_some());
    }

    fn proc(pid: u32, parent_pid: u32, comm: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid,
            depth: 99,
            comm: comm.into(),
            cmdline: comm.into(),
        }
    }

    #[test]
    fn descendants_walks_breadth_first_and_assigns_depth() {
        let table = ProcessTable::from_processes(vec![
            proc(10, 1, "node"),
            proc(11, 1, "ruby"),
            proc(20, 10, "codex"),
            proc(21, 10, "zsh"),
            proc(30, 20, "helper"),
        ]);

        let out = table.descendants(1, 3, 100);

        assert_eq!(
            out.iter().map(|p| (p.pid, p.depth)).collect::<Vec<_>>(),
            vec![(10, 1), (11, 1), (20, 2), (21, 2), (30, 3)]
        );
    }

    #[test]
    fn descendants_respects_limits() {
        let table = ProcessTable::from_processes(vec![proc(10, 1, "a"), proc(20, 10, "b")]);

        assert_eq!(table.descendants(1, 1, 100).len(), 1);
        assert_eq!(table.descendants(1, 3, 1).len(), 1);
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn parses_ps_table_rows() {
        let table = parse_ps_table(
            "  10   1 /opt/homebrew/bin/node /tmp/shim.js\n\
               20  10 /usr/local/bin/codex --resume\n",
        );

        assert_eq!(table.children(1), &[10]);
        assert_eq!(table.children(10), &[20]);
        assert_eq!(table.comm(20), Some("/usr/local/bin/codex"));
        assert_eq!(
            table
                .descendants(1, 4, 10)
                .into_iter()
                .map(|p| (p.pid, p.cmdline))
                .collect::<Vec<_>>(),
            vec![
                (10, "/opt/homebrew/bin/node /tmp/shim.js".to_string()),
                (20, "/usr/local/bin/codex --resume".to_string()),
            ]
        );
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn parses_parent_pid_rows_without_command_arguments() {
        let parents = parse_parent_pid_map("  10   1\n  20  10\nmalformed\n 30 nope\n");

        assert_eq!(parents.get(&10), Some(&1));
        assert_eq!(parents.get(&20), Some(&10));
        assert_eq!(parents.get(&30), None);
    }
}
