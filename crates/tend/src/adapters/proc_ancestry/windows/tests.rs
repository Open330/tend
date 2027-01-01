use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::*;

const SHELL: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const TEND: &str = r"C:\Users\me\.cargo\bin\tend.exe";
const EXPLORER: &str = r"C:\Windows\explorer.exe";
const DAEMON: &str = r"C:\Users\me\.cargo\bin\rmux-daemon.exe";
const DAEMON_LINE: &str = r"rmux-daemon.exe --__internal-daemon \\.\pipe\rmux-x";
const CLAUDE: &str = r"C:\Users\me\.local\bin\claude.exe";

/// `pid, parent, born, image, command line`; a parent with no row has exited.
type Row = (u32, u32, u64, &'static str, &'static str);

fn answer(rows: &[Row], unreadable: &[u32]) -> Option<Caller> {
    let table: HashMap<u32, Row> = rows.iter().map(|row| (row.0, *row)).collect();
    let places = Places {
        system_root: r"C:\Windows".into(),
        program_files: r"C:\Program Files".into(),
    };
    let born = table[&50].2;
    walk(50, born, &places, |pid| {
        if unreadable.contains(&pid) {
            return Found::Unreadable;
        }
        table
            .get(&pid)
            .map_or(Found::Gone, |&(_, parent, born, image, cmdline)| {
                Found::Running(Process {
                    parent,
                    born,
                    image: image.into(),
                    cmdline: (!cmdline.is_empty()).then(|| cmdline.into()),
                })
            })
    })
}

#[test]
fn a_person_is_one_whose_chain_reaches_the_desktop_or_an_rmux_server() {
    // Explorer's own starter has always exited.
    let desktop = [
        (50, 40, 50, TEND, "tend review decline x"),
        (40, 30, 40, SHELL, "pwsh -NoLogo"),
        (30, 9, 30, EXPLORER, r"C:\Windows\Explorer.EXE"),
    ];
    assert_eq!(answer(&desktop, &[]), Some(Caller::Person));

    let terminal = [
        (50, 40, 50, TEND, "tend"),
        (40, 30, 40, SHELL, "pwsh"),
        (
            30,
            20,
            30,
            r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.22_x64__8wekyb3d8bbwe\WindowsTerminal.exe",
            "WindowsTerminal.exe",
        ),
    ];
    assert_eq!(answer(&terminal, &[20]), Some(Caller::Person));

    let pane = [
        (50, 40, 50, TEND, "tend"),
        (40, 30, 40, SHELL, "pwsh"),
        (30, 9, 30, DAEMON, DAEMON_LINE),
    ];
    assert_eq!(answer(&pane, &[]), Some(Caller::Person));
}

#[test]
fn an_agent_anywhere_above_is_refused() {
    let claude = [
        (50, 40, 50, TEND, "tend review decline x"),
        (
            40,
            35,
            40,
            r"C:\Program Files\Git\bin\bash.exe",
            "bash -c tend",
        ),
        (35, 30, 35, CLAUDE, "claude --resume a"),
        (30, 9, 30, DAEMON, DAEMON_LINE),
    ];
    assert_eq!(answer(&claude, &[]), Some(Caller::Agent));

    for line in [
        r"node C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js",
        r#"pwsh -Command "& 'C:\Tools\codex.cmd' exec x""#,
        r"node C:\n\node_modules\@openai\codex\bin\codex.js",
    ] {
        let launcher = [
            (50, 40, 50, TEND, "tend"),
            (40, 30, 40, SHELL, line),
            (30, 9, 30, EXPLORER, "explorer.exe"),
        ];
        assert_eq!(answer(&launcher, &[]), Some(Caller::Agent), "{line}");
    }

    // A copy of a shell named like the rmux server does not end the walk
    // while an agent holds it.
    let disguised = [
        (50, 40, 50, TEND, "tend"),
        (40, 30, 40, r"C:\Temp\rmux-daemon.exe", DAEMON_LINE),
        (30, 9, 30, CLAUDE, "claude"),
    ];
    assert_eq!(answer(&disguised, &[]), Some(Caller::Agent));

    // The connecting program itself, by its image.
    let itself = [(50, 40, 50, CLAUDE, "claude")];
    assert_eq!(answer(&itself, &[]), Some(Caller::Agent));
}

