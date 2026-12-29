//! End-to-end test: spawn the real `tendd` binary, drive it via the real
//! `tend` CLI, assert observable state.
//!
//! Cargo supplies the CLI path from this package. Build the sibling `tendd`
//! binary in the same target/profile directory before running these tests.

#[cfg(unix)]
mod common;

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn bin(name: &str) -> PathBuf {
    // Cargo only supplies paths for this package's binaries. Use the CLI as
    // the anchor so custom CARGO_TARGET_DIR and non-debug profiles also work.
    let path = Path::new(env!("CARGO_BIN_EXE_tend"))
        .with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.exists(),
        "{} is not built: run `cargo build -p {name}` with this profile and target dir first",
        path.display()
    );
    path
}

/// Whether the daemon serves `path`. A Windows named pipe leaves no file;
/// a Unix socket file can outlive its daemon, so Unix keeps asking for the
/// file the daemon unlinks on a clean stop.
fn endpoint_exists(path: &Path) -> bool {
    if cfg!(unix) {
        path.exists()
    } else {
        tend::transport::endpoint_is_live(path)
    }
}

/// A TOML literal string: Windows paths carry `\`, which a basic string
/// would read as escapes.
fn toml_path(path: &Path) -> String {
    let text = path.display().to_string();
    assert!(!text.contains('\''), "{text}");
    format!("'{text}'")
}

/// Ceiling on a fresh tendd's start, not its expected time: it serves its
/// endpoint in well under a second on an idle machine, but a loaded Windows
/// runner (a dozen e2e daemons starting at once, freshly linked binaries
/// being scanned) has taken longer than 3 s. [`wait_for_daemon`] returns as
/// soon as the endpoint is live and fails as soon as the daemon exits, so a
/// generous ceiling costs nothing except on a hung start.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(30);

