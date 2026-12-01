//! Uses only a disposable -L tmux server, private tendd and isolated HOME/XDG.
#![cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Scratch {
    root: tempfile::TempDir,
    label: String,
    socket: PathBuf,
    daemon: Option<Child>,
}
impl Scratch {
    fn command(&self, executable: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(executable);
        for key in [
            "RMUX",
            "RMUX_PANE",
            "TMUX",
            "TMUX_PANE",
            "TEND_SESSION_ID",
            "TEND_SESSION_BACKEND",
            "TEND_ASK",
            "TEND_ASK_ENTRY",
            "TEND_HOSTS",
            "CODEX_THREAD_ID",
        ] {
            command.env_remove(key);
        }
        let root = self.root.path();
        command
            .env("HOME", root)
            .env("SHELL", "/bin/sh")
            .env("TEND_HOST", "tmux")
            .env("TMUX_TMPDIR", root.join("tmux"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("TEND_CONFIG", root.join("config.toml"))
            .env("TEND_CLI", env!("CARGO_BIN_EXE_tend"))
            .env("TEND_SOCKET", root.join("daemon.sock"))
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("TEND_TMUX_SOCKET", &self.socket)
            .env("TEND_LAUNCH_ID", "inherited-id-must-be-replaced")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    root.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("RUST_LOG", "tend=warn");
        command.current_dir(root);
        command
    }
    fn tmux(&self, args: &[&str]) -> String {
        let out = self
            .command(tend::tmux::tmux_binary())
            .args(["-L", &self.label, "-f", "/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tmux failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    fn cli(&self, args: &[&str]) -> serde_json::Value {
        self.cli_with_stderr(args).0
    }
    fn cli_with_stderr(&self, args: &[&str]) -> (serde_json::Value, String) {
        let out = self
            .command(env!("CARGO_BIN_EXE_tend"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "CLI {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
        (value, String::from_utf8_lossy(&out.stderr).into_owned())
    }
    #[allow(clippy::unnecessary_debug_formatting)] // Path Debug emits quoted TOML strings for isolated temp paths.
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for directory in [
            "tmux",
            "config",
            "data",
            "state",
            "cache",
            "bin",
            "claude/sessions",
        ] {
            std::fs::create_dir_all(root.path().join(directory)).unwrap();
        }
        std::fs::write(root.path().join("config.toml"),format!("[reconciler]\nenabled = false\n[state]\npath = {:?}\n[history]\npath = {:?}\n[activity]\npath = {:?}\n",root.path().join("state/state.json"),root.path().join("state/prompts.ndjson"),root.path().join("state/activity.ndjson"))).unwrap();
        let mut fixture = Self {
            root,
            label: format!("tend-launch-{}", uuid::Uuid::new_v4()),
            socket: PathBuf::from("/dev/null"),
            daemon: None,
        };
        fixture.tmux(&["new-session", "-d", "-s", "seed"]);
        fixture.socket = PathBuf::from(fixture.tmux(&["display-message", "-p", "#{socket_path}"]));
        assert!(fixture.socket.is_absolute() && fixture.socket.starts_with(fixture.root.path()));
        fixture.tmux(&["set-option", "-g", "default-shell", "/bin/sh"]);
        fixture.tmux(&["set-option", "-g", "remain-on-exit", "on"]);
        let provider = fixture.root.path().join("bin/claude");
        tend::test_support::write_executable(
            &provider,
            r"#!/usr/bin/env python3
import json, os, subprocess, sys, time
session = sys.argv[sys.argv.index('--session-id')+1]
pid = os.getpid()
start = open('/proc/%s/stat' % pid).read().rsplit(')',1)[1].split()[19]
root = os.environ['CLAUDE_CONFIG_DIR']
# What the pane says about its Work at the provider's very first instruction.
if os.environ.get('TMUX_PANE'):
    seen = subprocess.run(['tmux','display-message','-p','-t',os.environ['TMUX_PANE'],'#{@tend_agent_workspace_id}/#{@tend_agent_work_id}'], capture_output=True, text=True).stdout.strip()
    os.makedirs('%s/marks' % root, exist_ok=True)
    with open('%s/marks/%s' % (root,session),'w') as f: f.write(seen)
with open('%s/sessions/%s.json' % (root,pid),'w') as f:
    json.dump({'pid':pid,'procStart':start,'sessionId':session},f)
if not os.environ.get('TEST_SKIP_HOOK'): subprocess.run([os.environ['TEST_TEND'],'hook','claude','--event','session_start'], input=json.dumps({'session_id':session,'cwd':os.getcwd()}), text=True, check=True)
# A result filed on the session at once, as an agent that never reads its marks.
if os.environ.get('TEST_INSTANT_RESULT'):
    out = subprocess.run([os.environ['TEST_TEND'],'review','request','--session',session,'--as','agent','--summary','instant','--json'], capture_output=True, text=True)
    with open('%s/marks/%s.result' % (root,session),'w') as f: f.write(out.stdout or out.stderr)
while True: time.sleep(1)
",
            0o755,
        );
        let daemon = PathBuf::from(env!("CARGO_BIN_EXE_tend")).with_file_name("tendd");
        let log = std::fs::File::create(fixture.root.path().join("daemon.log")).unwrap();
        fixture.daemon = Some(
            fixture
                .command(daemon)
                .stdout(Stdio::null())
                .stderr(log)
                .spawn()
                .expect("build tendd before the integration smoke"),
        );
        let until = Instant::now() + Duration::from_secs(5);
        while !fixture.root.path().join("daemon.sock").exists() {
            assert!(Instant::now() < until, "private daemon did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        // The private server passes this only to its own provider processes.
        fixture.tmux(&[
            "set-environment",
            "-g",
            "TEST_TEND",
            env!("CARGO_BIN_EXE_tend"),
        ]);
        fixture
    }
    fn await_identity(&self, session: &str, expected: &str) -> serde_json::Value {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let snapshot = self.cli(&["agents", "--json"]);
            if let Some(row) = snapshot
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["agent_session_id"] == session)
            {
                if row["launch_identity"]["status"] == expected {
                    return row.clone();
                }
            }
            if Instant::now() >= until {
                let panes = self.tmux(&["list-panes", "-a", "-F", "#{pane_id}"]);
                let captures = panes
                    .lines()
                    .map(|pane| self.tmux(&["capture-pane", "-p", "-t", pane]))
                    .collect::<Vec<_>>();
                panic!("no {expected} identity for {session}: {snapshot}; captures={captures:?}; daemon={}", std::fs::read_to_string(self.root.path().join("daemon.log")).unwrap_or_default());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
        let _ = self
            .command(tend::tmux::tmux_binary())
            .args(["-L", &self.label, "-f", "/dev/null", "kill-server"])
            .output();
    }
}

#[test]
#[allow(clippy::too_many_lines, clippy::unnecessary_debug_formatting)] // Three create paths and a malformed-reply smoke, with quoted Python paths.
fn scratch_tmux_launch_receipts_verify_all_create_shapes_without_consumers() {
    let scratch = Scratch::new();
    for placement in ["session", "window", "pane"] {
        let target = scratch.tmux(&["display-message", "-p", "-t", "seed:", "#{pane_id}"]);
        let mut args = vec![
            "agent",
            "start",
            "--host",
            "tmux",
            "--agent",
            "claude",
            "--placement",
            placement,
            "--cwd",
            scratch.root.path().to_str().unwrap(),
            "--json",
        ];
        if placement != "session" {
            args.extend(["--target", &target]);
        }
        let result = scratch.cli(&args);
        let launch = result["launch_id"].as_str().unwrap();
        assert_ne!(launch, "inherited-id-must-be-replaced");
        let archive = scratch
            .root
            .path()
            .join(format!("data/tend/spawns/{launch}.json"));
        let intent: serde_json::Value =
            serde_json::from_slice(&std::fs::read(archive).unwrap()).unwrap();
        let session = intent["expected_session"].as_str().unwrap();
        let row = scratch.await_identity(session, "verified");
        assert_eq!(row["launch_identity"]["launch_id"], launch);
        let pane = result["pane"].as_str().unwrap();
        assert_eq!(
            scratch.tmux(&["show-options", "-p", "-v", "-t", pane, "@tend_launch_id"]),
            launch
        );
        let pid = result["launch_receipt"]["process"]["pid"].as_u64().unwrap();
        let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
        assert!(environ
            .split(|b| *b == 0)
            .any(|entry| entry == format!("TEND_LAUNCH_ID={launch}").as_bytes()));
        let status = scratch.cli(&["status", "--json"]);
        assert!(!status.to_string().contains("launch_identity"));
    }
    // A malformed four-field response still represents one physical create, not a retry.
    let real = tend::tmux::tmux_binary().to_str().unwrap();
    let wrapper = scratch.root.path().join("bin/tmux");
    let count = scratch.root.path().join("creates");
    tend::test_support::write_executable(
        &wrapper,
        format!(
            r"#!/usr/bin/env python3
import os, subprocess, sys
real={real:?}
args=sys.argv[1:]
if any(a in ('new-window','new-session','split-window') for a in args):
    out=subprocess.run([real]+args, capture_output=True)
    with open({count:?},'a') as f: f.write('create\n')
    sys.stdout.buffer.write(out.stdout.split(b'\t')[0]+b'\n')
    sys.stderr.buffer.write(out.stderr)
    sys.exit(out.returncode)
os.execv(real,[real]+args)
",
            count = count.to_str().unwrap()
        ),
        0o755,
    );
    let result = scratch.cli(&[
        "agent",
        "start",
        "--host",
        "tmux",
        "--agent",
        "claude",
        "--placement",
        "session",
        "--cwd",
        scratch.root.path().to_str().unwrap(),
        "--json",
    ]);
    let launch = result["launch_id"].as_str().unwrap();
    let archive: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            scratch
                .root
                .path()
                .join(format!("data/tend/spawns/{launch}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    let row = scratch.await_identity(archive["expected_session"].as_str().unwrap(), "unknown");
    assert_eq!(row["launch_identity"]["reason"], "unsupported_receipt");
    assert_eq!(std::fs::read_to_string(count).unwrap().lines().count(), 1);
}

#[test]
fn post_create_archive_failure_preserves_marks_registration_and_success() {
    archive_failure_still_launches(true);
}

#[test]
fn inaccessible_archive_directory_still_launches() {
    archive_failure_still_launches(false);
}

#[allow(clippy::unnecessary_debug_formatting)] // Quoted Python paths in the private tmux shim.
fn archive_failure_still_launches(corrupt_after_create: bool) {
    let scratch = Scratch::new();
    // Synthetic registrations use a short socket name. Give the daemon's
    // existing canonical-path scope check an alias to this private socket.
    std::os::unix::fs::symlink(&scratch.socket, scratch.root.path().join(&scratch.label)).unwrap();
    // Disable hooks to prove the launcher itself registers the observed provider.
    scratch.tmux(&["set-environment", "-g", "TEST_SKIP_HOOK", "1"]);
    let archives = scratch.root.path().join("data/tend/spawns");
    if !corrupt_after_create {
        std::fs::create_dir_all(archives.parent().unwrap()).unwrap();
        // ENOTDIR is deterministic even when the test runner has root privileges.
        std::fs::write(&archives, "archive directory unavailable").unwrap();
    }
    let wrapper = scratch.root.path().join("bin/tmux");
    let real = tend::tmux::tmux_binary().to_str().unwrap();
    let count = scratch.root.path().join("creates");
    tend::test_support::write_executable(
        &wrapper,
        format!(
            r"#!/usr/bin/env python3
import os, pathlib, subprocess, sys
args=sys.argv[1:]
out=subprocess.run([{real:?}]+args, capture_output=True)
if any(a in ('new-window','new-session','split-window') for a in args):
    with open({count:?},'a') as f: f.write('create\n')
    if {corrupt}:
        for path in pathlib.Path({archives:?}).glob('*.json'): path.write_text('corrupt receipt archive')
# The stand-in is Python; report Claude only in discovery to exercise registration.
stdout=out.stdout
if 'list-panes' in args and '-F' in args:
    columns=args[args.index('-F')+1].split('\t')
    if '#{{pane_current_command}}' in columns:
        index=columns.index('#{{pane_current_command}}')
        rows=[]
        for line in stdout.splitlines():
            fields=line.split(b'\t')
            fields[index]=b'claude'
            rows.append(b'\t'.join(fields))
        stdout=b'\n'.join(rows)+b'\n'
sys.stdout.buffer.write(stdout)
sys.stderr.buffer.write(out.stderr)
sys.exit(out.returncode)
",
            count = count.to_str().unwrap(),
            archives = archives.to_str().unwrap(),
            corrupt = if corrupt_after_create {
                "True"
            } else {
                "False"
            }
        ),
        0o755,
    );
    let (result, stderr) = scratch.cli_with_stderr(&[
        "agent",
        "start",
        "--host",
        "tmux",
        "--agent",
        "claude",
        "--placement",
        "session",
        "--cwd",
        scratch.root.path().to_str().unwrap(),
        "--json",
    ]);
    assert!(
        stderr.contains(if corrupt_after_create {
            "warning: cannot archive launch receipt"
        } else {
            "warning: cannot prepare launch identity"
        }),
        "{stderr}"
    );
    let pane = result["pane"].as_str().unwrap();
    for (option, expected) in [
        ("@tend_launch_id", result["launch_id"].as_str().unwrap()),
        ("@tend_agent", "claude"),
        ("@tend_managed_agent", "1"),
    ] {
        assert_eq!(
            scratch.tmux(&["show-options", "-p", "-v", "-t", pane, option]),
            expected
        );
    }
    let rows = scratch.cli(&["agents", "--json"]);
    assert!(
        rows.as_array().unwrap().iter().any(|row| {
            row["pane"] == pane
                && row["agent_session_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("synthetic-"))
        }),
        "launcher did not register the pane: {rows}; stderr={stderr}"
    );
    assert_eq!(std::fs::read_to_string(count).unwrap().lines().count(), 1);
}

#[test]
fn new_task_returns_the_managed_execution_and_keeps_its_record_after_close() {
    let scratch = Scratch::new();
    let project = scratch.root.path().join("selected-project");
    std::fs::create_dir(&project).unwrap();
    let result = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        project.to_str().unwrap(),
        "--json",
        "--",
        "--flag-shaped prompt",
    ]);
    let identity = &result["identity"];
    let work = identity["work_id"].as_str().unwrap();
    let workspace = identity["workspace_id"].as_str().unwrap();
    assert_eq!(workspace, "selected-project");
    let execution = &result["execution"];
    assert_eq!(execution["work"], work);
    assert_eq!(execution["workspace"], workspace);
    assert_eq!(execution["created_work"], true);
    let window = execution["window"].as_str().unwrap();
    let pane = execution["pane"].as_str().unwrap();
    let binding = scratch.tmux(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{@tend_agent_work_id}",
    ]);
    assert_eq!(binding, work);
    let show_args = ["work", "show", work, "--workspace", workspace, "--json"];
    let live = scratch.cli(&show_args);
    assert_eq!(live["window"]["window"], window);
    assert_eq!(live["record"]["identity"], *identity);
    assert_eq!(live["record"]["plan"]["prompt"], "--flag-shaped prompt");
    assert_eq!(live["record"]["plan"]["cwd"], project.to_str().unwrap());

    scratch.tmux(&["kill-window", "-t", window]);
    let closed = scratch.cli(&show_args);
    assert!(closed["window"].is_null());
    assert_eq!(closed["record"]["identity"], *identity);
}

#[test]
#[allow(clippy::too_many_lines)] // one walk through busy, refused, isolated
fn a_second_task_in_a_busy_checkout_is_steered_to_its_own_worktree() {
    let scratch = Scratch::new();
    let project = scratch.root.path().join("busy-project");
    std::fs::create_dir(&project).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(project.join("a.txt"), "one\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "init"]);
    let head = git(&["rev-parse", "HEAD"]);
    let dir = project.to_str().unwrap();

    let first = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--json",
        "first task",
    ]);
    assert_eq!(first["checkout"]["mode"], "checkout");
    assert_eq!(first["checkout"]["branch"], "main");
    assert_eq!(first["checkout"]["base_commit"], head.as_str());
    // The start snapshot is pinned so the task's changes stay measurable.
    let work = first["identity"]["work_id"].as_str().unwrap();
    let workspace = first["identity"]["workspace_id"].as_str().unwrap();
    let pinned = git(&[
        "rev-parse",
        &format!("refs/tend/task/{workspace}/{work}/start"),
    ]);
    assert_eq!(
        pinned,
        first["checkout"]["start_snapshot"].as_str().unwrap()
    );

    let preview = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--dry-run",
        "--json",
        "second task",
    ]);
    assert_eq!(preview["recommend_worktree"], true);
    assert_eq!(preview["busy_with"][0]["work_id"], work);
    assert_eq!(preview["worktree"]["base"], "main");

    let refused = scratch
        .command(env!("CARGO_BIN_EXE_tend"))
        .args([
            "new",
            "--agent",
            "claude",
            "--cwd",
            dir,
            "--json",
            "second task",
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stdout).contains("working in this checkout"));

    // A CLI child in the first task's tracked pane must ask tendd to
    // provision the second checkout before any local WorkEdit.
    let second = scratch
        .command(env!("CARGO_BIN_EXE_tend"))
        .env("TMUX_PANE", first["pane"].as_str().unwrap())
        .args([
            "new",
            "--agent",
            "claude",
            "--cwd",
            dir,
            "--worktree",
            "--json",
            "second task",
        ])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&second.stdout),
        String::from_utf8_lossy(&second.stderr),
    );
    let second: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second["checkout"]["mode"], "worktree");
    assert_eq!(second["checkout"]["base"], "main");
    assert_eq!(second["checkout"]["base_commit"], head.as_str());
    let path = std::path::PathBuf::from(second["checkout"]["path"].as_str().unwrap());
    assert!(path.join("a.txt").exists());
    let branch = second["checkout"]["branch"].as_str().unwrap();
    assert!(branch.starts_with("task/task-second-task-"));
    // The source checkout keeps its branch and its working tree.
    assert_eq!(git(&["symbolic-ref", "--short", "HEAD"]), "main");
    let pane = second["pane"].as_str().unwrap();
    assert_eq!(
        std::fs::canonicalize(scratch.tmux(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{pane_current_path}"
        ]))
        .unwrap(),
        std::fs::canonicalize(&path).unwrap()
    );
}

