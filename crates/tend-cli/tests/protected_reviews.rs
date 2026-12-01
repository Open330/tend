//! End-to-end tendd waker coverage with a detached, private tmux server.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[test]
fn protected_reviews_follow_the_live_pane_and_wake_policy() {
    let cli = std::path::Path::new(env!("CARGO_BIN_EXE_tend"));
    let daemon = cli.with_file_name("tendd");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/protected_reviews.py");
    let status = std::process::Command::new("python3")
        .arg(fixture)
        .arg(cli)
        .arg(daemon)
        .status()
        .expect("run the private protected-review fixture");
    assert!(status.success(), "protected-review fixture failed");
}
