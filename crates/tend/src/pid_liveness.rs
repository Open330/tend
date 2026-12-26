//! Whether an OS process id still names a live process.
//!
//! One answer for every caller: the registry's pid-tracked rows, launch
//! fences and the account swap's stop loop. None of these spawn a process,
//! but callers holding a lock should still check outside it.

/// Whether `pid` names a live process, including a zombie that has not been
/// reaped yet. Linux reads `/proc`, Windows the process table. Other Unix
/// hosts ask the kernel with signal 0: `EPERM` means the process belongs to
/// another user and is alive, and only `ESRCH` means it is gone. A pid no
/// single process can have (0, or past `i32::MAX`) is not alive.
pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(windows)]
    {
        crate::process_snapshot::pid_exists(pid)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        i32::try_from(pid).is_ok_and(|raw| raw > 0) && !pid_gone(pid)
    }
}

/// The kernel's own answer that no process has this pid. `ps` printing
/// nothing cannot tell an exited pid from a failed spawn; `ESRCH` can.
/// `EPERM` means the pid is alive under another user, so it is not an exit.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn pid_gone(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    // 0 and negatives address process groups, never a single process.
    raw > 0
        && matches!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None),
            Err(nix::errno::Errno::ESRCH)
        )
}

/// One process as the launch probe reads it: `ps -A -o
/// pid=,ppid=,pgid=,stat=,etime=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchProcess {
    pub pid: u32,
    pub parent_pid: u32,
    pub group: u32,
    /// Exited but not yet reaped by its parent: no longer running.
    pub zombie: bool,
    /// Seconds since it started.
    pub elapsed_secs: u64,
}

/// How much later than its registration a process may have started and
/// still be the registered launch (`tend proc register` names a pid that
/// is already running; a tend-owned PTY registers right after spawning).
const LAUNCH_START_SLACK_SECS: u64 = 120;

/// Whether anything of the launch tend registered as `pid`
/// `registered_secs_ago` is still running: the process itself (not a
/// zombie), a live descendant, or a live member of its process group (a
/// wrapper's provider child keeps the group after the wrapper exits and
/// it is reparented). `Some(false)` only when the process table was read
/// and none is left. `None` when that cannot be told: no table, the pid
/// now names a process that started after the registration (pid reuse;
/// it is not this launch's, and this launch's own may be gone), or the
/// launch is not known to lead its process group. `tend proc register`
/// takes any pid: a wrapper that is not its group's leader leaves its
/// reparented children in a group tend cannot attribute to it. Leadership
/// is known from the unreaped process itself (`pgid == pid`), or, once it
/// is gone, only for a tend-owned PTY (`pty_launch`: its child starts its
/// own session).
pub(crate) fn launch_alive_in(
    table: &[LaunchProcess],
    pid: u32,
    registered_secs_ago: u64,
    pty_launch: bool,
) -> Option<bool> {
    if table.is_empty() || pid == 0 {
        return None;
    }
    let own = table.iter().find(|process| process.pid == pid);
    if let Some(own) = own {
        if own.elapsed_secs.saturating_add(LAUNCH_START_SLACK_SECS) < registered_secs_ago {
            return None;
        }
        if !own.zombie {
            return Some(true);
        }
        if own.group != pid {
            return None;
        }
    } else if !pty_launch {
        return None;
    }
    let mut launch: Vec<u32> = vec![pid];
    let mut index = 0;
    while let Some(&parent) = launch.get(index) {
        index += 1;
        for child in table.iter().filter(|process| process.parent_pid == parent) {
            if !launch.contains(&child.pid) {
                launch.push(child.pid);
            }
        }
    }
    Some(table.iter().any(|process| {
        !process.zombie
            && process.pid != pid
            && (process.group == pid || launch.contains(&process.pid))
    }))
}

/// The probe's process table; empty when it cannot be read (a failed
/// `ps`, one that does not answer in time, or a host without one). Blocking.
#[cfg(unix)]
pub(crate) fn read_launch_table() -> Vec<LaunchProcess> {
    use crate::process_snapshot::{BoundedReader, PROCESS_TABLE_DEADLINE};
    // Its own reader: a scan that stands still must not refuse this one.
    static READER: BoundedReader = BoundedReader::new();
    let mut command = std::process::Command::new("ps");
    command.args(["-A", "-o", "pid=,ppid=,pgid=,stat=,etime="]);
    READER
        .read(command, PROCESS_TABLE_DEADLINE)
        .map(|stdout| parse_launch_table(&String::from_utf8_lossy(&stdout)))
        .unwrap_or_default()
}

/// Windows has no process groups to follow a reparented child by, so the
/// inventory is always incomplete there and the probe says so.
#[cfg(not(unix))]
pub(crate) fn read_launch_table() -> Vec<LaunchProcess> {
    Vec::new()
}

/// Parse `ps -A -o pid=,ppid=,pgid=,stat=,etime=`. A table with any line
/// that does not parse is dropped whole: a partial inventory must not
/// read as a verified absence.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn parse_launch_table(stdout: &str) -> Vec<LaunchProcess> {
    let mut table = Vec::new();
    for line in stdout.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let parsed = match fields.as_slice() {
            [pid, parent, group, stat, elapsed] => (|| {
                Some(LaunchProcess {
                    pid: pid.parse().ok()?,
                    parent_pid: parent.parse().ok()?,
                    group: group.parse().ok()?,
                    zombie: stat.starts_with('Z'),
                    elapsed_secs: parse_elapsed(elapsed)?,
                })
            })(),
            _ => None,
        };
        let Some(process) = parsed else {
            return Vec::new();
        };
        table.push(process);
    }
    table
}