/// The task's pane names its Work before the provider runs, and a result
/// the provider files on its bare session at once is the task's: accepting
/// it closes the task (no waiting for marks).
#[test]
fn a_task_agent_sees_its_work_at_once_and_its_instant_result_closes_the_task() {
    let scratch = Scratch::new();
    scratch.tmux(&["set-environment", "-g", "TEST_INSTANT_RESULT", "1"]);
    let project = scratch.root.path().join("instant-project");
    std::fs::create_dir(&project).unwrap();
    let result = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        project.to_str().unwrap(),
        "--json",
        "write a greeting",
    ]);
    let work = result["identity"]["work_id"].as_str().unwrap().to_owned();
    let workspace = result["identity"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let marks = scratch.root.path().join("claude/marks");
    let until = Instant::now() + Duration::from_secs(8);
    let (seen, filed) = loop {
        let entries: Vec<_> = std::fs::read_dir(&marks)
            .map(|dir| dir.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        let seen = entries.iter().find(|p| p.extension().is_none());
        let filed = entries
            .iter()
            .find(|p| p.extension().is_some_and(|e| e == "result"));
        if let (Some(seen), Some(filed)) = (seen, filed) {
            let filed = std::fs::read_to_string(filed).unwrap();
            if !filed.is_empty() {
                break (std::fs::read_to_string(seen).unwrap(), filed);
            }
        }
        assert!(
            Instant::now() < until,
            "the stand-in filed nothing; daemon={}",
            std::fs::read_to_string(scratch.root.path().join("daemon.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        seen,
        format!("{workspace}/{work}"),
        "marks before the provider ran"
    );
    let item: serde_json::Value =
        serde_json::from_str(&filed).unwrap_or_else(|e| panic!("{e}: {filed}"));
    assert_eq!(item["target"]["kind"], "work", "{item}");
    assert_eq!(item["target"]["workspace"], workspace.as_str());
    assert_eq!(item["target"]["work"], work.as_str());
    assert_eq!(item["bound_by_launch"]["work"]["work_id"], work.as_str());

    let id = item["id"].as_str().unwrap();
    let accepted = scratch.cli(&["review", "accept", id, "--json"]);
    assert_eq!(accepted["disposition"]["kind"], "accepted", "{accepted}");
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let show = scratch.cli(&["work", "show", &work, "--workspace", &workspace, "--json"]);
        if show["record"]["metadata"]["stage"] == "done" {
            break;
        }
        assert!(
            Instant::now() < until,
            "Accept did not close the task: {show}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The start's reply was lost (the app closed, the network dropped) and the
/// person starts the same task again: the agent that did start is returned,
/// and no second one is created.
#[test]
fn a_retry_after_a_lost_launch_reply_reuses_the_agent_and_never_launches_twice() {
    let scratch = Scratch::new();
    let project = scratch.root.path().join("lost-ack-project");
    std::fs::create_dir(&project).unwrap();
    let dir = project.to_str().unwrap();
    let first = scratch.cli(&[
        "new", "--agent", "claude", "--cwd", dir, "--json", "lost ack",
    ]);
    let work = first["identity"]["work_id"].as_str().unwrap();
    let pane = first["pane"].as_str().unwrap();
    let again = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--work-id",
        work,
        "--json",
        "lost ack",
    ]);
    assert_eq!(again["reused"], true, "{again}");
    assert_eq!(again["pane"], pane);
    assert!(
        again["execution"].is_null(),
        "nothing was launched: {again}"
    );
    let agents = scratch.tmux(&["list-panes", "-a", "-F", "#{@tend_agent_work_id}"]);
    assert_eq!(
        agents.lines().filter(|line| *line == work).count(),
        1,
        "{agents}"
    );
}

/// A start died after marking its pane and before running the provider:
/// the marked placeholder is not an agent. Starting the task again closes
/// it and starts a real one, rather than "reusing" a sleep.
#[test]
fn a_start_interrupted_before_its_provider_ran_is_started_again_not_reused() {
    let scratch = Scratch::new();
    let project = scratch.root.path().join("interrupted-project");
    std::fs::create_dir(&project).unwrap();
    let dir = project.to_str().unwrap();
    let first = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--json",
        "interrupted",
    ]);
    let work = first["identity"]["work_id"].as_str().unwrap().to_owned();
    let workspace = first["identity"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let window = first["execution"]["window"].as_str().unwrap().to_owned();
    let agent = first["pane"].as_str().unwrap().to_owned();
    // What the interrupted start left: a marked pane still on its placeholder.
    let placeholder = scratch.tmux(&[
        "split-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &window,
        "exec sleep 3600",
    ]);
    for (key, value) in [
        ("@tend_managed_agent", "1"),
        ("@tend_agent", "claude"),
        ("@tend_agent_workspace_id", workspace.as_str()),
        ("@tend_agent_work_id", work.as_str()),
        (
            "@tend_launch_pending",
            "ca58dbee-96bd-46e0-9090-fc1ede12e009",
        ),
    ] {
        scratch.tmux(&["set-option", "-p", "-t", &placeholder, key, value]);
    }
    scratch.tmux(&["kill-pane", "-t", &agent]);

    let again = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--work-id",
        &work,
        "--json",
        "interrupted",
    ]);
    assert_eq!(
        again["reused"], false,
        "a placeholder is not an agent: {again}"
    );
    let started = again["pane"].as_str().unwrap();
    assert_ne!(started, placeholder);
    let panes = scratch.tmux(&["list-panes", "-a", "-F", "#{pane_id}"]);
    assert!(
        !panes.lines().any(|id| id == placeholder),
        "placeholder closed: {panes}"
    );
    let pending = scratch.tmux(&[
        "display-message",
        "-p",
        "-t",
        started,
        "#{@tend_launch_pending}",
    ]);
    assert!(pending.is_empty(), "the new agent's pane is not pending");
}

/// A start ran its provider and then lost the step that records it (the
/// launcher stopped between the respawn and clearing the pending mark):
/// that provider is the task's agent. Starting the task again reuses it and
/// never starts a second one.
#[test]
fn a_start_interrupted_after_its_provider_ran_is_reused_not_doubled() {
    let scratch = Scratch::new();
    let project = scratch.root.path().join("half-recorded-project");
    std::fs::create_dir(&project).unwrap();
    let dir = project.to_str().unwrap();
    let first = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--json",
        "half recorded",
    ]);
    let work = first["identity"]["work_id"].as_str().unwrap().to_owned();
    let agent = first["pane"].as_str().unwrap().to_owned();
    // The provider runs its own launch's line; only the pending mark is left.
    let launch = scratch.tmux(&["display-message", "-p", "-t", &agent, "#{@tend_launch_id}"]);
    assert!(!launch.is_empty());
    scratch.tmux(&[
        "set-option",
        "-p",
        "-t",
        &agent,
        "@tend_launch_pending",
        &launch,
    ]);
    let again = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--work-id",
        &work,
        "--json",
        "half recorded",
    ]);
    assert_eq!(again["reused"], true, "{again}");
    assert_eq!(again["pane"], agent.as_str());
    let agents = scratch.tmux(&["list-panes", "-a", "-F", "#{@tend_agent_work_id}"]);
    assert_eq!(
        agents.lines().filter(|line| *line == work).count(),
        1,
        "{agents}"
    );
    let pending = scratch.tmux(&[
        "display-message",
        "-p",
        "-t",
        &agent,
        "#{@tend_launch_pending}",
    ]);
    assert!(pending.is_empty(), "recorded as the agent now");
}

