//! Whether one exact pane is there, told apart from a host that did not
//! answer.
//!
//! [`PaneBackend::list_panes`] is empty both when a host has no panes and when
//! it was too busy to list them. Read as "the pane is gone", a slow tmux made
//! Tend refuse a send to a pane that was running.

use super::PaneBackend;
use crate::tmux::PaneInfo;
use std::time::{Duration, Instant};

/// Between the look that got no answer and the second one.
const PAUSE: Duration = Duration::from_millis(200);
/// No second look once the first took this long: whoever asked is waiting
/// too, and must not give up while the operation still goes ahead.
const FIRST_LOOK_LIMIT: Duration = Duration::from_secs(2);

/// What a look for one pane found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneLookup {
    Present,
    /// Its server answered, and the pane is not there.
    Gone,
    /// Its server did not answer.
    Unread,
}

/// Look once for the pane `is_it` accepts. `pane_id` and `socket` say which
/// server has to have answered before its absence counts.
pub fn look(
    backend: &dyn PaneBackend,
    pane_id: &str,
    socket: &str,
    is_it: impl Fn(&PaneInfo) -> bool,
) -> PaneLookup {
    read(&backend.observe_panes(), pane_id, socket, is_it)
}

/// [`look`], and once more, for longer, when the server did not answer.
/// Only the listing is repeated, so call it before anything is typed.
/// Blocks for up to about four seconds.
pub fn look_again(
    backend: &dyn PaneBackend,
    pane_id: &str,
    socket: &str,
    is_it: impl Fn(&PaneInfo) -> bool,
) -> PaneLookup {
    let started = Instant::now();
    let first = look(backend, pane_id, socket, &is_it);
    if first != PaneLookup::Unread || started.elapsed() > FIRST_LOOK_LIMIT {
        return first;
    }
    std::thread::sleep(PAUSE);
    read(&backend.observe_panes_patiently(), pane_id, socket, is_it)
}

fn read(
    observed: &super::PaneObservation,
    pane_id: &str,
    socket: &str,
    is_it: impl Fn(&PaneInfo) -> bool,
) -> PaneLookup {
    if observed.panes.iter().any(is_it) {
        PaneLookup::Present
    } else if observed.may_hide(pane_id, Some(socket)) {
        PaneLookup::Unread
    } else {
        PaneLookup::Gone
    }
}

/// Refuse to type once `limit` has passed since the prompt was asked for.
/// Whoever asked gives up on its own clock and may send the prompt again, so
/// one typed late is typed twice. Call it last before typing.
pub fn still_awaited(asked: Instant, limit: Duration, pane_id: &str) -> Result<(), String> {
    if asked.elapsed() <= limit {
        return Ok(());
    }
    Err(format!(
        "checking pane {pane_id} took too long, which happens when the machine is overloaded. \
         Nothing was sent, so it is safe to try again"
    ))
}

/// The refusal for [`PaneLookup::Unread`]. `what` names the target.
#[must_use]
pub fn unread_message(what: &str) -> String {
    format!(
        "could not check {what}: its terminal server did not answer in time, which happens when \
         the machine is overloaded; it may still be there. Nothing was sent or changed, so it is \
         safe to try again"
    )
}

#[cfg(test)]
mod tests {
    use super::super::{HostKind, PaneObservation};
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;

    /// Answers the first look with the first scripted observation, and the
    /// patient one with the second.
    struct Scripted(Mutex<VecDeque<PaneObservation>>);

    impl Scripted {
        fn new(looks: Vec<PaneObservation>) -> Self {
            Self(Mutex::new(looks.into()))
        }
        fn left(&self) -> usize {
            self.0.lock().unwrap().len()
        }
        fn next(&self) -> PaneObservation {
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .expect("one look too many")
        }
    }

    impl PaneBackend for Scripted {
        fn kind(&self) -> HostKind {
            HostKind::Tmux
        }
        fn list_panes(&self) -> Vec<PaneInfo> {
            self.observe_panes().panes
        }
        fn observe_panes(&self) -> PaneObservation {
            assert_eq!(self.left(), 2, "a second look has to be the patient one");
            self.next()
        }
        fn observe_panes_patiently(&self) -> PaneObservation {
            self.next()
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
    }

    fn rows() -> Vec<PaneInfo> {
        crate::tmux::parse_pane_lines_for_socket(
            "%3\tmain\t0\t0\t/dev/pts/0\tclaude\tclaude session\n",
            Some("default"),
        )
    }

    fn silent(socket: &str, panes: Vec<PaneInfo>) -> PaneObservation {
        PaneObservation {
            unanswered: vec![socket.into()],
            ..PaneObservation::incomplete(panes)
        }
    }

    fn find(backend: &Scripted, pane: &str) -> PaneLookup {
        look_again(backend, pane, "default", |info| info.pane_id == pane)
    }

    #[test]
    fn a_pane_behind_a_slow_answer_is_found_on_the_second_look() {
        let backend = Scripted::new(vec![
            silent("default", Vec::new()),
            PaneObservation::complete(rows()),
        ]);
        assert_eq!(find(&backend, "%3"), PaneLookup::Present);
        assert_eq!(backend.left(), 0);
    }

    #[test]
    fn a_server_that_never_answers_leaves_the_pane_unread() {
        let backend = Scripted::new(vec![
            silent("default", Vec::new()),
            silent("default", Vec::new()),
        ]);
        assert_eq!(find(&backend, "%3"), PaneLookup::Unread);
    }

    #[test]
    fn an_answer_without_the_pane_is_gone_at_once() {
        let spare = || PaneObservation::complete(Vec::new());
        let backend = Scripted::new(vec![PaneObservation::complete(rows()), spare()]);
        assert_eq!(find(&backend, "%9"), PaneLookup::Gone);
        assert_eq!(backend.left(), 1, "no second look");
        // Another server's silence says nothing about this one.
        let backend = Scripted::new(vec![silent("other", rows()), spare()]);
        assert_eq!(find(&backend, "%9"), PaneLookup::Gone);
        assert_eq!(backend.left(), 1, "no second look");
    }

    #[test]
    fn a_partial_backend_and_an_unnamed_server_keep_their_old_meaning() {
        assert!(!PaneObservation::partial(Vec::new()).may_hide("%9", Some("default")));
        assert!(silent("other", rows()).may_hide("%9", None));
        assert!(!PaneObservation::complete(rows()).may_hide("%9", None));
        assert!(silent("default", Vec::new()).may_hide("%9", None));
        // Which server failed is not known: any of them may be the one.
        assert!(PaneObservation::incomplete(rows()).may_hide("%9", Some("default")));
    }

    #[test]
    fn sockets_of_one_name_in_two_directories_are_two_servers() {
        let elsewhere = silent("/custom/tmux-501/default", rows());
        assert!(!elsewhere.may_hide("%9", Some("/tmp/tmux-501/default")));
        assert!(elsewhere.may_hide("%9", Some("/custom/tmux-501/default")));
        // A short name does not say which of them it is.
        assert!(elsewhere.may_hide("%9", Some("default")));
    }

    #[test]
    fn a_prompt_checked_for_too_long_is_not_typed() {
        let limit = Duration::from_secs(5);
        assert!(still_awaited(Instant::now(), limit, "%3").is_ok());
        let Some(long_ago) = Instant::now().checked_sub(Duration::from_secs(6)) else {
            return;
        };
        let error = still_awaited(long_ago, limit, "%3").unwrap_err();
        assert!(error.contains("Nothing was sent"), "{error}");
    }
}
