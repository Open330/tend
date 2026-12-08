//! No model turn is spent preparing a dedicated worker's input composer.
use crate::mux_control::Control;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tend::worker_startup::{self, Report};

#[derive(Debug, PartialEq, Eq)]
struct Fence {
    process: tend::collaboration::ProcessFence,
    cwd: PathBuf,
    launch: String,
    kind: tend::event::AgentKind,
}

fn observe(control: &Control, pane: &str) -> Option<Fence> {
    let value = control
        .output(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{pane_pid}\t#{pane_current_path}\t#{@tend_launch_id}\t#{@tend_agent}",
        ])
        .ok()?;
    let mut parts = value.trim_end().splitn(4, '\t');
    let pid = parts.next()?.parse().ok()?;
    Some(Fence {
        process: tend::collaboration::ProcessFence::capture(pid)?,
        cwd: tend::paths::canonicalize(Path::new(parts.next()?)).ok()?,
        launch: parts.next()?.to_owned(),
        kind: tend::discovery::classify_command(parts.next()?)?,
    })
}

/// Only the exact new launch in its requested directory may be prepared.
/// Capture joined logical lines: narrow panes wrap both labels and footers.
pub fn prepare(pane: &str, cwd: &Path, launch_id: &str, bypass: bool) -> Result<Report> {
    prepare_inner(
        pane,
        cwd,
        launch_id,
        bypass,
        Mode::Prepare,
        false,
        Duration::from_secs(30),
        &|| true,
    )
}

/// After a person answers setup, recover readiness without pressing any key
/// or accepting another folder, hook, settings or permission dialog.
pub fn probe(pane: &str, cwd: &Path, launch_id: &str) -> Result<Report> {
    probe_while(pane, cwd, launch_id, &|| true)
}

/// Observe a worker only while its caller's additional launch evidence holds.
pub fn probe_while(
    pane: &str,
    cwd: &Path,
    launch_id: &str,
    still_owned: &dyn Fn() -> bool,
) -> Result<Report> {
    prepare_inner(
        pane,
        cwd,
        launch_id,
        false,
        Mode::Probe,
        false,
        Duration::from_secs(3),
        still_owned,
    )
}

/// Watch an agent tend just launched in `pane` until it can work, for at
/// most `timeout`. A fresh launch can be read for limits and sign-in.
pub fn watch_launch(
    pane: &str,
    cwd: &Path,
    launch_id: &str,
    bypass: bool,
    mode: Mode,
    fresh: bool,
    timeout: Duration,
) -> Result<Report> {
    prepare_inner(pane, cwd, launch_id, bypass, mode, fresh, timeout, &|| true)
}

/// `limit`, ending early enough for the caller to record the outcome when
/// tendd runs this under a deadline (`work up`, the app's start).
fn within_deadline(limit: Duration) -> Duration {
    crate::subprocess::bounded(limit, Duration::from_secs(3))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Prepare,
    Probe,
    Prompted,
}

impl Mode {
    pub(crate) fn for_launch(prompted: bool, worker: bool, bypass: bool) -> Self {
        if prompted {
            Self::Prompted
        } else if worker || bypass {
            Self::Prepare
        } else {
            Self::Probe
        }
    }

    fn passive(self, bypass: bool) -> bool {
        self == Self::Probe || (self == Self::Prompted && !bypass)
    }
}