/// A pending pane tend cannot prove anything about (a live process that is
/// neither its placeholder nor its launch's line) is left exactly as it is,
/// and starting the task again starts no second agent; a pending pane whose
/// process exited runs nothing, so the task starts again beside it.
#[test]
fn an_unverifiable_pending_pane_is_kept_and_a_dead_one_is_left_alone() {
    let scratch = Scratch::new();
    let project = scratch.root.path().join("unverifiable-project");
    std::fs::create_dir(&project).unwrap();
    let dir = project.to_str().unwrap();
    let first = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--json",
        "unverifiable",
    ]);
    let work = first["identity"]["work_id"].as_str().unwrap().to_owned();
    let workspace = first["identity"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let window = first["execution"]["window"].as_str().unwrap().to_owned();
    let agent = first["pane"].as_str().unwrap().to_owned();
    let pending_pane = |command: &str| {
        let pane = scratch.tmux(&[
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &window,
            command,
        ]);
        for (key, value) in [
            ("@tend_managed_agent", "1"),
            ("@tend_agent", "claude"),
            ("@tend_agent_workspace_id", workspace.as_str()),
            ("@tend_agent_work_id", work.as_str()),
            (
                "@tend_launch_pending",
                "ca58dbee-96bd-46e0-9090-fc1ede12e009",
            ),
        ] {
            scratch.tmux(&["set-option", "-p", "-t", &pane, key, value]);
        }
        pane
    };
    let unknown = pending_pane("exec sleep 3599");
    // Exited at once (the fixture keeps exited panes): it runs nothing.
    let dead = pending_pane("exit 0");
    scratch.tmux(&["kill-pane", "-t", &agent]);
    let out = scratch
        .command(env!("CARGO_BIN_EXE_tend"))
        .args([
            "new",
            "--agent",
            "claude",
            "--cwd",
            dir,
            "--work-id",
            &work,
            "--json",
            "unverifiable",
        ])
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(text.contains(&unknown), "names the pane to look at: {text}");
    let agents = scratch.tmux(&[
        "list-panes",
        "-a",
        "-F",
        "#{pane_id}\t#{@tend_agent_work_id}",
    ]);
    // Only the two left behind carry the Work: both kept, nothing started.
    let mut ours: Vec<_> = agents
        .lines()
        .filter(|line| line.ends_with(&work))
        .map(|line| line.split('\t').next().unwrap_or_default().to_owned())
        .collect();
    ours.sort();
    let mut expected = vec![unknown.clone(), dead.clone()];
    expected.sort();
    assert_eq!(ours, expected, "kept, and nothing started: {agents}");

    // With the unverifiable pane gone, only the exited one is left.
    scratch.tmux(&["kill-pane", "-t", &unknown]);
    let again = scratch.cli(&[
        "new",
        "--agent",
        "claude",
        "--cwd",
        dir,
        "--work-id",
        &work,
        "--json",
        "unverifiable",
    ]);
    assert_eq!(again["reused"], false, "{again}");
    assert_ne!(again["pane"].as_str().unwrap(), dead);
    let panes = scratch.tmux(&["list-panes", "-a", "-F", "#{pane_id}"]);
    assert!(panes.lines().any(|id| id == dead), "left as it is: {panes}");
}
