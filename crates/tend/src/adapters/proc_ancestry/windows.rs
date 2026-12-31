//! Who runs a command on Windows.
//!
//! Unlike Unix, Windows never gives an orphan a new parent: a process keeps the
//! pid of whoever created it, after that process has exited and after the pid
//! has gone to someone else. So a parent link is followed only while the
//! process holding the pid is running and was created no later than its
//! child, and a chain that ends early proves nothing. A caller is the person
//! only when the chain reaches a place a person's commands start from (the
//! desktop shell, Windows Terminal, or an rmux server whose own starter has
//! exited) with no agent on the way. Everything else is refused.

use std::path::PathBuf;

use winsafe::{co, HPROCESS};

use super::{runs_an_agent, Caller, MAX_DEPTH};

/// What a lookup of one pid found.
#[derive(Debug, Clone)]
pub(super) enum Found {
    /// No process holds the pid now.
    Gone,
    /// One does, and it cannot be read (another user's, elevated, protected).
    Unreadable,
    Running(Process),
}

#[derive(Debug, Clone)]
pub(super) struct Process {
    /// The pid that created it; `0` when there is none.
    pub parent: u32,
    /// Creation time, in 100 ns units.
    pub born: u64,
    /// Full path of its executable.
    pub image: String,
    /// `None` when unreadable.
    pub cmdline: Option<String>,
}

/// The directories only an administrator writes, where the desktop's own
/// programs live.
#[derive(Debug, Clone)]
pub(super) struct Places {
    pub system_root: PathBuf,
    pub program_files: PathBuf,
}

impl Places {
    fn of_this_host() -> Option<Self> {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        Some(Self {
            system_root: var("SystemRoot")?,
            program_files: var("ProgramW6432").or_else(|| var("ProgramFiles"))?,
        })
    }

    /// Whether `image` is Explorer or Windows Terminal as installed. Both
    /// start a person's shells; a file of the same name elsewhere is neither.
    fn is_desktop(&self, image: &str) -> bool {
        let image = lower(image);
        let root = lower(&self.system_root.to_string_lossy());
        if image == format!("{root}/explorer.exe") {
            return true;
        }
        let apps = lower(&self.program_files.to_string_lossy()) + "/windowsapps/";
        image
            .strip_prefix(&apps)
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(package, file)| {
                package.starts_with("microsoft.windowsterminal") && file == "windowsterminal.exe"
            })
    }
}

fn lower(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

fn program(image: &str) -> String {
    crate::shell::program_name(image).to_lowercase()
}

fn is_agent_image(image: &str) -> bool {
    crate::discovery::classify_command(image).is_some()
}

/// [`runs_an_agent`] over a Windows command line: its paths use backslashes,
/// and a `-Command` argument carries its own quotes.
fn command_runs_an_agent(cmdline: &str) -> bool {
    runs_an_agent(&lower(cmdline).replace(['"', '\''], " "))
}

/// An rmux server. It is where a pane's chain ends, the client that started
/// it having exited, as a tmux server's does at init.
fn is_mux_server(process: &Process) -> bool {
    matches!(program(&process.image).as_str(), "rmux-daemon" | "rmux")
        && process.cmdline.as_deref().is_some_and(|cmdline| {
            cmdline
                .split_whitespace()
                .any(|arg| arg == "--__internal-daemon")
        })
}

/// Who runs `pid`, which was created at `born`. `None` when that cannot be
/// told. An SSH session is never the person: no terminal of it can be told
/// from an agent's here.
pub(super) fn walk(
    pid: u32,
    born: u64,
    places: &Places,
    lookup: impl Fn(u32) -> Found,
) -> Option<Caller> {
    let Found::Running(mut current) = lookup(pid) else {
        return None;
    };
    if current.born != born {
        return None;
    }
    // Only its image: the arguments of `tend` itself name agents.
    if is_agent_image(&current.image) {
        return Some(Caller::Agent);
    }
    let mut over_ssh = false;
    let end = |over_ssh: bool, person: bool| {
        if over_ssh {
            Some(Caller::SshNoTerminal)
        } else {
            person.then_some(Caller::Person)
        }
    };
    let mut cur = pid;
    for _ in 0..MAX_DEPTH {
        let parent = current.parent;
        let found = if parent == 0 || parent == cur {
            Found::Gone
        } else {
            lookup(parent)
        };
        match found {
            Found::Running(above) if above.born <= current.born => {
                if is_agent_image(&above.image) {
                    return Some(Caller::Agent);
                }
                over_ssh |= matches!(program(&above.image).as_str(), "sshd" | "sshd-session");
                if places.is_desktop(&above.image) {
                    return end(over_ssh, true);
                }
                let Some(cmdline) = above.cmdline.as_deref() else {
                    return end(over_ssh, false);
                };
                if command_runs_an_agent(cmdline) {
                    return Some(Caller::Agent);
                }
                cur = parent;
                current = above;
            }
            // Exited, or its pid has gone to a younger process.
            Found::Running(_) | Found::Gone => return end(over_ssh, is_mux_server(&current)),
            Found::Unreadable => return end(over_ssh, false),
        }
    }
    None
}

fn open(pid: u32) -> Option<winsafe::guard::CloseHandleGuard<HPROCESS>> {
    HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, pid).ok()
}

fn creation(process: &HPROCESS) -> Option<u64> {
    let (created, ..) = process.GetProcessTimes().ok()?;
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// When `pid` was created, which with the pid names one process.
pub(super) fn born(pid: u32) -> Option<u64> {
    creation(&*open(pid)?)
}

fn lookup(pid: u32) -> Found {
    // Held across the reads: the pid cannot be reused while it is open.
    let handle = open(pid);
    let Some((parent, argv)) = crate::process_snapshot::parent_and_argv(pid) else {
        return Found::Gone;
    };
    let read = handle.as_ref().and_then(|handle| {
        Some((
            creation(handle)?,
            handle
                .QueryFullProcessImageName(co::PROCESS_NAME::WIN32)
                .ok()?,
        ))
    });
    let Some((born, image)) = read else {
        return Found::Unreadable;
    };
    Found::Running(Process {
        parent: parent.unwrap_or(0),
        born,
        image,
        cmdline: (!argv.is_empty()).then(|| argv.join(" ")),
    })
}

/// [`walk`] over this host's processes.
pub(super) fn caller(pid: u32, born: u64) -> Option<Caller> {
    walk(pid, born, &Places::of_this_host()?, lookup)
}

/// The parent of `pid`, only while it still is the process that created it.
pub(super) fn parent_pid(pid: u32) -> Option<u32> {
    let child = born(pid)?;
    let parent = crate::process_snapshot::parent_and_argv(pid)?.0?;
    // An exited process still has a birth while any handle to it is open.
    crate::process_snapshot::parent_and_argv(parent)?;
    (born(parent)? <= child).then_some(parent)
}

#[cfg(test)]
mod tests;
