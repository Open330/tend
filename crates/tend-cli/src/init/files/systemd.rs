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
use std::path::PathBuf;
use std::process::Command;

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
        &super::launchd::locate_tendd(),
        &std::env::var("PATH").unwrap_or_default(),
    )
}

fn render_unit(tendd: &str, path: &str) -> String {
    let mut unit = String::with_capacity(UNIT_TEMPLATE.len() + path.len());
    for line in UNIT_TEMPLATE.lines() {
        if line.starts_with("ExecStart=") {
            // `$` expands in a command line, but not in `Environment=`.
            let tendd = quoted(tendd).replace('$', "$$");
            unit.push_str(&format!("ExecStart=\"{tendd}\""));
        } else if line.starts_with("Environment=") {
            unit.push_str(&format!("Environment=\"PATH={}\"", quoted(path)));
        } else {
            unit.push_str(line);
        }
        unit.push('\n');
    }
    unit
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

/// Enable the unit and have it, not a daemon started by hand, serve now.
///
/// `tend` starts a tendd of its own the first time it is used, and that one
/// holds the socket: the unit's would exit on it and retry until systemd gave
/// up. `restart` rather than `--now`, so a unit that was already running takes
/// up the file just written.
pub fn enable_service() -> Result<()> {
    run_systemctl(&["--user", "daemon-reload"])?;
    run_systemctl(&["--user", "enable", UNIT_FILENAME])?;
    let tend = std::env::current_exe().context("finding this tend")?;
    // The unit serves the default endpoint, whatever this shell points at.
    let _ = Command::new(tend)
        .args(["daemon", "stop"])
        .env_remove("TEND_SOCKET")
        .env_remove("TEND_CONFIG")
        .output();
    let _ = Command::new("systemctl")
        .args(["--user", "reset-failed", UNIT_FILENAME])
        .output();
    run_systemctl(&["--user", "restart", UNIT_FILENAME])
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
            unit.contains("\nExecStart=\"/home/a b/100%%/$$x/tendd\"\n"),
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

    #[test]
    fn upsert_decides_outcome_correctly() {
        assert!(matches!(upsert(None, "a").1, Outcome::Inserted));
        assert!(matches!(upsert(Some("a"), "a").1, Outcome::Unchanged));
        assert!(matches!(upsert(Some("b"), "a").1, Outcome::Replaced));
    }
}