/// `ps`'s `etime`: `[[dd-]hh:]mm:ss`.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_elapsed(value: &str) -> Option<u64> {
    let (days, clock) = match value.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, value),
    };
    let parts: Vec<u64> = clock
        .split(':')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    let (hours, minutes, seconds) = match parts.as_slice() {
        [minutes, seconds] => (0, *minutes, *seconds),
        [hours, minutes, seconds] => (*hours, *minutes, *seconds),
        _ => return None,
    };
    Some(((days * 24 + hours) * 60 + minutes) * 60 + seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_and_a_reaped_child_is_not() {
        assert!(pid_alive(std::process::id()));
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit"])
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!pid_alive(pid));
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn another_users_process_is_alive() {
        // pid 1 belongs to root: EPERM is a live process, not an exit.
        assert!(pid_alive(1));
        assert!(!pid_gone(1));
        // No process can have these; the fence check still calls them unknown.
        assert!(!pid_alive(0));
        assert!(!pid_alive(u32::MAX));
        assert!(!pid_gone(0));
        assert!(!pid_gone(u32::MAX));
    }

    fn process(pid: u32, parent_pid: u32, group: u32, zombie: bool) -> LaunchProcess {
        LaunchProcess {
            pid,
            parent_pid,
            group,
            zombie,
            elapsed_secs: 3 * 86_400,
        }
    }

    #[test]
    fn a_launch_is_alive_while_it_or_anything_it_started_runs() {
        let day = 86_400;
        let tendd = process(100, 1, 100, false);
        // The wrapper itself is running.
        assert_eq!(
            launch_alive_in(
                &[tendd.clone(), process(9709, 100, 9709, false)],
                9709,
                day,
                false
            ),
            Some(true)
        );
        // The wrapper exited unreaped; its provider child, reparented to
        // launchd, still runs in the wrapper's process group.
        let orphan = process(9800, 1, 9709, false);
        assert_eq!(
            launch_alive_in(
                &[tendd.clone(), process(9709, 100, 9709, true), orphan],
                9709,
                day,
                false
            ),
            Some(true)
        );
        // A live grandchild that moved to its own group is still found
        // through the parent links while they last.
        let table = [
            tendd.clone(),
            process(9709, 100, 9709, true),
            process(9710, 9709, 9709, true),
            process(9711, 9710, 9711, false),
        ];
        assert_eq!(launch_alive_in(&table, 9709, day, false), Some(true));
        // The live `codex-resume-158` shape: a zombie with nothing left.
        assert_eq!(
            launch_alive_in(
                &[tendd.clone(), process(9709, 100, 9709, true)],
                9709,
                day,
                false
            ),
            Some(false)
        );
        // Gone from the table entirely, nothing in its group: verified
        // only for a tend-owned PTY, whose child leads its own group.
        assert_eq!(
            launch_alive_in(std::slice::from_ref(&tendd), 9709, day, true),
            Some(false)
        );
        assert_eq!(
            launch_alive_in(std::slice::from_ref(&tendd), 9709, day, false),
            None
        );
    }

    #[test]
    fn a_wrapper_that_does_not_lead_its_group_is_never_verified_gone() {
        let day = 86_400;
        // `tend proc register --pid 9709` of a wrapper inside a shell's
        // group 500. The wrapper exited unreaped; its provider child,
        // reparented to launchd, runs on in group 500.
        let table = [
            process(500, 1, 500, false),
            process(9709, 500, 500, true),
            process(9800, 1, 500, false),
        ];
        assert_eq!(launch_alive_in(&table, 9709, day, false), None);
        // Reaped: the pid is gone and nothing names its group.
        let reaped = [process(500, 1, 500, false), process(9800, 1, 500, false)];
        assert_eq!(launch_alive_in(&reaped, 9709, day, false), None);
    }

    #[test]
    fn an_unreadable_table_or_a_reused_pid_is_not_an_answer() {
        assert_eq!(launch_alive_in(&[], 9709, 60, false), None);
        // pid 9709 now names a process that started an hour ago, long
        // after the launch registered two days ago.
        let mut reused = process(9709, 1, 9709, false);
        reused.elapsed_secs = 3_600;
        assert_eq!(launch_alive_in(&[reused], 9709, 2 * 86_400, false), None);
        assert_eq!(
            launch_alive_in(&[process(1, 0, 1, false)], 0, 60, false),
            None
        );
    }

    #[test]
    fn ps_launch_table_parses_whole_or_not_at_all() {
        let out = "    1     0     1 Ss    20-03:04:05\n 9709 98097  9709 Z     2-21:25:17\n  555   1   555 S+   01:02\n";
        let table = parse_launch_table(out);
        assert_eq!(table.len(), 3);
        assert_eq!(table[0].elapsed_secs, ((20 * 24 + 3) * 60 + 4) * 60 + 5);
        assert!(table[1].zombie && table[1].parent_pid == 98097 && table[1].group == 9709);
        assert_eq!(table[2].elapsed_secs, 62);
        assert!(parse_launch_table("1 0 1 Ss 00:01\ngarbage\n").is_empty());
        assert!(parse_launch_table("").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn this_process_reads_as_a_live_launch() {
        let table = read_launch_table();
        assert!(!table.is_empty(), "ps answers on unix hosts");
        assert_eq!(
            launch_alive_in(&table, std::process::id(), 0, false),
            Some(true)
        );
    }
}