#[test]
fn a_chain_that_cannot_be_followed_is_never_the_person() {
    // An intermediate parent exited: `cmd /c start tend …`, `… &`.
    let orphan = [(50, 40, 50, TEND, "tend"), (40, 33, 40, SHELL, "pwsh")];
    assert_eq!(answer(&orphan, &[]), None);
    assert_eq!(answer(&orphan[..1], &[]), None);

    // Its pid now belongs to a younger process under the desktop.
    let reused = [
        (50, 40, 50, TEND, "tend"),
        (40, 30, 90, SHELL, "pwsh"),
        (30, 9, 30, EXPLORER, "explorer.exe"),
    ];
    assert_eq!(answer(&reused, &[]), None);

    // Elevated, another user's, or a service.
    let chain = [(50, 40, 50, TEND, "tend"), (40, 30, 40, SHELL, "pwsh")];
    assert_eq!(answer(&chain, &[40]), None);
    assert_eq!(answer(&chain, &[30]), None);
    let no_line = [
        (50, 40, 50, TEND, "tend"),
        (40, 30, 40, r"C:\n\node.exe", ""),
        (30, 9, 30, EXPLORER, "explorer.exe"),
    ];
    assert_eq!(answer(&no_line, &[]), None);

    // WMI and Task Scheduler start under a service host.
    let wmi = [
        (50, 40, 50, TEND, "tend"),
        (
            40,
            30,
            40,
            r"C:\Windows\System32\wbem\WmiPrvSE.exe",
            "WmiPrvSE.exe",
        ),
    ];
    assert_eq!(answer(&wmi, &[30]), None);

    // Neither a file named explorer.exe elsewhere nor an rmux client is a
    // place to start from.
    for (image, line) in [
        (r"C:\Temp\explorer.exe", "explorer.exe"),
        (r"C:\Temp\WindowsTerminal.exe", "WindowsTerminal.exe"),
        (r"C:\Users\me\.cargo\bin\rmux.exe", "rmux run-shell x"),
    ] {
        let fake = [(50, 40, 50, TEND, "tend"), (40, 9, 40, image, line)];
        assert_eq!(answer(&fake, &[]), None, "{image}");
    }

    let looped = [(50, 40, 50, TEND, "tend"), (40, 50, 40, SHELL, "pwsh")];
    assert_eq!(answer(&looped, &[]), None);
}

#[test]
fn an_ssh_session_is_never_the_person() {
    let ssh = [
        (50, 40, 50, TEND, "tend"),
        (40, 30, 40, SHELL, "pwsh"),
        (
            30,
            20,
            30,
            r"C:\Windows\System32\OpenSSH\sshd.exe",
            "sshd.exe",
        ),
    ];
    assert_eq!(answer(&ssh, &[20]), Some(Caller::SshNoTerminal));
    assert_eq!(answer(&ssh, &[]), Some(Caller::SshNoTerminal));
}

// --- real processes ----------------------------------------------------------

#[test]
fn this_process_has_a_birth_and_a_parent_older_than_it() {
    let me = std::process::id();
    let birth = born(me).unwrap();
    let parent = parent_pid(me).expect("cargo or the test runner");
    assert!(born(parent).unwrap() <= birth);
    // The recorded birth must match.
    assert_eq!(caller(me, birth + 1), None);
}

/// A copy of `cmd.exe` under an agent's name, running a command that waits:
/// what it starts is an agent's, wherever this test runs.
#[test]
fn a_command_under_a_process_named_like_an_agent_is_the_agents() {
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("claude.exe");
    let system = std::env::var("SystemRoot").unwrap();
    std::fs::copy(format!(r"{system}\System32\cmd.exe"), &fake).unwrap();
    let mut agent = Command::new(&fake)
        .args(["/d", "/c", "ping -n 30 127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let child = wait_for_child(agent.id(), "ping");
    let answer = caller(child, born(child).unwrap());
    let above = parent_pid(child);
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &agent.id().to_string()])
        .stdout(Stdio::null())
        .status();
    let _ = agent.wait();
    assert_eq!(above, Some(agent.id()));
    assert_eq!(answer, Some(Caller::Agent));
}

/// `cmd /c start /b …` leaves a process whose parent has exited, which Windows
/// does not hand to anyone else.
#[test]
fn an_orphan_is_never_the_person() {
    let mut shell = Command::new("cmd")
        .args(["/d", "/c", "start /b ping -n 15 127.0.0.1 >nul"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let starter = shell.id();
    let orphan = wait_for_child(starter, "ping");
    // `cmd /c` does not wait for `start /b`; drop the handle too, so the pid
    // is free.
    shell.wait().unwrap();
    drop(shell);
    let birth = born(orphan).unwrap();
    let answer = caller(orphan, birth);
    let above = parent_pid(orphan);
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &orphan.to_string()])
        .stdout(Stdio::null())
        .status();
    assert_eq!(above, None);
    assert_eq!(answer, None);
}

fn wait_for_child(parent: u32, name: &str) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let table = crate::process_snapshot::read_current_process_table();
        if let Some(child) = table.children(parent).iter().copied().find(|child| {
            table
                .comm(*child)
                .is_some_and(|comm| comm.to_lowercase().contains(name))
        }) {
            return child;
        }
        assert!(Instant::now() < deadline, "no {name} under {parent}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
