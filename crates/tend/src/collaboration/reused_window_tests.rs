//! A terminal server that restarts hands out the same window ids again, and
//! Tend mints the same names in them. What was meant for the old window must
//! not reach whoever is in the new one.
//!
//! Real tmux servers, each on its own private socket.

use super::sender_follow::{sender_whereabouts, SenderWhereabouts};
use super::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// One scratch tmux server at a time on a private socket.
struct Server {
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

fn tmux(socket: &Path, args: &[&str]) -> std::process::Output {
    Command::new(crate::tmux::tmux_binary())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .args(["-f", "/dev/null", "-S"])
        .arg(socket)
        .args(args)
        .output()
        .expect("run tmux")
}

impl Server {
    /// `None` where tmux is not installed.
    fn start() -> Option<Self> {
        Command::new(crate::tmux::tmux_binary())
            .arg("-V")
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let dir = tempfile::tempdir().expect("private socket directory");
        let server = Self {
            socket: dir.path().join("s"),
            _dir: dir,
        };
        server.boot();
        Some(server)
    }

    /// Start the server, then wait until its start second has passed:
    /// tmux tells when it started in whole seconds.
    fn boot(&self) {
        let created = tmux(
            &self.socket,
            &["new-session", "-d", "-s", "w", "sleep", "600"],
        );
        assert!(created.status.success(), "{created:?}");
        std::thread::sleep(Duration::from_millis(1100));
    }

    /// `kill-server` returns before the server has gone, and a session asked
    /// of one on its way out fails, so wait for the process to end.
    fn restart(&self) {
        std::thread::sleep(Duration::from_millis(1100));
        let shown = tmux(&self.socket, &["display-message", "-p", "#{pid}"]);
        let pid = String::from_utf8(shown.stdout).unwrap().trim().to_string();
        assert!(!pid.is_empty(), "the server did not name its process");
        assert!(tmux(&self.socket, &["kill-server"]).status.success());
        let running = || {
            let probe = Command::new("kill").args(["-0", &pid]).output();
            probe.expect("run kill").status.success()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while running() {
            assert!(std::time::Instant::now() < deadline, "server {pid} stayed");
            std::thread::sleep(Duration::from_millis(10));
        }
        self.boot();
    }

    fn panes(&self) -> Vec<PaneInfo> {
        let listed = tmux(
            &self.socket,
            &["list-panes", "-a", "-F", crate::tmux::PANE_FMT],
        );
        assert!(listed.status.success(), "{listed:?}");
        crate::tmux::parse_pane_lines_for_socket(
            &String::from_utf8(listed.stdout).unwrap(),
            Some("scratch"),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = tmux(&self.socket, &["kill-server"]);
    }
}

/// An agent in `pane` under the name Tend mints for it.
fn agent_in(pane: &PaneInfo, session: &str, alias: &str) -> Participant {
    serde_json::from_value(serde_json::json!({
        "agent_kind":"codex", "agent_session_id":session, "pane":pane.pane_id,
        "socket":"scratch", "alias":alias, "launch_purpose":"worker",
        "room":{"host":"tmux","socket":"scratch","window_id":pane.window_id},
        "state":"idle"
    }))
    .unwrap()
}

fn elsewhere(session: &str) -> Participant {
    serde_json::from_value(serde_json::json!({
        "agent_kind":"claude_code", "agent_session_id":session, "pane":"%90",
        "socket":"other", "alias":"claude", "launch_purpose":"worker",
        "room":{"host":"tmux","socket":"other","window_id":"@90"}, "state":"idle"
    }))
    .unwrap()
}

#[tokio::test]
async fn a_reply_does_not_go_to_a_new_window_that_reuses_the_senders_id() {
    let Some(server) = Server::start() else {
        return;
    };
    let before = server.panes();
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let sender = agent_in(&before[0], "asked", "codex");
    let request = store
        .create(
            sender,
            elsewhere("answers"),
            NewRequest {
                body: "review".into(),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();

    // The provider replaced the session (`/clear`): same window, followed.
    let cleared = agent_in(&before[0], "after-clear", "codex");
    assert_eq!(
        sender_whereabouts(&request, std::slice::from_ref(&cleared), &[], &before),
        SenderWhereabouts::Successor(Box::new(cleared))
    );

    server.restart();
    let after = server.panes();
    assert_eq!(after[0].window_id, before[0].window_id, "the id is reused");
    let stranger = agent_in(&after[0], "unrelated", "codex");
    assert_eq!(
        sender_whereabouts(&request, &[stranger], &[], &after),
        SenderWhereabouts::Gone
    );
    // The same session, resumed after the restart, is still the sender.
    let resumed = agent_in(&after[0], "asked", "codex");
    assert_eq!(
        sender_whereabouts(&request, &[resumed], &[], &after),
        SenderWhereabouts::Present
    );
}

#[tokio::test]
async fn an_undelivered_request_does_not_go_to_a_new_window_that_reuses_the_id() {
    let Some(server) = Server::start() else {
        return;
    };
    let before = server.panes();
    let store = CollaborationStore::in_memory(CollaborationOptions::default());
    let recipient = agent_in(&before[0], "asked", "codex");
    let request = store
        .create(
            elsewhere("asks"),
            recipient.clone(),
            NewRequest {
                body: "delete the old branch".into(),
                recipient_slot: Some(RecipientSlot::of(&recipient, &before, None, Some("codex"))),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap();

    let cleared = agent_in(&before[0], "after-clear", "codex");
    assert_eq!(
        successor_for(&request, std::slice::from_ref(&cleared), &[], &before),
        Some(cleared)
    );

    server.restart();
    let after = server.panes();
    assert_eq!(after[0].window_id, before[0].window_id, "the id is reused");
    let stranger = agent_in(&after[0], "unrelated", "codex");
    assert_eq!(successor_for(&request, &[stranger], &[], &after), None);
    let resumed = agent_in(&after[0], "asked", "codex");
    assert_eq!(
        successor_for(&request, std::slice::from_ref(&resumed), &[], &after),
        None,
        "the same endpoint is the recipient itself"
    );
}
