//! `~/.local/share/systemd/user/tendd.service` installer.
//!
//! We write under `$XDG_DATA_HOME` rather than `$XDG_CONFIG_HOME`
//! because the unit file is vendor-shipped data, not user-edited
//! configuration. Users who want to override fields can drop a
//! same-named unit into `~/.config/systemd/user/` — systemd searches
//! that path first and the override wins.
//!
//! Two pieces:
//!   1. Render the unit file: `examples/tendd.service` with this install's
//!      `tendd` and the installing shell's `PATH` filled in.
//!   2. Drive `systemctl --user daemon-reload && enable && restart`.
//!
//! Step (1) is content-only and unit-tested. Step (2) shells out to
//! `systemctl` and is invoked from `apply.rs`. We deliberately keep
//! the unit file content layer pure so dry-run can show its diff
//! without touching the system.

use crate::init::marker::Outcome;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const UNIT_FILENAME: &str = "tendd.service";
const UNIT_TEMPLATE: &str = include_str!("../../../../../examples/tendd.service");

pub fn default_unit_path() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("systemd").join("user").join(UNIT_FILENAME))
}

/// Pre-1.x install location. Doctor still recognises units here so
/// existing users aren't surprised by a sudden "Unit file missing"
/// after upgrade — see `doctor::check_unit_file`.
pub fn legacy_unit_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("systemd").join("user").join(UNIT_FILENAME))
}

/// The unit for this host. A user manager's own `PATH` is minimal, and tendd
/// finds the multiplexer and the agents it starts by name.
pub fn render() -> String {
    render_unit(
        &installed_tendd().to_string_lossy(),
        &std::env::var("PATH").unwrap_or_default(),
    )
}

fn render_unit(tendd: &str, path: &str) -> String {
    let mut unit = String::with_capacity(UNIT_TEMPLATE.len() + path.len());
    for line in UNIT_TEMPLATE.lines() {
        if line.starts_with("ExecStart=") {
            // `:` keeps systemd from expanding `$` in the command line.
            unit.push_str(&format!("ExecStart=:\"{}\"", quoted(tendd)));
        } else if line.starts_with("Environment=") {
            unit.push_str(&format!("Environment=\"PATH={}\"", quoted(path)));
        } else {
            unit.push_str(line);
        }
        unit.push('\n');
    }
    unit
}

/// The `tendd` installed with this `tend`. A link on `PATH` to it is
/// preferred over the file itself, which an upgrade may put elsewhere
/// (Homebrew's versioned directories); another install's is not.
fn installed_tendd() -> PathBuf {
    let beside = std::env::current_exe()
        .ok()
        .map(|exe| tend::paths::canonicalize(&exe).unwrap_or(exe))
        .map(|exe| exe.with_file_name("tendd"))
        .filter(|path| path.is_file());
    let on_path = which::which_all("tendd").into_iter().flatten();
    choose_tendd(beside, on_path).unwrap_or_else(|| super::launchd::locate_tendd().into())
}

fn choose_tendd(
    beside: Option<PathBuf>,
    mut on_path: impl Iterator<Item = PathBuf>,
) -> Option<PathBuf> {
    let beside = beside?;
    let same = tend::paths::canonicalize(&beside).ok();
    on_path
        .find(|path| same.is_some() && tend::paths::canonicalize(path).ok() == same)
        .or(Some(beside))
}

/// Text for inside a unit file's double quotes; `%` starts a specifier.
fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

/// Compute the install outcome for the unit file given its current
/// on-disk content (or `None` if the file doesn't exist). Pure.
pub fn upsert(existing: Option<&str>, want: &str) -> (String, Outcome) {
    let outcome = match existing {
        None => Outcome::Inserted,
        Some(prev) if prev == want => Outcome::Unchanged,
        Some(_) => Outcome::Replaced,
    };
    (want.to_string(), outcome)
}

/// Whether an installed unit is one tendd cannot work under: written by a
/// Tend that assumed `~/.cargo/bin` and hid the home directory and `/tmp`.
pub fn outdated(unit: &str) -> bool {
    unit.lines().any(|line| {
        matches!(
            line.trim(),
            "ProtectHome=read-only" | "PrivateTmp=true" | "ProtectSystem=strict"
        )
    })
}

