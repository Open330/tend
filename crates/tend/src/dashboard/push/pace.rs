//! How long the sender waits before its next read of the decision queue.
//!
//! The sender is the dashboard's one unattended queue reader: every read
//! asks every host for its queue twice (the alert read at [`QUEUE_LIMIT`]
//! and the badge's board read at Home's limit), so at a fixed [`TICK`] a
//! quiet day is 5,760 reads of each page per host whatever happens. (A
//! Fleet host's limit-100 device read is answered from the limit-500 one by
//! the manager's reuse only when that page holds the whole queue; snoozes
//! are evaluated once per operator, not once per device scope.)
//!
//! - **Base.** A read is taken [`TICK`] after the last one began, as before.
//! - **Idle back-off.** A read that saw exactly what the last one saw, with
//!   every host readable and complete, nothing sent and nothing owed (no
//!   alert pending, no badge unaccepted, no back-off running), is quiet;
//!   each quiet read in a row doubles the wait, up to [`IDLE_MAX`].
//! - **Reset.** Any other read (a change, a send, an unreadable or partial
//!   host, a registration change) goes back to [`TICK`] at once, and so
//!   does a change signal ([`Signals`]): the next read is then due at most
//!   [`TICK`] after the last began, never sooner, so the sender never reads
//!   more often than it did at a fixed [`TICK`].
//!
//! [`QUEUE_LIMIT`]: super::QUEUE_LIMIT
use super::tracker::{HostRead, Target};
use super::TICK;
use crate::fleet::{FleetHostState, FleetUpdate};
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::time::Duration;
use tokio::sync::{broadcast, watch};

/// The longest an idle sender waits between reads: a change with no signal
/// (a review filed, a remote host's review or waiting agent the relay did
/// not announce) is noticed within this.
pub(super) const IDLE_MAX: Duration = Duration::from_secs(60);

/// What a read saw that decides what the sender sends: the queue per host,
/// each device's badge, and the registrations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Observation {
    pub reads: Vec<HostRead>,
    pub badges: BTreeMap<String, (bool, usize)>,
    pub targets: Vec<Target>,
}

/// The sender's pace, as a pure state machine.
#[derive(Debug, Default)]
pub(super) struct Pace {
    /// Quiet reads in a row.
    quiet: u32,
    last: Option<Observation>,
}

impl Pace {
    /// The wait from the start of the last read to the next.
    pub(super) fn delay(&self) -> Duration {
        let mut delay = TICK;
        for _ in 0..self.quiet {
            if delay >= IDLE_MAX {
                break;
            }
            delay = delay.saturating_mul(2);
        }
        delay.min(IDLE_MAX)
    }

    /// Take a read: `Some` when it was settled (every host readable and
    /// complete, nothing sent, nothing owed), `None` otherwise.
    pub(super) fn observe(&mut self, seen: Option<Observation>) {
        match seen {
            Some(seen) if self.last.as_ref() == Some(&seen) => {
                self.quiet = self.quiet.saturating_add(1);
            }
            other => {
                self.quiet = 0;
                self.last = other;
            }
        }
    }

    /// A change signal: back to [`TICK`]. What was last seen is kept, so a
    /// signal that changed nothing the sender reads backs off again.
    pub(super) fn signal(&mut self) {
        self.quiet = 0;
    }
}

/// When the next read is due, from when the last one began (`last`) and
/// the read due before a signal (`due`): a signal brings it to at most
/// [`TICK`] after `last`, never earlier.
pub(super) fn due_after_signal<T>(due: T, last: T) -> T
where
    T: Ord + std::ops::Add<Duration, Output = T>,
{
    due.min(last + TICK)
}

/// The waiting agents of a Fleet host, as a digest: who waits, in which
/// state, and who is idle with a reply awaited (Your turn's
/// `agent_waiting`). A pane title or a working agent's progress changes
/// the host's snapshot but not this.
pub(super) fn attention_digest(agents: &[crate::state::Agent]) -> u64 {
    use crate::event::AgentState;
    let mut waiting: Vec<(&str, u8, bool)> = agents
        .iter()
        .filter_map(|agent| {
            let awaited = agent.awaiting_reply().is_some();
            let waits = matches!(
                agent.state,
                AgentState::WaitingInput | AgentState::WaitingChoice | AgentState::Error
            );
            (waits || awaited).then_some((agent.session_id.as_str(), agent.state as u8, awaited))
        })
        .collect();
    waiting.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    waiting.hash(&mut hasher);
    hasher.finish()
}