/// Wait until the daemon `child` serves `path`. Panics at once if it exits
/// first, and after [`DAEMON_READY_TIMEOUT`] if it never serves (killing it
/// so the test leaves nothing behind). `log` is the file its stderr goes to,
/// quoted in the panic.
fn wait_for_daemon(child: &mut Child, path: &Path, log: Option<&Path>) {
    let start = Instant::now();
    loop {
        if endpoint_exists(path) {
            return;
        }
        if let Some(status) = child.try_wait().expect("poll tendd") {
            panic!(
                "tendd exited ({status}) before serving {}{}",
                path.display(),
                log_tail(log)
            );
        }
        if start.elapsed() >= DAEMON_READY_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "tendd did not serve {} within {:?}{}",
                path.display(),
                DAEMON_READY_TIMEOUT,
                log_tail(log)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The end of a daemon's stderr log, for a failure message.
fn log_tail(log: Option<&Path>) -> String {
    let Some(text) = log.and_then(|p| std::fs::read_to_string(p).ok()) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(40)..].join("\n");
    format!("\n--- tendd stderr (last 40 lines) ---\n{tail}")
}

/// A file for a daemon's stderr, so a failed start can show why.
fn stderr_log(path: &Path) -> Stdio {
    Stdio::from(std::fs::File::create(path).expect("create tendd stderr log"))
}

/// The NDJSON file at `path` once it holds complete lines naming every one
/// of `needles`, or whatever it holds after a 10 s ceiling. Writers append
/// asynchronously (the IPC layer answers from memory), so a fixed sleep
/// before reading it flakes on a slow disk.
fn wait_for_records(path: &Path, needles: &[&str]) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let complete = text.ends_with('\n') && needles.iter().all(|n| text.contains(n));
        if complete || Instant::now() >= deadline {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Private data/state homes under `dir`, created.
fn isolated_homes(dir: &Path) -> (PathBuf, PathBuf) {
    let data_home = dir.join("data-home");
    let state_home = dir.join("state-home");
    std::fs::create_dir_all(&data_home).expect("create isolated data home");
    std::fs::create_dir_all(&state_home).expect("create isolated state home");
    (data_home, state_home)
}

struct Daemon {
    child: Child,
    socket: PathBuf,
    config: PathBuf,
    /// Keep test processes away from the operator's real tmux server. This is
    /// especially important for daemon startup, which may heal the tmux-global
    /// `TEND_SOCKET` when it owns the selected canonical socket.
    tmux_tmpdir: PathBuf,
    /// Per-test `XDG_DATA_HOME` / `XDG_STATE_HOME` for the daemon and every
    /// CLI call. Config paths alone do not isolate the data directory:
    /// tendd's directory retention, launch archives and the hook spool all
    /// resolve it from the environment, and an unset `XDG_DATA_HOME` is the
    /// operator's real one. Before this, e2e daemons pruned the real
    /// `backups/` and CLI hooks could spool into the real hook spool.
    data_home: PathBuf,
    state_home: PathBuf,
    /// The sandbox a test that launches agents runs in, daemon and CLI alike.
    #[cfg(unix)]
    sandbox: Option<common::Sandbox>,
    /// Per-test history NDJSON path. Tests that want to verify on-disk
    /// persistence read this directly; tests that don't care about
    /// history simply ignore it.
    history: PathBuf,
    // Read by a Unix-only test.
    #[cfg_attr(not(unix), allow(dead_code))]
    activity: PathBuf,
}

impl Daemon {
    fn spawn() -> Self {
        Self::spawn_with(None)
    }

    /// Spawn the daemon with an inline TOML config written to a tempfile.
    /// Even when no extra config is supplied, we always pin the history
    /// file to a tempdir so test runs never pollute the operator's real
    /// `$XDG_DATA_HOME/tend/prompts.ndjson`.
    fn spawn_with(extra_toml: Option<&str>) -> Self {
        Self::spawn_with_env(extra_toml, &[])
    }

    fn spawn_with_env(extra_toml: Option<&str>, env: &[(&str, String)]) -> Self {
        Self::spawn_prepared(extra_toml, env, |_| {})
    }

    /// A daemon that may be asked to launch agents: it and every CLI call
    /// start inside `sandbox`, with nothing of the operator's environment.
    #[cfg(unix)]
    fn spawn_sandboxed(sandbox: common::Sandbox) -> Self {
        sandbox.assert_isolated();
        let mut daemon = Self::spawn_prepared(None, &[], |command| sandbox.apply(command));
        daemon.sandbox = Some(sandbox);
        daemon
    }

    /// `prepare` runs on the daemon's command before anything is set on it.
    fn spawn_prepared(
        extra_toml: Option<&str>,
        env: &[(&str, String)],
        prepare: impl FnOnce(&mut Command),
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        // Leak tempdir intentionally — it's owned by the test's lifetime.
        let dir = dir.keep();
        let socket = dir.join("tend-e2e.sock");
        let history_path = dir.join("prompts.ndjson");
        let state_path = dir.join("state.json");
        let activity_path = dir.join("activity.ndjson");
        let session_activity_path = dir.join("session-activity.json");
        let tmux_tmpdir = dir.join("tmux-tmp");
        std::fs::create_dir(&tmux_tmpdir).expect("create isolated tmux tmpdir");
        let (mut data_home, mut state_home) = isolated_homes(&dir);
        // A test that brings its own homes (to share them with its own CLI
        // calls) keeps them; the daemon and `cli()` then agree on them.
        for (key, value) in env {
            match *key {
                "XDG_DATA_HOME" => data_home = PathBuf::from(value),
                "XDG_STATE_HOME" => state_home = PathBuf::from(value),
                _ => {}
            }
        }

        // Default config that isolates persisted state into the per-test tempdir.
        // Tests that want richer config concatenate their own TOML body.
        let mut toml = format!(
            r"
[history]
path = {}

[state]
path = {}

[activity]
path = {}

[session_activity]
path = {}

[reconciler]
enabled = false
",
            toml_path(&history_path),
            toml_path(&state_path),
            toml_path(&activity_path),
            toml_path(&session_activity_path)
        );
        if let Some(extra) = extra_toml {
            toml.push_str(extra);
        }
        let cfg_path = dir.join("tend-e2e.toml");
        std::fs::write(&cfg_path, &toml).expect("write test config");

        let stderr_path = dir.join("tendd.stderr");
        let mut command = Command::new(bin("tendd"));
        prepare(&mut command);
        let mut child = command
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .arg("--socket")
            .arg(&socket)
            .arg("--config")
            .arg(&cfg_path)
            // `--config` configures the daemon alone. An `agent_start` or
            // `work up` it runs reads the CLI's config, which is this
            // variable or else the operator's real file.
            .env("TEND_CONFIG", &cfg_path)
            .env("RUST_LOG", "tend=warn")
            .env("XDG_DATA_HOME", &data_home)
            .env("XDG_STATE_HOME", &state_home)
            .env_remove("RMUX")
            .env_remove("RMUX_PANE")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env("TMUX_TMPDIR", &tmux_tmpdir)
            .stdout(Stdio::null())
            .stderr(stderr_log(&stderr_path))
            .spawn()
            .expect("spawn tendd");
        wait_for_daemon(&mut child, &socket, Some(&stderr_path));
        Self {
            child,
            socket,
            config: cfg_path,
            tmux_tmpdir,
            data_home,
            state_home,
            #[cfg(unix)]
            sandbox: None,
            history: history_path,
            activity: activity_path,
        }
    }

    fn cli(&self) -> Command {
        let mut c = Command::new(bin("tend"));
        #[cfg(unix)]
        if let Some(sandbox) = &self.sandbox {
            sandbox.apply(&mut c);
        }
        c.env("TEND_SOCKET", &self.socket);
        // Keep the client half of each E2E test isolated too. Without this,
        // the daemon reads the temporary config while the CLI can pick up an
        // operator's real ~/.config/tend/config.toml.
        c.env("TEND_CONFIG", &self.config);
        c.env("XDG_DATA_HOME", &self.data_home);
        c.env("XDG_STATE_HOME", &self.state_home);
        c.env_remove("RMUX")
            .env_remove("RMUX_PANE")
            .env_remove("TMUX");
        c.env_remove("TMUX_PANE");
        c.env("TMUX_TMPDIR", &self.tmux_tmpdir);
        c
    }

    #[cfg(unix)]
    fn terminate(&mut self) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .expect("send SIGTERM to tendd");
        assert!(status.success(), "kill -TERM failed: {status}");

        self.wait_for_exit(Duration::from_secs(5));
    }

    fn wait_for_exit(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if self
                .child
                .try_wait()
                .expect("poll tendd shutdown")
                .is_some()
            {
                return;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("tendd did not exit within {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Send SIGKILL — the test already asserted what it cared about, and
        // we only need cleanup here.
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[test]
fn onboarding_prints_even_when_config_is_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("invalid.toml");
    std::fs::write(&config, "[unknown]\nvalue = true\n").unwrap();
    let output = Command::new(bin("tend"))
        .args(["--config", config.to_str().unwrap(), "onboard", "--print"])
        .output()
        .expect("run onboarding");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Not the count — that lives in the tour, and pinning a number here is how
    // the guide came to claim fifteen steps while the tour ran sixteen.
    assert!(stdout.contains("Tend live onboarding ·"));
    assert!(stdout.contains("steps"));
    assert!(stdout.contains("private tmux server, tendd, and mailbox"));
    assert!(stdout.contains("tmux new-session -s tend-onboarding"));
    assert!(stdout.contains("tmux ls"));
    assert!(stdout.contains("tend watch"));
    assert!(stdout.contains("tend attend"));
    assert!(stdout.contains("tend msg inbox"));
    assert!(stdout.contains("session is a workspace"));

    let korean = Command::new(bin("tend"))
        .args([
            "--config",
            config.to_str().unwrap(),
            "onboard",
            "--print",
            "--lang",
            "ko",
        ])
        .output()
        .expect("run Korean onboarding");
    assert!(korean.status.success());
    let stdout = String::from_utf8_lossy(&korean.stdout);
    assert!(stdout.contains("Tend 라이브 온보딩 ·"));
    assert!(stdout.contains("단계"));
    assert!(stdout.contains("전용 tmux server, tendd, mailbox"));
    assert!(stdout.contains("tend msg send @claude \"어디까지 됐나요?\""));
    assert!(stdout.contains("session은 workspace"));

    let compatibility_alias = Command::new(bin("tend"))
        .args([
            "--config",
            config.to_str().unwrap(),
            "onboard",
            "--tmux",
            "--print",
            "--lang",
            "ko",
        ])
        .output()
        .expect("run unified onboarding through the compatibility alias");
    assert!(compatibility_alias.status.success());
    let stdout = String::from_utf8_lossy(&compatibility_alias.stdout);
    assert!(stdout.contains("Tend 라이브 온보딩 ·"));
    assert!(stdout.contains("단계"));
    assert!(stdout.contains("tend msg inbox"));
    assert!(stdout.contains("F12"));
}

#[test]
fn collaboration_cli_exposes_history_and_correlation_options() {
    let list = Command::new(bin("tend"))
        .args(["msg", "list", "--help"])
        .output()
        .expect("show msg list help");
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list_help = String::from_utf8_lossy(&list.stdout);
    for flag in [
        "--since",
        "--workspace",
        "--work",
        "--thread",
        "--kind",
        "--status",
        "--window",
        "--room",
        "--limit",
        "--offset",
    ] {
        assert!(list_help.contains(flag), "missing {flag} in:\n{list_help}");
    }

    let send = Command::new(bin("tend"))
        .args(["msg", "send", "--help"])
        .output()
        .expect("show msg send help");
    assert!(
        send.status.success(),
        "{}",
        String::from_utf8_lossy(&send.stderr)
    );
    let send_help = String::from_utf8_lossy(&send.stdout);
    for flag in [
        "--thread",
        "--parent",
        "--workspace",
        "--work",
        "--run",
        "--artifact",
        "--link",
    ] {
        assert!(send_help.contains(flag), "missing {flag} in:\n{send_help}");
    }

    let watch = Command::new(bin("tend"))
        .args(["watch", "--help"])
        .output()
        .expect("show watch help");
    assert!(
        watch.status.success(),
        "{}",
        String::from_utf8_lossy(&watch.stderr)
    );
    let watch_help = String::from_utf8_lossy(&watch.stdout);
    assert!(
        watch_help.contains("--collab-layout"),
        "missing --collab-layout in:\n{watch_help}"
    );
    assert!(watch_help.contains("table"));
    assert!(watch_help.contains("sequence"));
}

#[test]
fn claude_hook_round_trip() {
    let d = Daemon::spawn();

    // Invoke the hook as Claude Code would.
    let mut hook = d
        .cli()
        .args(["hook", "claude", "--event", "user_prompt_submit"])
        .env("TMUX_PANE", "%99")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tend hook");
    hook.stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"session_id":"sess-e2e","prompt":"hello e2e"}"#)
        .unwrap();
    let status = hook.wait().expect("hook exit");
    assert!(status.success(), "hook command failed");

    // Query via the CLI.
    let out = d.cli().arg("status").output().expect("run status");
    assert!(
        out.status.success(),
        "status failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("hello e2e"),
        "unexpected status output:\n{stdout}"
    );
}

/// Init's notify-only Claude `PermissionRequest` hook sits on Claude's
/// permission path for every session: whatever happens it exits 0 with
/// empty stdout and stderr, so Claude shows its own dialog (C7-C).
#[test]
fn claude_permission_notice_never_answers_or_fails() {
    let d = Daemon::spawn();
    let run = |socket: &Path, payload: &[u8]| {
        let mut hook = d
            .cli()
            .args(["hook", "claude", "--event", "permission_notice"])
            .env("TEND_SOCKET", socket)
            .env("TMUX_PANE", "%98")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tend hook");
        hook.stdin.as_mut().unwrap().write_all(payload).unwrap();
        let out = hook.wait_with_output().expect("hook exit");
        assert!(out.status.success(), "hook failed: {out:?}");
        assert!(out.stdout.is_empty(), "a decision was printed: {out:?}");
        assert!(
            out.stderr.is_empty(),
            "Claude would show a hook error: {out:?}"
        );
    };
    let missing = d.socket.with_file_name("no-daemon.sock");
    run(&d.socket, b"not json at all");
    run(
        &missing,
        br#"{"session_id":"sess-notice","tool_name":"Bash"}"#,
    );
    run(
        &d.socket,
        br#"{"session_id":"sess-notice","tool_name":"Bash"}"#,
    );

    let out = d.cli().args(["agents", "--json"]).output().expect("agents");
    let agents = String::from_utf8_lossy(&out.stdout);
    assert!(
        agents.contains("sess-notice") && agents.contains("waiting_choice"),
        "the notice did not reach the daemon:\n{agents}"
    );
}

/// A question of a Claude that Tend started is a question: the deciding
/// hook returns at once without an answer, the row says what is asked, and
/// Claude's own later notice does not replace it.
#[test]
fn a_question_is_never_a_permission_card() {
    let d = Daemon::spawn();
    let payload = br#"{"session_id":"sess-asks","cwd":"/tmp","hook_event_name":"PermissionRequest","tool_name":"AskUserQuestion","notification_type":"permission_prompt","message":"Claude needs your permission","tool_input":{"questions":[{"question":"Keep the old column?"}]}}"#;
    let started = std::time::Instant::now();
    for event in [
        "pre_tool_use",
        "permission_request",
        "permission_notice",
        "notification",
    ] {
        let mut hook = d
            .cli()
            .args(["hook", "claude", "--event", event])
            .env("TMUX_PANE", "%97")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tend hook");
        hook.stdin.as_mut().unwrap().write_all(payload).unwrap();
        let out = hook.wait_with_output().expect("hook exit");
        assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
        let out = d.cli().args(["agents", "--json"]).output().expect("agents");
        let agents = String::from_utf8_lossy(&out.stdout);
        assert!(
            agents.contains("Claude asks: Keep the old column?")
                && agents.contains("waiting_choice"),
            "after {event}:\n{agents}"
        );
    }
    // A card would have held the hook for its whole wait.
    assert!(started.elapsed() < tend::provider_approval::WAIT);
}

/// End-to-end test for the disk-backed prompt history pipeline:
///
/// 1. Spawn daemon with an isolated history file under a tempdir.
/// 2. Drive a prompt through the `claude` hook (the production path).
/// 3. Assert `tend recap` shows the prompt — proves the history made it
///    through the `apply()` → `PromptHistory::append()` → IPC →
///    `Client::recent_prompts` round trip.
/// 4. Re-submit the same hook with a different prompt, assert recap shows
///    both — proves bounded history doesn't drop the older one
///    immediately and ordering is newest-first.
#[test]
fn recap_surfaces_disk_backed_prompt_history() {
    let d = Daemon::spawn();
    let history_path = d.history.clone();

    let send = |prompt: &str| {
        let mut hook = d
            .cli()
            .args(["hook", "claude", "--event", "user_prompt_submit"])
            .env("TMUX_PANE", "%77")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn hook");
        let payload = format!(r#"{{"session_id":"sess-recap","prompt":"{prompt}"}}"#);
        hook.stdin
            .as_mut()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let status = hook.wait().expect("hook exit");
        assert!(status.success(), "hook command failed");
    };

    send("first message");
    send("second message");

    let out = d
        .cli()
        .args(["recap", "--pane", "%77"])
        .output()
        .expect("run recap");
    assert!(
        out.status.success(),
        "recap failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("first message"),
        "recap missing earlier history entry:\n{stdout}"
    );
    assert!(
        stdout.contains("second message"),
        "recap missing live last_prompt:\n{stdout}"
    );

    // Verify the on-disk file is what we expect — proves we're not just
    // hitting an in-memory cache that lies about persistence.
    let on_disk = wait_for_records(&history_path, &["first message", "second message"]);
    assert!(on_disk.contains("first message"), "{on_disk}");
    assert!(on_disk.contains("second message"), "{on_disk}");
    assert!(
        on_disk.lines().count() >= 2,
        "expected at least 2 NDJSON lines, got:\n{on_disk}"
    );
}

#[cfg(unix)]
#[test]
fn graceful_shutdown_drains_prompt_and_activity_writers() {
    let mut daemon = Daemon::spawn();
    let mut hook = daemon
        .cli()
        .args(["hook", "claude", "--event", "user_prompt_submit"])
        .env("TMUX_PANE", "%88")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn final hook");
    hook.stdin
        .as_mut()
        .expect("hook stdin")
        .write_all(br#"{"session_id":"sess-shutdown","prompt":"persist before exit"}"#)
        .expect("write final hook");
    let output = hook.wait_with_output().expect("wait for final hook");
    assert!(
        output.status.success(),
        "hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    daemon.terminate();

    let history = std::fs::read_to_string(&daemon.history).expect("read prompt history");
    assert!(
        history.contains("persist before exit"),
        "history:\n{history}"
    );
    let activity = std::fs::read_to_string(&daemon.activity).expect("read activity ledger");
    assert!(activity.contains("sess-shutdown"), "activity:\n{activity}");
    assert!(
        activity.contains("state_transition"),
        "activity:\n{activity}"
    );
}

#[test]
fn daemon_lifecycle_commands_round_trip() {
    let mut daemon = Daemon::spawn();

    let start = daemon
        .cli()
        .args(["daemon", "start"])
        .output()
        .expect("run daemon start");
    assert!(start.status.success());
    assert!(String::from_utf8_lossy(&start.stdout).contains("already running"));

    let status = daemon
        .cli()
        .args(["daemon", "status"])
        .output()
        .expect("run daemon status");
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("generation: 0"));
    let boot_id = |daemon: &Daemon| {
        let output = daemon
            .cli()
            .args(["daemon", "status", "--json"])
            .output()
            .expect("run daemon status --json");
        assert!(output.status.success());
        let value: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("status --json is JSON");
        assert_eq!(value["running"], true);
        let id = value["boot_id"].as_str().expect("boot_id").to_string();
        assert_eq!(id.len(), 32, "{id}");
        (id, value["generation"].as_u64())
    };
    let (first_boot, first_generation) = boot_id(&daemon);
    assert_eq!(first_generation, Some(0));
    assert_eq!(boot_id(&daemon).0, first_boot, "stable within a process");

    let restart = daemon
        .cli()
        .args(["daemon", "restart"])
        .output()
        .expect("run daemon restart");
    assert!(
        restart.status.success(),
        "daemon restart: {}\nstdout: {}\nstderr: {}{}",
        restart.status,
        String::from_utf8_lossy(&restart.stdout),
        String::from_utf8_lossy(&restart.stderr),
        log_tail(Some(&daemon.config.with_file_name("tendd.stderr")))
    );
    assert!(String::from_utf8_lossy(&restart.stdout).contains("generation: 1"));
    let (second_boot, second_generation) = boot_id(&daemon);
    assert_eq!(second_generation, Some(1));
    assert_ne!(second_boot, first_boot, "a re-exec draws a new boot id");

    let stop = daemon
        .cli()
        .args(["daemon", "stop"])
        .output()
        .expect("run daemon stop");
    assert!(
        stop.status.success(),
        "{}",
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(String::from_utf8_lossy(&stop.stdout).contains("tendd stopped"));
    daemon.wait_for_exit(Duration::from_secs(5));
    assert!(!endpoint_exists(&daemon.socket));

    let status = daemon
        .cli()
        .args(["daemon", "status"])
        .output()
        .expect("run daemon status after stop");
    assert!(!status.status.success());
    assert!(String::from_utf8_lossy(&status.stderr).contains("is not running"));
}

#[test]
fn claude_statusline_forward_passes_stdin_to_command() {
    // Use `--forward cat` as a trivial passthrough: whatever we write to
    // tend's stdin should appear verbatim on tend's stdout. This exercises
    // the full forward path (spawn, feed stdin, relay stdout, propagate
    // exit code) without depending on the daemon or `npx`.
    let d = Daemon::spawn();

    let payload = br#"{"session_id":"sess-fwd","cwd":"/tmp","model":{"display_name":"Opus"}}"#;

    // Windows forwards through PowerShell, whose `cat` is `Get-Content` and
    // reads no stdin; this is its byte-for-byte passthrough.
    let passthrough = if cfg!(windows) {
        "[Console]::Out.Write([Console]::In.ReadToEnd())"
    } else {
        "cat"
    };
    let mut child = d
        .cli()
        .args(["hook", "claude-statusline", "--forward", passthrough])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tend hook claude-statusline --forward cat");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload)
        .expect("write stdin");
    // Drop stdin so `cat` sees EOF.
    drop(child.stdin.take());

    let out = child.wait_with_output().expect("wait forward");
    assert!(
        out.status.success(),
        "forward command failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        out.stdout,
        payload,
        "forwarded stdout should mirror stdin byte-for-byte; got {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// Variant of [`Daemon::spawn`] that turns the HTTP dashboard on,
/// binds it to port 0 (OS-picked), and reads stderr until it sees the
/// "dashboard listening" log line so the test gets the actual port.
/// Returns `None` if `curl` is unavailable on PATH — test functions
/// turn that into a `return` so dashboard tests are skipped without
/// failing the suite on minimal CI images.
struct DashboardDaemon {
    daemon: Daemon,
    port: u16,
}

fn curl_available() -> bool {
    Command::new("curl")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The port the dashboard daemon `child` logs. Kills it before panicking:
/// it is not yet wrapped in `Daemon`, and dropping a `Child` leaves it running.
fn dashboard_port(rx: &mpsc::Receiver<u16>, child: &mut Child) -> u16 {
    match rx.recv_timeout(DAEMON_READY_TIMEOUT) {
        Ok(port) => port,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("dashboard never logged its bound port ({e})");
        }
    }
}

fn spawn_dashboard(token: Option<&str>) -> Option<DashboardDaemon> {
    if !curl_available() {
        eprintln!("skipping dashboard test — curl not on PATH");
        return None;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.keep();
    let socket = dir.join("tend-dash.sock");
    let history_path = dir.join("prompts.ndjson");
    let state_path = dir.join("state.json");
    let activity_path = dir.join("activity.ndjson");
    let session_activity_path = dir.join("session-activity.json");
    let tmux_tmpdir = dir.join("tmux-tmp");
    std::fs::create_dir(&tmux_tmpdir).expect("create isolated tmux tmpdir");
    let (data_home, state_home) = isolated_homes(&dir);

    // Tests that want the open surface must explicitly opt into the
    // `auth = "none"` escape hatch. A `Some(token)` case is wired via
    // `--dashboard-token` below and keeps the default token auth.
    let dashboard_auth = if token.is_none() {
        "\n[dashboard]\nauth = \"none\"\n"
    } else {
        ""
    };

    // Isolate persisted state so dashboard tests don't read or write the
    // operator's real `$XDG_DATA_HOME/tend/*` files.
    let cfg_path = dir.join("tend-dash.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r"
[history]
path = {}

[state]
path = {}

[activity]
path = {}

[session_activity]
path = {}
{}",
            toml_path(&history_path),
            toml_path(&state_path),
            toml_path(&activity_path),
            toml_path(&session_activity_path),
            dashboard_auth,
        ),
    )
    .expect("write dashboard test config");

    let mut cmd = Command::new(bin("tendd"));
    cmd.arg("--socket")
        .arg(&socket)
        .arg("--config")
        .arg(&cfg_path)
        .arg("--dashboard")
        .arg("--dashboard-bind")
        .arg("127.0.0.1:0")
        .env("RUST_LOG", "tend=info")
        .env("XDG_DATA_HOME", &data_home)
        .env("XDG_STATE_HOME", &state_home)
        .env_remove("RMUX")
        .env_remove("RMUX_PANE")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env("TMUX_TMPDIR", &tmux_tmpdir)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(t) = token {
        cmd.arg("--dashboard-token").arg(t);
    }
    let mut child = cmd.spawn().expect("spawn tendd");

    // Read stderr in a thread; signal back the bound port via a channel.
    let stderr = child.stderr.take().expect("stderr piped");
    let (tx, rx) = mpsc::channel::<u16>();
    std::thread::spawn(move || {
        let reader = std::io::BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            if line.contains("dashboard listening") {
                if let Some(port) = line
                    .split_whitespace()
                    .find_map(|tok| tok.strip_prefix("addr="))
                    .and_then(|a| a.rsplit(':').next())
                    .and_then(|p| p.parse::<u16>().ok())
                {
                    let _ = tx.send(port);
                    // Keep draining so the child's stderr buffer
                    // never fills.
                }
            }
        }
    });

    let port = dashboard_port(&rx, &mut child);
    wait_for_daemon(&mut child, &socket, None);

    Some(DashboardDaemon {
        daemon: Daemon {
            child,
            socket,
            config: cfg_path,
            tmux_tmpdir,
            data_home,
            state_home,
            #[cfg(unix)]
            sandbox: None,
            history: history_path,
            activity: activity_path,
        },
        port,
    })
}

fn curl_status(url: &str, header: Option<&str>) -> u16 {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-s",
        "-o",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
        "-w",
        "%{http_code}",
        "--max-time",
        "2",
    ]);
    if let Some(h) = header {
        cmd.arg("-H").arg(h);
    }
    cmd.arg(url);
    let out = cmd.output().expect("curl");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

fn curl_body(url: &str, header: Option<&str>) -> String {
    let mut cmd = Command::new("curl");
    cmd.args(["-s", "--max-time", "2"]);
    if let Some(h) = header {
        cmd.arg("-H").arg(h);
    }
    cmd.arg(url);
    let out = cmd.output().expect("curl");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn manual_dashboard_without_token_fails_startup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("tend-dash.toml");
    let socket = dir.path().join("tend-dash.sock");
    std::fs::write(&cfg_path, "").expect("write empty config");

    let mut child = Command::new(bin("tendd"))
        .arg("--socket")
        .arg(&socket)
        .arg("--config")
        .arg(&cfg_path)
        .arg("--dashboard")
        .arg("--dashboard-bind")
        .arg("127.0.0.1:0")
        .env("XDG_DATA_HOME", dir.path().join("data-home"))
        .env("XDG_STATE_HOME", dir.path().join("state-home"))
        .env_remove("TEND_DASHBOARD_TOKEN")
        .env_remove("TEND_DASHBOARD_AUTH")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run tendd without dashboard token");
    // A ceiling, not the expected time: the rejection comes at once.
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    loop {
        if child.try_wait().expect("poll tendd startup").is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "tendd did not reject a missing dashboard token within {DAEMON_READY_TIMEOUT:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child
        .wait_with_output()
        .expect("collect tendd missing-token output");

    assert!(!out.status.success(), "tendd unexpectedly started");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--dashboard-token"), "stderr:\n{stderr}");
    assert!(
        stderr.contains("dashboard.auth=\"none\""),
        "stderr:\n{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn init_dashboard_prints_fragment_url_for_persisted_token() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().expect("tempdir");
    let tools_dir = dir.path().join("tools");
    std::fs::create_dir(&tools_dir).expect("create fake tools dir");
    for (name, version_arg) in [("cargo", "--version"), ("tmux", "-V")] {
        let path = tools_dir.join(name);
        tend::test_support::write_executable(
            &path,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"{version_arg}\" ]; then echo '{name} test'; exit 0; fi\nexit 1\n"
            ),
            0o755,
        );
    }

    let config_home = dir.path().join("config");
    let socket = dir.path().join("tend-init.sock");
    let out = Command::new(bin("tend"))
        .arg("--socket")
        .arg(&socket)
        .args([
            "init",
            "--yes",
            "--component",
            "dashboard",
            "--start-daemon=false",
        ])
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_DATA_HOME", dir.path().join("data-home"))
        .env("XDG_STATE_HOME", dir.path().join("state-home"))
        .env("PATH", &tools_dir)
        .env_remove("TEND_CONFIG")
        .output()
        .expect("run tend init for dashboard");

    assert!(
        out.status.success(),
        "tend init failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let marker = "Dashboard: http://127.0.0.1:7878/#token=";
    let token = stdout
        .lines()
        .find_map(|line| line.split_once(marker).map(|(_, token)| token.trim()))
        .expect("init output must contain fragment bootstrap URL");
    assert_eq!(token.len(), 64, "unexpected token in stdout:\n{stdout}");
    assert!(!stdout.contains("/?token="), "stdout:\n{stdout}");

    let config_path = if cfg!(target_os = "macos") {
        dir.path()
            .join("Library")
            .join("Application Support")
            .join("tend")
            .join("config.toml")
    } else {
        config_home.join("tend").join("config.toml")
    };
    let config = std::fs::read_to_string(&config_path).unwrap_or_else(|e| {
        panic!(
            "read persisted dashboard config {}: {e}",
            config_path.display()
        )
    });
    let config_mode = std::fs::metadata(&config_path)
        .expect("dashboard config metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(config_mode, 0o600, "dashboard token config must be private");
    assert!(
        config.contains(&format!("token = \"{token}\"")),
        "persisted token differs from printed URL:\n{config}"
    );
}

#[test]
fn dashboard_health_endpoint_returns_ok() {
    let Some(dd) = spawn_dashboard(None) else {
        return;
    };
    let url = format!("http://127.0.0.1:{}/api/health", dd.port);
    assert_eq!(curl_status(&url, None), 200);
    let body = curl_body(&url, None);
    assert!(
        body.contains(r#""ok":true"#) && body.contains(r#""protocol":"#),
        "unexpected health body: {body}"
    );
    drop(dd.daemon);
}

#[test]
fn dashboard_token_gates_api() {
    let Some(dd) = spawn_dashboard(Some("e2e-token")) else {
        return;
    };
    let url = format!("http://127.0.0.1:{}/api/health", dd.port);

    // Without auth → 401.
    assert_eq!(curl_status(&url, None), 401);

    // With wrong token → 401.
    assert_eq!(curl_status(&url, Some("Authorization: Bearer wrong")), 401);

    // With correct token → 200.
    assert_eq!(
        curl_status(&url, Some("Authorization: Bearer e2e-token")),
        200
    );

    drop(dd.daemon);
}

#[test]
fn dashboard_static_index_is_public() {
    // The HTML/CSS/JS bundle bootstraps the token, so it must be
    // reachable without auth even when /api/* is gated.
    let Some(dd) = spawn_dashboard(Some("e2e-token")) else {
        return;
    };
    // `/` is Home's shell, and so is /workbench (the retired workbench's
    // address, whose old links the shell maps); /welcome is the landing for
    // visitors. All are public pages.
    let url = format!("http://127.0.0.1:{}/", dd.port);
    assert_eq!(curl_status(&url, None), 200);
    let body = curl_body(&url, None);
    assert!(
        body.contains("home.mjs"),
        "expected Home's shell; got: {body:.200}"
    );
    let workbench = format!("http://127.0.0.1:{}/workbench", dd.port);
    assert_eq!(curl_status(&workbench, None), 200);
    let body = curl_body(&workbench, None);
    assert!(
        body.contains("home.mjs") && !body.contains("main.js"),
        "expected Home's shell at /workbench; got: {body:.200}"
    );
    let welcome = format!("http://127.0.0.1:{}/welcome", dd.port);
    assert_eq!(curl_status(&welcome, None), 200);
    let body = curl_body(&welcome, None);
    assert!(
        body.contains("welcome.mjs"),
        "expected the welcome page; got: {body:.200}"
    );
    drop(dd.daemon);
}

#[test]
fn dashboard_panes_endpoint_is_well_formed_with_no_tmux() {
    let Some(dd) = spawn_dashboard(None) else {
        return;
    };
    let url = format!("http://127.0.0.1:{}/api/panes", dd.port);
    let body = curl_body(&url, None);
    assert!(body.contains(r#""panes":"#), "{body}");
    assert!(body.contains(r#""errors":"#), "{body}");
    assert!(body.contains(r#""fetched_at":"#), "{body}");
    drop(dd.daemon);
}

#[test]
fn rejects_unknown_hook_event() {
    let d = Daemon::spawn();

    let out = d
        .cli()
        .args(["hook", "claude", "--event", "does_not_exist"])
        .stdin(Stdio::piped())
        .output()
        .expect("spawn tend hook");
    assert!(!out.status.success(), "should fail on unknown event");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("unknown") || err.contains("does_not_exist"),
        "unexpected stderr:\n{err}"
    );
}

#[test]
fn fleet_dispatch_plan_uses_daemon_node_and_custom_workspace_without_creating_directories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("managed");
    let config = format!(
        r#"
[orchestration]
enabled = true
[orchestration.paths]
root = {:?}
[orchestration.workspaces.tend]
repo = "tend"
url = "git@example.invalid:tend.git"
pipeline = "solo"
"#,
        root.display().to_string()
    );
    let daemon = Daemon::spawn_with(Some(&config));
    let options = daemon
        .cli()
        .args(["work", "dispatch-options"])
        .output()
        .unwrap();
    assert!(
        options.status.success(),
        "{}",
        String::from_utf8_lossy(&options.stderr)
    );
    let options: serde_json::Value = serde_json::from_slice(&options.stdout).unwrap();
    assert_eq!(options["workspaces"]["tend"]["pipeline"], "solo");
    assert_eq!(options["paths"]["root"], root.display().to_string());
    let input = dir.path().join("request.json");
    std::fs::write(
        &input,
        serde_json::json!({
            "dispatch_id":"c0701b75-c5e1-4b25-bfa1-0ac024756402",
            "workspace":"tend","work":"verify","commit":"a".repeat(40),"body":"run tests"
        })
        .to_string(),
    )
    .unwrap();
    let output = daemon
        .cli()
        .args(["work", "dispatch", "--plan", "--from-json"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan["host"], "local");
    assert!(plan["node_id"].as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(plan["paths"]["root"], root.display().to_string());
    assert!(!root.exists());
}

/// A real daemon, Git worktree and tmux session; only the paid provider is a stub.
#[cfg(target_os = "linux")]
#[test]
#[allow(clippy::too_many_lines)] // One isolated lifecycle fixture, including retry/recovery assertions.
fn fleet_dispatch_launch_retry_and_status_use_one_attachable_tmux_work() {
    // RAII stops only this fixture's private tmux server, even after assertion failure.
    struct TmuxCleanup(PathBuf);
    impl Drop for TmuxCleanup {
        fn drop(&mut self) {
            let _ = Command::new(tend::tmux::tmux_binary())
                .args(["-L", "default", "kill-server"])
                .env("TMUX_TMPDIR", &self.0)
                .env_remove("TMUX")
                .output();
        }
    }
    assert!(Command::new(tend::tmux::tmux_binary())
        .arg("-V")
        .output()
        .unwrap()
        .status
        .success());
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let tools = dir.path().join("bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&tools).unwrap();
    let marker = dir.path().join("launches");
    let stub = tools.join("codex");
    tend::test_support::write_executable(
        &stub,
        format!(
            "#!/bin/sh\necho launched >> '{}'\nexec sleep 120\n",
            marker.display()
        ),
        0o755,
    );
    let env = [
        ("HOME", home.display().to_string()),
        (
            "XDG_DATA_HOME",
            dir.path().join("data").display().to_string(),
        ),
        (
            "XDG_CONFIG_HOME",
            dir.path().join("config").display().to_string(),
        ),
        ("PATH", format!("{}:/usr/bin:/bin", tools.display())),
        ("SHELL", "/bin/sh".to_string()),
    ];
    let origin = dir.path().join("origin");
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", origin.to_str().unwrap()]);
    git(&[
        "-C",
        origin.to_str().unwrap(),
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "fixture",
    ]);
    let head = git(&["-C", origin.to_str().unwrap(), "rev-parse", "HEAD"]);
    let actual_root = dir.path().join("managed");
    std::fs::create_dir(&actual_root).unwrap();
    let root = dir.path().join("managed-alias");
    std::os::unix::fs::symlink(&actual_root, &root).unwrap();
    let config = format!(
        r#"
[orchestration]
enabled = true
[orchestration.paths]
root = {:?}
[orchestration.workspaces.fleettest]
repo = "fixture"
url = {:?}
pipeline = "solo"
[agent.codex]
options = []
[pipeline.solo]
[[pipeline.solo.agent]]
alias = "impl"
program = "codex"
prompt = "Test provider"
"#,
        root.display().to_string(),
        origin.display().to_string()
    );
    let daemon = Daemon::spawn_with_env(Some(&config), &env);
    let _cleanup = TmuxCleanup(daemon.tmux_tmpdir.clone());
    let input = dir.path().join("request.json");
    let id = "c0701b75-c5e1-4b25-bfa1-0ac024756403";
    let mut request = serde_json::json!({"dispatch_id":id,"workspace":"fleettest","work":"verify","commit":head,"body":"Test dispatch"});
    let dispatch = |request: &serde_json::Value| {
        std::fs::write(&input, request.to_string()).unwrap();
        daemon
            .cli()
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .args(["work", "dispatch", "--from-json"])
            .arg(&input)
            .output()
            .unwrap()
    };
    let decode = |output: std::process::Output| -> serde_json::Value {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let first = decode(dispatch(&request));
    assert_eq!(first["state"], "launched", "{first}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap().lines().count(), 1);
    let sessions = Command::new(tend::tmux::tmux_binary())
        .args(["-L", "default", "list-sessions", "-F", "#{session_name}"])
        .env("TMUX_TMPDIR", &daemon.tmux_tmpdir)
        .env_remove("TMUX")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&sessions.stdout)
        .lines()
        .any(|s| s == "fleettest"));
    assert_eq!(decode(dispatch(&request)), first);
    let status = decode(
        daemon
            .cli()
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .args(["work", "dispatch-status", id])
            .output()
            .unwrap(),
    );
    // Lowercase input must resolve the canonical uppercase Work identity.
    assert!(
        status["result"]["result"]["aliases"]["impl"].is_object(),
        "{status}"
    );
    // Recover a lost acknowledgement without replaying the launch, then read
    // generation-aware completion from the daemon rather than pane idleness.
    let journal = dir
        .path()
        .join(format!("data/tend/dispatches/coordinator/{id}.json"));
    let mut unknown: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
    unknown["state"] = "unknown".into();
    std::fs::write(&journal, unknown.to_string()).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let client = tend::ipc::Client::new(daemon.socket.clone());
        let runs = client.pipeline_runs().await.unwrap();
        let run = runs
            .iter()
            .find(|r| r.identity.workspace_id == "fleettest")
            .unwrap();
        client
            .pipeline_done(&run.identity, "impl", run.generation)
            .await
            .unwrap();
    });
    let completed = decode(
        daemon
            .cli()
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .args(["work", "dispatch-status", id])
            .output()
            .unwrap(),
    );
    assert_eq!(completed["state"], "completed", "{completed}");
    let run = root.join(format!("runs/fleettest/verify/{id}"));
    assert_eq!(
        git(&["-C", run.to_str().unwrap(), "rev-parse", "HEAD"]),
        head
    );
    request["body"] = "different payload".into();
    assert!(!dispatch(&request).status.success());
    request["dispatch_id"] = "c0701b75-c5e1-4b25-bfa1-0ac024756404".into();
    request["work"] = "VERIFY".into();
    assert_eq!(decode(dispatch(&request))["state"], "failed");
    assert_eq!(std::fs::read_to_string(marker).unwrap().lines().count(), 1);
}

/// A tendd started the way this harness used to start it — its own
/// `--socket` and `--config`, but no `XDG_DATA_HOME` — must leave the
/// default data directory alone. On 2026-11-12 such daemons pruned the
/// operator's real `backups/` from 46 entries to 4.
///
/// `HOME` points at a fixture so "the default data directory" is a
/// throwaway one; `XDG_DATA_HOME` is removed so tendd falls back to it,
/// exactly as on a developer machine.
#[cfg(unix)]
#[test]
fn a_daemon_on_its_own_socket_and_config_leaves_the_default_data_dir_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let data = if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else {
        home.join(".local").join("share")
    };
    let backups = data.join("tend").join("backups");
    for index in 0..8 {
        std::fs::create_dir_all(backups.join(format!("local-install-{index:02}"))).unwrap();
    }
    let spool = data.join("tend").join(tend::hook_spool::SPOOL_FILENAME);
    let event = tend::AgentEvent::Started {
        id: tend::event::AgentId {
            kind: tend::AgentKind::ClaudeCode,
            session_id: "spooled-by-the-operator".into(),
            surface: None,
            pane: None,
            tmux_socket: None,
            cwd: None,
        },
        at: time::OffsetDateTime::now_utc(),
    };
    let entry =
        tend::hook_spool::SpoolEntry::new(&event, None, &tend::ipc::RuntimeError::Disconnected);
    tend::hook_spool::append(&spool, &entry).unwrap();

    let socket = dir.path().join("tend-e2e.sock");
    let config = dir.path().join("tend-e2e.toml");
    std::fs::write(
        &config,
        format!(
            "[state]\npath = \"{}\"\n[reconciler]\nenabled = false\n",
            dir.path().join("state.json").display()
        ),
    )
    .unwrap();
    let tmux_tmpdir = dir.path().join("tmux-tmp");
    std::fs::create_dir(&tmux_tmpdir).unwrap();
    let mut child = Command::new(bin("tendd"))
        .arg("--socket")
        .arg(&socket)
        .arg("--config")
        .arg(&config)
        .env("HOME", &home)
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("TEND_SOCKET")
        .env_remove("TEND_CONFIG")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env_remove("RMUX")
        .env_remove("RMUX_PANE")
        .env("TMUX_TMPDIR", &tmux_tmpdir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn tendd");
    wait_for_daemon(&mut child, &socket, None);
    // The spool drain runs before the socket appears; the storage sweep on
    // the GC task's first, immediate tick. Give both ample time.
    std::thread::sleep(Duration::from_secs(2));
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();

    let left = std::fs::read_dir(&backups).unwrap().count();
    assert_eq!(left, 8, "the default data dir's backups were pruned");
    let (spooled, _) = tend::hook_spool::read_all(&spool);
    assert_eq!(
        spooled.len(),
        1,
        "the default data dir's hook spool was drained"
    );
}

/// A native (`--host native`) launch waits for the agent like a tmux one:
/// ready once it answered its prompt, and a sign-in answer is
/// `did not start` with the kept session as a JSON field.
#[cfg(unix)]
#[test]
fn a_native_launch_waits_for_its_agent_and_says_when_it_did_not_start() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path().join("home");
    let sandbox = common::Sandbox::new(work.path());
    sandbox.agent(
        "claude",
        "#!/bin/sh\nfor last; do :; done\nprintf '> %s\\n' \"$last\"\ncase \"$last\" in\n  *login*) printf '  \\342\\216\\277  Not logged in \\302\\267 Please run /login\\n' ;;\n  *theme*) printf '\\033[2GChoose\\033[9Gthe\\033[13Gtext\\033[18Gstyle\\033[24Gthat\\033[29Glooks\\033[35Gbest\\n' ;;\n  *) printf '\\342\\227\\217 ok\\n' ;;\nesac\nprintf '\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\n\\342\\235\\257 \\n\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\342\\224\\200\\n  ? for shortcuts\\n'\nexec sleep 30\n",
    );
    let daemon = Daemon::spawn_sandboxed(sandbox);
    let start = |prompt: &str| {
        let out = daemon
            .cli()
            .args([
                "agent", "start", "--host", "native", "--agent", "claude", "--json",
            ])
            .args(["--cwd", cwd.to_str().unwrap(), "--prompt", prompt])
            .output()
            .expect("run tend agent start");
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "no JSON: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.success(), json)
    };
    let (ok, json) = start("say ok");
    assert!(ok, "{json}");
    assert_eq!(json["host"], "native");
    assert_eq!(json["input_readiness"]["state"], "ready", "{json}");
    let (ok, json) = start("please login");
    assert!(!ok, "{json}");
    let not_started = &json["not_started"];
    assert!(
        not_started["message"]
            .as_str()
            .unwrap_or_default()
            .starts_with("did not start: the account is not signed in"),
        "{json}"
    );
    assert!(
        not_started["session"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{json}"
    );
    assert!(not_started.get("pane").is_none(), "{json}");
    // Claude lays its first-run screen out with cursor moves, not spaces:
    // the screen is read as a terminal renders it.
    let (ok, json) = start("pick a theme");
    assert!(!ok, "{json}");
    assert!(
        json["not_started"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("first-run setup"),
        "{json}"
    );
    // The daemon's `agent_start` (the app's and Fleet's path) carries the
    // sentence, which names the kept session; the field is the CLI's and
    // the MCP tools'.
    let request = serde_json::json!({
        "protocol": 6,
        "kind": "agent_start",
        "request": {
            "agent": "claude",
            "placement": "native",
            "cwd": cwd,
            "prompt": "please login",
        },
    });
    let mut stream = std::os::unix::net::UnixStream::connect(&daemon.socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    writeln!(stream, "{request}").unwrap();
    let mut reply = String::new();
    std::io::BufReader::new(&stream)
        .read_line(&mut reply)
        .unwrap();
    let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
    let error = reply["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("did not start: the account is not signed in")
            && error.contains("native session pty:"),
        "{reply}"
    );
}