/// Is `systemctl --user` even usable on this host? On macOS, in
/// containers, or in CI without a session bus the whole component is
/// a non-starter and we should fall back to the shellrc autostart.
///
/// We probe with `systemctl --user show-environment`: it requires
/// actual IPC with the user manager (it asks the manager for its
/// exported environment) and exits 0 only when the bus is reachable.
/// Lighter alternatives we rejected:
///   - `--version` only checks that the binary exists; succeeds even
///     when the manager is unreachable.
///   - `is-system-running` prints `offline` to stdout when the
///     manager isn't initialised (e.g. Docker without `--privileged`),
///     so it looks like a successful state word.
pub fn systemd_available() -> bool {
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// How long a stopped daemon may take to write its state and exit, and the
/// new one to answer.
const TAKEOVER_TIMEOUT: Duration = Duration::from_secs(20);

/// Enable the unit and have it, not a daemon started by hand, serve now.
///
/// `tend` starts a tendd of its own the first time it is used, and that one
/// holds the socket: the unit's would exit on it and retry until systemd gave
/// up. `Ok` means the unit's own process answers. A unit that already does
/// is left running unless its file `changed`.
pub fn enable_service(unit: &Path, changed: bool) -> Result<()> {
    run_systemctl(&["--user", "daemon-reload"])?;
    let effective = PathBuf::from(show("FragmentPath"));
    if tend::paths::canonicalize(&effective).ok() != tend::paths::canonicalize(unit).ok() {
        return Err(anyhow!(
            "systemd uses {} instead of {}; remove that file and run this again",
            effective.display(),
            unit.display()
        ));
    }
    run_systemctl(&["--user", "enable", UNIT_FILENAME])?;

    let socket = crate::daemon::service_socket();
    if let Some(pid) = daemon_pid(&socket) {
        if pid != main_pid() {
            stop_daemon(&socket, pid)?;
        } else if !changed {
            return Ok(());
        }
    }
    let _ = Command::new("systemctl")
        .args(["--user", "reset-failed", UNIT_FILENAME])
        .output();
    run_systemctl(&["--user", "restart", UNIT_FILENAME])?;
    if within(TAKEOVER_TIMEOUT, || {
        daemon_pid(&socket).is_some_and(|pid| pid == main_pid())
    }) {
        return Ok(());
    }
    Err(anyhow!(
        "tendd.service does not answer at {}; check `journalctl --user -u tendd`",
        socket.display()
    ))
}

/// Stop the daemon `pid` and wait for it to exit: it lets go of the socket
/// before it has written its last state, which its successor reads.
fn stop_daemon(socket: &Path, pid: u32) -> Result<()> {
    let tend = std::env::current_exe().context("finding this tend")?;
    let stopped = Command::new(tend)
        .arg("--socket")
        .arg(socket)
        .args(["daemon", "stop"])
        .output()
        .is_ok_and(|out| out.status.success())
        && within(TAKEOVER_TIMEOUT, || !tend::pane_process::is_alive(pid));
    if stopped {
        return Ok(());
    }
    Err(anyhow!(
        "the tendd already running (pid {pid}) did not stop; end it and run this again"
    ))
}

fn within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    loop {
        if done() {
            return true;
        }
        if started.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A property of the unit as systemd sees it; empty when it cannot say.
fn show(property: &str) -> String {
    Command::new("systemctl")
        .args(["--user", "show", UNIT_FILENAME, "--value", "-p", property])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default()
}

/// The unit's process, or 0 when it has none.
fn main_pid() -> u32 {
    show("MainPID").parse().unwrap_or(0)
}

/// The process listening on `socket`, if one is.
#[cfg(target_os = "linux")]
fn daemon_pid(socket: &Path) -> Option<u32> {
    use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
    let stream = std::os::unix::net::UnixStream::connect(socket).ok()?;
    let peer = getsockopt(&stream, PeerCredentials).ok()?;
    u32::try_from(peer.pid()).ok()
}

#[cfg(not(target_os = "linux"))]
fn daemon_pid(_socket: &Path) -> Option<u32> {
    None
}

/// Reverse: `disable --now`. Best-effort — `disable` returns
/// non-zero when the unit wasn't enabled, and uninstall has to be
/// idempotent, so we deliberately swallow exit codes.
pub fn disable_service() {
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "--now", UNIT_FILENAME])
        .status();
    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
}

fn run_systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .args(args)
        .status()
        .with_context(|| format!("spawning systemctl {}", args.join(" ")))?;
    if !status.success() {
        return Err(anyhow!(
            "systemctl {} exited with {}",
            args.join(" "),
            status
                .code()
                .map_or_else(|| "signal".into(), |c| c.to_string())
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_installed_tendd_with_the_shells_path() {
        let unit = render_unit("/home/a b/100%/$x/tendd", "/home/a b/.local/bin:/usr/bin");
        assert!(
            unit.contains("\nExecStart=:\"/home/a b/100%%/$x/tendd\"\n"),
            "{unit}"
        );
        assert!(unit.contains("\nEnvironment=\"PATH=/home/a b/.local/bin:/usr/bin\"\n"));
        assert!(!unit.contains(".cargo/bin/tendd"));
        assert!(unit.contains("\nKillMode=process\n"));
        assert!(unit.ends_with("[Install]\nWantedBy=default.target\n"));
    }

    /// tendd writes its state under the home directory and talks to tmux
    /// through `/tmp`, so the unit must not take either away.
    #[test]
    fn the_unit_leaves_tendd_its_home_and_tmp() {
        assert!(!outdated(&render_unit("/usr/bin/tendd", "/usr/bin")));
        assert!(outdated("[Service]\nPrivateTmp=true\n"));
        assert!(outdated("[Service]\nProtectHome=read-only\n"));
    }

    #[cfg(unix)]
    #[test]
    fn the_unit_names_this_installs_tendd() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| {
            let path = dir.path().join(name).join("tendd");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            path
        };
        let (other, ours, link) = (at("cargo"), at("cellar/1.0"), at("bin"));
        std::fs::write(&other, "old").unwrap();
        std::fs::write(&ours, "new").unwrap();
        std::os::unix::fs::symlink(&ours, &link).unwrap();
        let choose = |on_path: &[&PathBuf]| {
            choose_tendd(Some(ours.clone()), on_path.iter().map(|p| (*p).clone())).unwrap()
        };
        assert_eq!(choose(&[&other, &link]), link);
        assert_eq!(choose(&[&other]), ours);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_listening_process_is_known_by_its_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        assert_eq!(daemon_pid(&socket), None);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert_eq!(daemon_pid(&socket), Some(std::process::id()));
    }

    #[test]
    fn upsert_decides_outcome_correctly() {
        assert!(matches!(upsert(None, "a").1, Outcome::Inserted));
        assert!(matches!(upsert(Some("a"), "a").1, Outcome::Unchanged));
        assert!(matches!(upsert(Some("b"), "a").1, Outcome::Replaced));
    }
}
