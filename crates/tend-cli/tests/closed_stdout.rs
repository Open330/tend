//! `tend … | head`: a reader that leaves early is not a crash.

#![cfg(unix)]

use std::process::{Command, Stdio};

fn skill_list(stdout: Stdio) -> std::process::Output {
    let home = tempfile::tempdir().expect("tempdir");
    Command::new(env!("CARGO_BIN_EXE_tend"))
        .args(["--socket", "/nonexistent/tend.sock", "skill", "list"])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .output()
        .expect("run tend")
}

#[test]
fn a_reader_that_left_ends_the_command_without_a_panic() {
    // The command does print, so a closed reader is what differs below.
    let read = skill_list(Stdio::piped());
    assert!(read.status.success(), "{read:?}");
    assert!(!read.stdout.is_empty());

    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let left = skill_list(writer.into());
    let stderr = String::from_utf8_lossy(&left.stderr);
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(left.status.code(), Some(141));
}