/// Whether a local agent transition may change Your turn: an agent starts
/// or stops waiting, errs, or goes idle (a reply it awaits).
pub(super) fn transition_matters(transition: &crate::state::Transition) -> bool {
    use crate::event::AgentState;
    let decides = |state: AgentState| {
        matches!(
            state,
            AgentState::WaitingInput
                | AgentState::WaitingChoice
                | AgentState::Error
                | AgentState::Idle
        )
    };
    decides(transition.from) || decides(transition.to)
}

/// What a Fleet host last looked like to the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct HostMark {
    pub state: FleetHostState,
    pub attention: Option<u64>,
}

/// Whether a Fleet update may change Your turn: a resync, a mailbox
/// change, a host's state flipping, or its waiting agents changing. A
/// content change that leaves them as they were (pane titles, a working
/// agent's progress) is not one. `attention` is the host's digest now
/// (`None` when it has no snapshot).
pub(super) fn fleet_update_matters(
    seen: &mut HashMap<String, HostMark>,
    update: &FleetUpdate,
    attention: Option<u64>,
) -> bool {
    let mark = HostMark {
        state: update.state,
        attention,
    };
    let moved = seen.insert(update.host.clone(), mark) != Some(mark);
    update.resync || update.mailbox_revision.is_some() || moved
}

/// The change signals the sender listens to. Each only resets the pace;
/// what the sender sends is still decided by its next read.
pub(super) struct Signals {
    transitions: Option<broadcast::Receiver<crate::state::Transition>>,
    mailbox: Option<watch::Receiver<u64>>,
    fleet: Option<(
        broadcast::Receiver<FleetUpdate>,
        std::sync::Arc<crate::fleet::FleetStore>,
    )>,
    hosts: HashMap<String, HostMark>,
}

impl Signals {
    pub(super) fn new(state: &crate::dashboard::server::AppState) -> Self {
        Self {
            transitions: Some(state.store.subscribe()),
            // A new receiver has seen the current revision already.
            mailbox: Some(state.collaboration.subscribe()),
            fleet: state
                .fleet
                .as_ref()
                .map(|fleet| (fleet.store.subscribe(), fleet.store.clone())),
            hosts: HashMap::new(),
        }
    }