#[allow(clippy::too_many_arguments)] // the launch configuration and caller's live proof
fn prepare_inner(
    pane: &str,
    cwd: &Path,
    launch_id: &str,
    bypass: bool,
    mode: Mode,
    fresh: bool,
    timeout: Duration,
    still_owned: &dyn Fn() -> bool,
) -> Result<Report> {
    let passive = mode.passive(bypass);
    let control = Control::Ambient;
    let fence = observe(&control, pane).context("cannot fence worker startup")?;
    anyhow::ensure!(
        fence.cwd == tend::paths::canonicalize(cwd)? && fence.launch == launch_id,
        "worker pane {pane} no longer belongs to this launch and directory"
    );
    let matches = || still_owned() && observe(&control, pane).as_ref() == Some(&fence);
    if mode != Mode::Probe {
        control.run(&[
            "set-option",
            "-p",
            "-t",
            pane,
            "@tend_input_readiness",
            "pending",
        ])?;
    }
    let capture = || {
        if !matches() {
            return None;
        }
        let raw = control
            .output(&["capture-pane", "-p", "-J", "-t", pane])
            .ok()?;
        Some(tend::screen::prepare_capture(&raw, 120))
    };
    let send_key = |key: &str| {
        if passive || !matches() {
            return false;
        }
        let key = match key {
            "\x1b[B" => "Down",
            "\x1b[A" => "Up",
            "\r" => "Enter",
            "\x1b" => "Escape",
            _ => return false,
        };
        control.run(&["send-keys", "-t", pane, key]).is_ok()
    };
    let mut report = match mode {
        Mode::Prompted => worker_startup::watch_prompted(
            fence.kind,
            capture,
            &matches,
            send_key,
            bypass,
            fresh,
            within_deadline(timeout),
        ),
        Mode::Prepare | Mode::Probe => worker_startup::prepare(
            fence.kind,
            capture,
            &matches,
            send_key,
            bypass,
            fresh,
            within_deadline(timeout),
        ),
    };
    if passive && report.state == worker_startup::State::Blocked {
        if let Some(message) = capture()
            .as_deref()
            .and_then(|screen| worker_startup::operator_startup_prompt(fence.kind, screen))
        {
            report.reason = Some(message.to_owned());
        }
    }
    if !matches() {
        // The process this launch started is gone (or its pane now holds
        // another): a terminal observation, never stamped on what is
        // there now.
        return Ok(Report {
            state: worker_startup::State::Exited,
            answered: report.answered,
            reason: Some("the agent exited (or its pane changed) during startup".into()),
        });
    }
    // A read-only probe promotes positive evidence. A busy composer, a
    // person's draft, or a partial capture cannot invalidate startup proof.
    if mode == Mode::Probe && report.state != worker_startup::State::Ready {
        return Ok(report);
    }
    let state = if report.state == worker_startup::State::Ready {
        "ready"
    } else {
        "blocked"
    };
    control.run(&[
        "set-option",
        "-p",
        "-t",
        pane,
        "@tend_input_readiness",
        state,
    ])?;
    Ok(report)
}

#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// Exact pane returned by a worker launch.
    #[arg(long)]
    pub pane: String,
    /// Launch receipt id; refuses a different or recycled pane.
    #[arg(long)]
    pub launch_id: String,
    /// Explicit directory authorized for this worker.
    #[arg(long)]
    pub cwd: PathBuf,
    /// Explicit tmux/rmux server name or path; never inferred from the caller.
    #[arg(long)]
    pub tmux_socket: String,
    /// Confirm composer readiness without pressing keys or answering setup.
    #[arg(long)]
    pub observe_only: bool,
}

