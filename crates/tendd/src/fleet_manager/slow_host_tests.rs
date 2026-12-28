//! A prompt to a pane on this host while its tmux is slow to answer.

use super::*;
use crate::test_support::collaboration_pane;
use std::collections::HashMap;
use std::sync::Mutex;
use tend::backend::{BackendCaps, PaneBackend, PaneObservation};
use tend::tmux::PaneInfo;

/// When a tmux lists its pane; a look it does not answer ends as one that
/// ran out of time does.
#[derive(Clone, Copy, PartialEq)]
enum Answers {
    AtOnce,
    /// Only to a look that waits longer.
    Slowly,
    Never,
}

struct SlowBackend {
    answers: Answers,
    typed: Mutex<Vec<String>>,
}

fn listing(answered: bool) -> PaneObservation {
    if answered {
        PaneObservation::complete(vec![collaboration_pane("%1", "0")])
    } else {
        PaneObservation {
            unanswered: vec!["/tmp/tmux-1/default".into()],
            ..PaneObservation::incomplete(Vec::new())
        }
    }
}

impl PaneBackend for SlowBackend {
    fn kind(&self) -> HostKind {
        HostKind::Tmux
    }
    fn list_panes(&self) -> Vec<PaneInfo> {
        self.observe_panes().panes
    }
    fn observe_panes(&self) -> PaneObservation {
        listing(self.answers == Answers::AtOnce)
    }
    fn observe_panes_patiently(&self) -> PaneObservation {
        listing(self.answers != Answers::Never)
    }
    fn resolve_pane(&self, _: &str) -> Option<PaneInfo> {
        None
    }
    fn capture_pane(&self, _: &str) -> Option<String> {
        None
    }
    fn pane_pid_map(&self) -> HashMap<u32, String> {
        HashMap::new()
    }
    fn current_pane(&self) -> Option<String> {
        None
    }
    fn focus_pane(&self, _: &str) -> bool {
        false
    }
    fn send_text(&self, _: &str, text: &str) -> bool {
        self.typed.lock().unwrap().push(text.into());
        true
    }
    fn caps(&self) -> BackendCaps {
        BackendCaps::default()
    }
}

async fn send(answers: Answers, pane: &str) -> (Result<FleetCommandResult, String>, Vec<String>) {
    send_by(Duration::from_secs(20), answers, pane).await
}

/// `left` is how long the sender still waits.
async fn send_by(
    left: Duration,
    answers: Answers,
    pane: &str,
) -> (Result<FleetCommandResult, String>, Vec<String>) {
    let slow = Arc::new(SlowBackend {
        answers,
        typed: Mutex::default(),
    });
    let sent = local_send_prompt(
        &[slow.clone() as SharedBackend],
        &tend::Store::shared(),
        &tend::collaboration::CollaborationStore::in_memory(
            tend::collaboration::CollaborationOptions::default(),
        ),
        PaneKey::from_pane(HostKind::Tmux, &collaboration_pane(pane, "0")),
        "hello".into(),
        true,
        None,
        None,
        Instant::now() + left,
    )
    .await;
    let typed = slow.typed.lock().unwrap().clone();
    (sent, typed)
}

#[tokio::test]
async fn a_pane_missed_by_a_slow_listing_gets_its_prompt_once() {
    let (sent, typed) = send(Answers::Slowly, "%1").await;
    sent.expect("found on the second look");
    assert_eq!(typed, ["hello", "\r"]);
}

#[tokio::test]
async fn a_pane_that_could_not_be_checked_is_not_called_gone() {
    let (refused, typed) = send(Answers::Never, "%1").await;
    let error = refused.unwrap_err();
    assert!(error.contains("could not check pane %1"), "{error}");
    assert!(!error.contains("no longer exists"), "{error}");
    assert!(typed.is_empty(), "{typed:?}");
}

/// Its sender is about to be told that it timed out, and may send it again.
#[tokio::test]
async fn a_prompt_with_too_little_time_left_is_not_typed() {
    let (refused, typed) = send_by(Duration::from_secs(4), Answers::AtOnce, "%1").await;
    let error = refused.unwrap_err();
    assert!(error.contains("Nothing was sent"), "{error}");
    assert!(typed.is_empty(), "{typed:?}");
}

/// The time also runs out while the typing waits for a free thread.
#[test]
fn a_prompt_that_waits_too_long_for_a_thread_is_not_typed() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let slow = Arc::new(SlowBackend {
            answers: Answers::AtOnce,
            typed: Mutex::default(),
        });
        let mailbox = tend::collaboration::CollaborationStore::in_memory(
            tend::collaboration::CollaborationOptions::default(),
        );
        let guard = tend::prompt_delivery::lock_pane(&mailbox, "%1").await;
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1500)));
        let refused = tend::prompt_delivery::deliver_prompt_by(
            Some(Instant::now() + Duration::from_secs(1)),
            guard,
            &mailbox,
            &tend::Store::shared(),
            &[],
            slow.clone(),
            tend::prompt_delivery::PromptDelivery {
                pane: "%1",
                socket: None,
                text: "hello",
                submit: true,
                origin: None,
            },
        )
        .await;
        assert!(matches!(
            refused,
            Err(tend::prompt_delivery::DeliveryRefused::NotSent)
        ));
        assert!(slow.typed.lock().unwrap().is_empty());
    });
}

/// The list a target is looked up in keeps a pane its server did not list in
/// time, and drops one that its server answered without.
#[tokio::test]
async fn the_fleet_list_keeps_the_panes_of_a_silent_server() {
    let listed = async |answers, held: &[PaneInfo]| {
        let backend = Arc::new(SlowBackend {
            answers,
            typed: Mutex::default(),
        });
        collect_local_snapshot(
            &tend::Store::shared(),
            &[backend as SharedBackend],
            Arc::default(),
            held,
        )
        .await
        .panes
        .into_iter()
        .map(|pane| pane.pane_id)
        .collect::<Vec<_>>()
    };
    let (open, closed) = (collaboration_pane("%1", "0"), collaboration_pane("%2", "0"));
    let held = [open, closed];
    assert_eq!(listed(Answers::Never, &held).await, ["%1", "%2"]);
    assert_eq!(listed(Answers::AtOnce, &held).await, ["%1"]);
    assert!(listed(Answers::Never, &[]).await.is_empty());
}

#[tokio::test]
async fn a_pane_missing_from_an_answer_is_gone() {
    let (refused, typed) = send(Answers::AtOnce, "%2").await;
    assert!(refused.unwrap_err().contains("no longer exists"));
    assert!(typed.is_empty(), "{typed:?}");
}