    /// The next signal that may change Your turn. A source that lags
    /// counts as one; a closed source is dropped. Pends forever when every
    /// source is closed (the pace then runs on reads alone).
    pub(super) async fn next(&mut self) {
        let Self {
            transitions,
            mailbox,
            fleet,
            hosts,
        } = self;
        loop {
            // Each branch's future is dropped before its handler runs, so a
            // handler may clear the source it read.
            tokio::select! {
                transition = async {
                    match transitions.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => match transition {
                    Ok(transition) if transition_matters(&transition) => return,
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => return,
                    Err(broadcast::error::RecvError::Closed) => *transitions = None,
                },
                changed = async {
                    match mailbox.as_mut() {
                        Some(rx) => rx.changed().await,
                        None => std::future::pending().await,
                    }
                } => match changed {
                    Ok(()) => return,
                    Err(_) => *mailbox = None,
                },
                update = async {
                    match fleet.as_mut() {
                        Some((rx, _)) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => match update {
                    Ok(update) => {
                        let attention = match fleet.as_ref() {
                            Some((_, store)) => store
                                .host_snapshot(&update.host)
                                .await
                                .and_then(|host| host.remote)
                                .map(|remote| attention_digest(&remote.agents)),
                            None => None,
                        };
                        if fleet_update_matters(hosts, &update, attention) {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => return,
                    Err(broadcast::error::RecvError::Closed) => *fleet = None,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::push::tracker::Entry;

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn quiet_read() -> Observation {
        Observation {
            reads: vec![HostRead {
                host: "this host".into(),
                readable: true,
                complete: true,
                entries: Vec::new(),
                page: 0,
            }],
            badges: BTreeMap::from([("dev_1".into(), (false, 0))]),
            targets: vec![Target {
                device: "dev_1".into(),
                registration: "r".into(),
                generation: 1,
                content: false,
                operate: false,
            }],
        }
    }

    fn with_entry(id: &str) -> Observation {
        let mut seen = quiet_read();
        seen.reads[0].entries.push(Entry {
            kind: crate::dashboard::push::payload::Kind::Review,
            id: id.into(),
            text: String::new(),
            label: String::new(),
            since: 0,
        });
        seen.reads[0].page = 1;
        seen.badges.insert("dev_1".into(), (false, 1));
        seen
    }

    /// One simulated day of the sender: `world(at)` is what a read at `at`
    /// sees (`None`: not settled), `signals` the instants a change signal
    /// arrives. Returns every read's start.
    fn simulate(
        day: Duration,
        world: impl Fn(Duration) -> Option<Observation>,
        signals: &[Duration],
        paced: bool,
    ) -> Vec<Duration> {
        let mut pace = Pace::default();
        let mut reads = Vec::new();
        let mut signals = signals.iter().copied().peekable();
        let mut last = Duration::ZERO;
        let mut due = Duration::ZERO;
        while due < day {
            // Signals that arrive before the read due.
            while let Some(&at) = signals.peek() {
                if at >= due {
                    break;
                }
                signals.next();
                if paced {
                    // As the sender's loop: the next read is due a tick
                    // after the last began, or now if that has passed.
                    pace.signal();
                    due = due_after_signal(due, last).max(at);
                }
            }
            if due >= day {
                break;
            }
            reads.push(due);
            last = due;
            if paced {
                pace.observe(world(due));
                due = last + pace.delay();
            } else {
                due = last + TICK;
            }
        }
        reads
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    #[test]
    fn the_wait_doubles_on_quiet_reads_up_to_the_cap() {
        let mut pace = Pace::default();
        let mut waits = vec![pace.delay()];
        for _ in 0..5 {
            pace.observe(Some(quiet_read()));
            waits.push(pace.delay());
        }
        // The first read sets what is known; each same read after is quiet.
        assert_eq!(waits, [s(15), s(15), s(30), s(60), s(60), s(60)]);
    }

    #[test]
    fn a_change_an_unsettled_read_or_a_signal_goes_back_to_the_tick() {
        let mut pace = Pace::default();
        for _ in 0..4 {
            pace.observe(Some(quiet_read()));
        }
        assert_eq!(pace.delay(), IDLE_MAX);
        // A new item.
        pace.observe(Some(with_entry("rev_1")));
        assert_eq!(pace.delay(), TICK);
        pace.observe(Some(with_entry("rev_1")));
        pace.observe(Some(with_entry("rev_1")));
        assert_eq!(pace.delay(), s(60));
        // An unreadable host, a send or something owed: not settled.
        pace.observe(None);
        assert_eq!(pace.delay(), TICK);
        // And the read after it starts over, even when it matches the one
        // before the unsettled read.
        pace.observe(Some(with_entry("rev_1")));
        assert_eq!(pace.delay(), TICK);
        pace.observe(Some(with_entry("rev_1")));
        pace.observe(Some(with_entry("rev_1")));
        assert_eq!(pace.delay(), s(60));
        // A signal.
        pace.signal();
        assert_eq!(pace.delay(), TICK);
        // That changed nothing: back off again from there.
        pace.observe(Some(with_entry("rev_1")));
        assert_eq!(pace.delay(), s(30));
    }

    #[test]
    fn a_signal_brings_the_next_read_to_a_tick_after_the_last_never_sooner() {
        // Backed off: due at 60 after a read at 0; a signal at 5 brings it
        // to 15, not 5.
        assert_eq!(due_after_signal(s(60), s(0)), s(15));
        // Already due sooner: unchanged.
        assert_eq!(due_after_signal(s(10), s(0)), s(10));
    }

    /// Before: a fixed 15 s read, 5,760 a day (each one a limit-500 and a
    /// limit-100 queue read per host). After, on a quiet day: the first
    /// read and two ramp reads, then one a minute.
    #[test]
    fn a_quiet_day_reads_a_quarter_as_often() {
        let before = simulate(DAY, |_| Some(quiet_read()), &[], false);
        let after = simulate(DAY, |_| Some(quiet_read()), &[], true);
        assert_eq!(before.len(), 5_760);
        assert_eq!(after.len(), 1_442);
        // Never further apart than the cap.
        assert!(after
            .windows(2)
            .all(|w| w[1].checked_sub(w[0]).unwrap() <= IDLE_MAX));
    }

    /// The observed day: 3 new requests. Each arrives with a signal; the
    /// read after it comes within a tick, as it did before, and the pace
    /// backs off again once it is announced and settled.
    #[test]
    fn three_requests_a_day_are_each_read_within_a_tick() {
        let arrivals = [s(3_600), s(40_000), s(80_000)];
        let world = |at: Duration| {
            let n = arrivals.iter().filter(|&&a| a <= at).count();
            Some(if n == 0 {
                quiet_read()
            } else {
                with_entry(&format!("rev_{n}"))
            })
        };
        let before = simulate(DAY, world, &arrivals, false);
        let after = simulate(DAY, world, &arrivals, true);
        assert_eq!(before.len(), 5_760);
        assert!(after.len() <= 1_460, "{}", after.len());
        for arrival in arrivals {
            let first = after.iter().find(|&&at| at >= arrival).unwrap();
            assert!(
                first.checked_sub(arrival).unwrap() <= TICK,
                "{arrival:?} read at {first:?}"
            );
        }
        // Never more often than the fixed tick.
        assert!(after
            .windows(2)
            .all(|w| w[1].checked_sub(w[0]).unwrap() >= TICK));
    }

    /// Without a signal (a review filed on a remote host, say) a change is
    /// still read within the cap.
    #[test]
    fn an_unsignalled_change_is_read_within_the_cap() {
        let arrival = s(10_007);
        let world = |at: Duration| {
            Some(if at >= arrival {
                with_entry("rev_1")
            } else {
                quiet_read()
            })
        };
        let after = simulate(DAY, world, &[], true);
        let first = after.iter().find(|&&at| at >= arrival).unwrap();
        assert!(first.checked_sub(arrival).unwrap() <= IDLE_MAX);
        // And the read after it is a tick on (the change reset the pace).
        let next = after.iter().find(|&&at| at > *first).unwrap();
        assert_eq!(next.checked_sub(*first).unwrap(), TICK);
    }

    /// A host that cannot be read, or a send still owed, keeps the fixed
    /// tick: failures retry as before.
    #[test]
    fn an_unsettled_day_keeps_the_tick() {
        let after = simulate(DAY, |_| None, &[], true);
        assert_eq!(after.len(), 5_760);
    }

    fn agent(session: &str, state: crate::event::AgentState) -> crate::state::Agent {
        let at = "2026-12-20T00:00:00Z";
        let mut agent: crate::state::Agent = serde_json::from_value(serde_json::json!({
            "kind": "codex", "session_id": session, "pane": "%1", "state": "working",
            "state_entered_at": at, "started_at": at, "updated_at": at, "last_activity_at": at,
        }))
        .expect("an agent row");
        agent.state = state;
        agent
    }

    #[test]
    fn only_waiting_agents_move_a_hosts_attention() {
        use crate::event::AgentState;
        let working = vec![
            agent("a", AgentState::Working),
            agent("b", AgentState::WaitingInput),
        ];
        let mut retitled = working.clone();
        retitled[0].pane = Some("%2".into());
        assert_eq!(attention_digest(&working), attention_digest(&retitled));
        let mut asked = working.clone();
        asked[0].state = AgentState::WaitingChoice;
        assert_ne!(attention_digest(&working), attention_digest(&asked));
    }

    #[test]
    fn a_fleet_update_signals_only_what_may_change_your_turn() {
        let update = |mailbox: Option<u64>, state: FleetHostState| FleetUpdate {
            host: "gpu".into(),
            state,
            revision: None,
            resync: false,
            mailbox_revision: mailbox,
            content_revision: Some(1),
            device_digest: None,
        };
        let mut seen = HashMap::new();
        // First sight of a host.
        assert!(fleet_update_matters(
            &mut seen,
            &update(None, FleetHostState::Online),
            Some(1)
        ));
        // Pane titles moved, nobody new is waiting.
        assert!(!fleet_update_matters(
            &mut seen,
            &update(None, FleetHostState::Online),
            Some(1)
        ));
        // Someone started waiting.
        assert!(fleet_update_matters(
            &mut seen,
            &update(None, FleetHostState::Online),
            Some(2)
        ));
        // The host's mailbox changed.
        assert!(fleet_update_matters(
            &mut seen,
            &update(Some(9), FleetHostState::Online),
            Some(2)
        ));
        // The host went offline.
        assert!(fleet_update_matters(
            &mut seen,
            &update(None, FleetHostState::Offline),
            Some(2)
        ));
    }
}