pub fn run(args: Args) -> Result<()> {
    let host = tend::backend::pane_id_host_kind(&args.pane)
        .filter(|host| crate::mux_control::supported(*host))
        .context("expected an exact tmux or rmux pane id")?;
    let pane = args.pane.strip_prefix("rmux:").unwrap_or(&args.pane);
    let endpoint = tend::BackendEndpoint {
        host,
        socket: args.tmux_socket,
    };
    crate::mux_control::with_endpoint(Some(endpoint), || {
        let control = Control::Ambient;
        let marker = control.output(&[
            "show-options",
            "-p",
            "-v",
            "-t",
            pane,
            "@tend_worker_launch",
        ])?;
        anyhow::ensure!(
            marker.trim() == args.launch_id,
            "only the exact dedicated worker launch may be prepared"
        );
        // Recovery never grants bypass permission. A worker explicitly launched
        // with it can finish that dialog in its original launch transaction.
        let report = if args.observe_only {
            probe(pane, &args.cwd, &args.launch_id)?
        } else {
            prepare(pane, &args.cwd, &args.launch_id, false)?
        };
        println!("{}", serde_json::to_string(&report)?);
        anyhow::ensure!(
            report.state == worker_startup::State::Ready,
            "worker is not input-ready"
        );
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_provider_permission_primary_start_is_passive() {
        assert_eq!(Mode::for_launch(false, false, false), Mode::Probe);
        assert!(Mode::for_launch(true, false, false).passive(false));
        assert_eq!(Mode::for_launch(false, true, false), Mode::Prepare);
    }

    use super::*;
    struct Cleanup(Control);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.run(&["kill-server"]);
        }
    }
    #[test]
    #[ignore = "live isolated tmux fixture; no coding agent or model is started"]
    fn trust_to_input_is_prepared_without_an_agent_turn() {
        assert_worker_preparation(tend::HostKind::Tmux);
    }

    #[test]
    #[ignore = "live isolated rmux fixture; no coding agent or model is started"]
    fn rmux_probe_preserves_ready_while_the_worker_is_busy() {
        assert_worker_preparation(tend::HostKind::Rmux);
    }

    #[allow(clippy::too_many_lines)] // same isolated terminal exercises the entire launch lifecycle
    fn assert_worker_preparation(host: tend::HostKind) {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = tend::BackendEndpoint {
            host,
            socket: dir
                .path()
                .join("server.sock")
                .to_string_lossy()
                .into_owned(),
        };
        let control = Control::Endpoint(endpoint.clone());
        let _cleanup = Cleanup(control.clone());
        let script = dir.path().join("startup.py");
        std::fs::write(&script, r"import os,tty,time
os.chdir(os.path.dirname(__file__))
tty.setraw(0)
print('\x1b[2J\x1b[H ❯ No, exit\r\n   Yes, I trust this folder\r\n Enter to confirm · Esc to cancel',end='',flush=True)
data=b''
while not data.endswith(b'\r'): data+=os.read(0,1)
open('keys.hex','w').write(data.hex())
ready='\x1b[2J\x1b[HClaude Code\r\n❯ \r\n ? for shortcuts'
print(ready,end='',flush=True)
while True:
    key=os.read(0,1)
    if not key: break
    if key==b's': print(ready+'\r\n✻ Thinking… (12s · esc to interrupt)',end='',flush=True)
    if key==b'r': print(ready,end='',flush=True)
").unwrap();
        let line = tend::shell::Dialect::Posix.command_line(&["python3", script.to_str().unwrap()]);
        let out = control
            .output(&[
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-x",
                "120",
                "-y",
                "40",
                "-s",
                "fixture",
                "-c",
                dir.path().to_str().unwrap(),
                &line,
            ])
            .unwrap();
        let pane = out.trim();
        control
            .run(&[
                "set-option",
                "-p",
                "-t",
                pane,
                "@tend_launch_id",
                "fixture-launch",
            ])
            .unwrap();
        control
            .run(&["set-option", "-p", "-t", pane, "@tend_agent", "claude"])
            .unwrap();
        control
            .run(&[
                "set-option",
                "-p",
                "-t",
                pane,
                "@tend_worker_launch",
                "fixture-launch",
            ])
            .unwrap();
        // A wrong launch id is rejected before any key can be sent.
        crate::mux_control::with_endpoint(Some(endpoint.clone()), || {
            assert!(prepare(pane, dir.path(), "wrong-launch", false).is_err());
        });
        // Recovery may observe the gate, but must never answer it.
        let blocked = crate::mux_control::with_endpoint(Some(endpoint.clone()), || {
            probe(pane, dir.path(), "fixture-launch")
        })
        .unwrap();
        assert_eq!(blocked.state, worker_startup::State::Blocked);
        assert!(blocked.answered.is_empty());
        assert!(!dir.path().join("keys.hex").exists());
        let report = crate::mux_control::with_endpoint(Some(endpoint.clone()), || {
            prepare(pane, dir.path(), "fixture-launch", false)
        })
        .unwrap();
        assert_eq!(
            report.state,
            worker_startup::State::Ready,
            "{host:?}: {report:?}, keys={:?}, screen={:?}",
            std::fs::read_to_string(dir.path().join("keys.hex")),
            control.output(&["capture-pane", "-p", "-J", "-t", pane]),
        );
        assert_eq!(report.answered, ["trusted the folder"]);
        let readiness = || {
            control
                .output(&[
                    "show-options",
                    "-p",
                    "-v",
                    "-t",
                    pane,
                    "@tend_input_readiness",
                ])
                .unwrap()
        };
        assert_eq!(readiness().trim(), "ready");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("keys.hex")).unwrap(),
            "1b5b420d"
        );
        let observe = || {
            run(Args {
                pane: if host == tend::HostKind::Rmux {
                    format!("rmux:{pane}")
                } else {
                    pane.to_owned()
                },
                launch_id: "fixture-launch".into(),
                cwd: dir.path().to_owned(),
                tmux_socket: endpoint.socket.clone(),
                observe_only: true,
            })
        };
        control.run(&["send-keys", "-t", pane, "s"]).unwrap();
        assert!(observe().is_err(), "a busy composer is not ready for input");
        assert_eq!(readiness().trim(), "ready", "startup proof remains valid");
        control.run(&["send-keys", "-t", pane, "r"]).unwrap();
        observe().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("keys.hex")).unwrap(),
            "1b5b420d"
        );
    }
}
