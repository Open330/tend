//! The chat journal: what a chat client would otherwise miss between two
//! Fleet snapshots. A snapshot shows each agent's latest answer and open
//! question only, so an answer overwritten by the next one, a new agent's
//! first answer or a question asked and answered while the app slept never
//! reach it. Once a device has opted in (`GET /api/device/fleet?chat_since=`),
//! every host change is looked at here, under the hosts write lock, and an
//! agent whose answer or question is new (or changed) is recorded once, as
//! the agent was then. Clearing a question, a state change or a moving clock
//! records nothing. A question is the one an answer ended with
//! (`awaiting_reply`) or, while the agent waits on input or a choice, its
//! notification.
//!
//! The journal is in memory and bounded ([`MAX_EVENTS`], [`MAX_BYTES`]);
//! it is kept while no client listens. A cursor names a random per-process
//! epoch and the last sequence number its holder has: a cursor from another
//! process (a restart), a malformed one, one ahead of the journal or one
//! whose following events were dropped (expired, or too big to keep) is
//! answered with `gap` and the current cursor. Only the last case (same
//! epoch) also gets what is still kept. The device route never hands this
//! cursor out as is: it seals it per device
//! (`dashboard::devices::operate::chat_cursor`).
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use time::OffsetDateTime;
use uuid::Uuid;

use super::FleetHostSnapshot;
use crate::event::{AgentKind, AgentState};
use crate::process_tree::WorkloadSummary;
use crate::state::Agent;

/// Most events kept.
pub(super) const MAX_EVENTS: usize = 256;
/// Most text (answers, questions, prompts) kept across events, in bytes.
/// One event bigger than this is not kept at all.
pub(super) const MAX_BYTES: usize = 8 << 20;
/// Most agents remembered; the least recently seen beyond it are forgotten.
const MAX_SEEN: usize = 4096;
/// Longest cursor looked at.
const MAX_CURSOR: usize = 128;

/// One recorded agent: the host it is on and the agent at that moment.
/// The host's trust facts are kept as they were when recorded, so a reader
/// filters the event as that host was then, not as a later snapshot says
/// (a host that dropped its public-view capability, or a new host under
/// the local alias, never widens what an old event shows).
#[derive(Debug, Clone)]
pub struct ChatEvent {
    pub seq: u64,
    pub host: String,
    /// The host was the controller node itself ([`FleetHostSnapshot::local`]).
    pub local: bool,
    /// The host classified its own agents for a public view
    /// ([`super::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY`]): the agent's
    /// `public_omit` is that host's own list.
    pub public_view: bool,
    /// The agent as recorded, `public_omit` included.
    pub agent: Agent,
}

/// A journal read: the cursor to send next time, the events after the one
/// given, and whether some were missed (the client reconciles from the
/// snapshot read with it).
#[derive(Debug, Clone)]
pub struct ChatRead {
    pub cursor: String,
    pub events: Vec<ChatEvent>,
    pub gap: bool,
}

/// A piece of text an agent said, as compared: its stamp and a hash of it.
/// Always hashed: a text rewritten under the same stamp and length is new.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Said {
    at: Option<OffsetDateTime>,
    hash: u64,
}

impl Said {
    fn of(text: Option<&str>, at: Option<OffsetDateTime>) -> Option<Self> {
        let text = text.filter(|text| !text.trim().is_empty())?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        Some(Self {
            at,
            hash: hasher.finish(),
        })
    }
}

/// What an agent said last, each kept until replaced: a cleared one seen
/// again under the same stamp is not new.
#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    response: Option<Said>,
    /// The question its last answer ended with (`awaiting_reply`).
    question: Option<Said>,
    /// What it waits on while `WaitingInput`/`WaitingChoice`: its
    /// notification, stamped when it entered that state.
    waiting: Option<Said>,
    touched: u64,
}

type AgentKey = (String, AgentKind, String);

pub(super) struct ChatJournal {
    epoch: String,
    enabled: bool,
    /// When the journal was enabled: a host first seen later records what
    /// its agents said after this, not before (no flood of old answers
    /// from a host connecting after a restart).
    enabled_at: OffsetDateTime,
    /// Last sequence number given out.
    head: u64,
    /// Last sequence number not kept (expired, or too big): a cursor
    /// before it has a gap.
    dropped: u64,
    events: VecDeque<(ChatEvent, usize)>,
    bytes: usize,
    seen: HashMap<AgentKey, Seen>,
    /// Hosts looked at since the journal was enabled.
    hosts: HashSet<String>,
    tick: u64,
}

impl ChatJournal {
    pub(super) fn new() -> Self {
        Self {
            epoch: Uuid::new_v4().simple().to_string(),
            enabled: false,
            enabled_at: OffsetDateTime::UNIX_EPOCH,
            head: 0,
            dropped: 0,
            events: VecDeque::new(),
            bytes: 0,
            seen: HashMap::new(),
            hosts: HashSet::new(),
            tick: 0,
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    /// First opt-in: what every agent says now is the baseline.
    pub(super) fn enable(&mut self, hosts: &BTreeMap<String, FleetHostSnapshot>) {
        if self.enabled {
            return;
        }
        self.enabled = true;
        self.enabled_at = OffsetDateTime::now_utc();
        for (alias, host) in hosts {
            self.hosts.insert(alias.clone());
            self.look(alias, host, false, None);
        }
    }

    /// A host after a change: record each agent whose answer or question is
    /// new or changed. On a host's first look after the opt-in, only what
    /// was said after the opt-in is new.
    pub(super) fn observe(&mut self, alias: &str, host: &FleetHostSnapshot) {
        if !self.enabled {
            return;
        }
        let first = self.hosts.insert(alias.to_owned());
        self.look(alias, host, true, first.then_some(self.enabled_at));
    }

    /// Compare each agent with what it said before, and record it when
    /// `record` and something is new (said after `after`, when given).
    fn look(
        &mut self,
        alias: &str,
        host: &FleetHostSnapshot,
        record: bool,
        after: Option<OffsetDateTime>,
    ) {
        let Some(remote) = host.remote.as_ref() else {
            return;
        };
        for agent in &remote.agents {
            self.tick += 1;
            let key = (alias.to_owned(), agent.kind, agent.session_id.clone());
            let prev = self.seen.get(&key).copied().unwrap_or_default();
            let awaiting = agent.awaiting_reply.as_ref();
            let waits = matches!(
                agent.state,
                AgentState::WaitingInput | AgentState::WaitingChoice
            );
            let now = [
                Said::of(agent.last_response.as_deref(), agent.last_response_at),
                Said::of(
                    awaiting.map(|awaiting| awaiting.question.as_str()),
                    awaiting.map(|awaiting| awaiting.since),
                ),
                Said::of(
                    agent.last_notification.as_deref().filter(|_| waits),
                    Some(agent.state_entered_at),
                ),
            ];
            let before = [prev.response, prev.question, prev.waiting];
            let new = record
                && now.iter().zip(before).any(|(now, before)| {
                    now.is_some_and(|now| {
                        Some(now) != before
                            && after.is_none_or(|after| now.at.is_some_and(|at| at > after))
                    })
                });
            let [response, question, waiting] = now;
            self.seen.insert(
                key,
                Seen {
                    response: response.or(prev.response),
                    question: question.or(prev.question),
                    waiting: waiting.or(prev.waiting),
                    touched: self.tick,
                },
            );
            if new {
                self.push(alias, host, agent);
            }
        }
        if self.seen.len() > MAX_SEEN {
            let mut touched: Vec<u64> = self.seen.values().map(|seen| seen.touched).collect();
            touched.sort_unstable();
            let floor = touched[self.seen.len() - MAX_SEEN * 3 / 4];
            self.seen.retain(|_, seen| seen.touched >= floor);
        }
    }

    /// Keep `agent` as the next event, without the fields a chat client is
    /// never sent (its `public_omit` is kept), with `host`'s trust facts as
    /// they are now. One bigger than [`MAX_BYTES`] is not kept: its number
    /// is a gap.
    fn push(&mut self, alias: &str, host: &FleetHostSnapshot, agent: &Agent) {
        self.head += 1;
        let size = 512
            + [
                agent.last_response.as_deref(),
                agent.last_prompt.as_deref(),
                agent.last_notification.as_deref(),
                agent.recap.as_deref(),
                agent.ai_title.as_deref(),
                agent.cwd.as_deref(),
                agent.awaiting_reply.as_ref().map(|a| a.question.as_str()),
            ]
            .iter()
            .flatten()
            .map(|text| text.len())
            .sum::<usize>();
        if size > MAX_BYTES {
            self.dropped = self.head;
            return;
        }
        let mut agent = agent.clone();
        agent.subagents = Vec::new();
        agent.workload = WorkloadSummary::default();
        agent.pending_command = None;
        self.events.push_back((
            ChatEvent {
                seq: self.head,
                host: alias.to_owned(),
                local: host.local,
                public_view: host
                    .capabilities
                    .iter()
                    .any(|capability| capability == super::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY),
                agent,
            },
            size,
        ));
        self.bytes += size;
        while self.events.len() > MAX_EVENTS || self.bytes > MAX_BYTES {
            let Some((event, size)) = self.events.pop_front() else {
                break;
            };
            self.bytes -= size;
            self.dropped = self.dropped.max(event.seq);
        }
    }

    fn cursor(&self) -> String {
        format!("{}.{}", self.epoch, self.head)
    }

    /// The events after `since` (`None`: a fresh start, no events).
    pub(super) fn read(&self, since: Option<&str>) -> ChatRead {
        let cursor = self.cursor();
        let Some(since) = since else {
            return ChatRead {
                cursor,
                events: Vec::new(),
                gap: false,
            };
        };
        let seq = (since.len() <= MAX_CURSOR)
            .then(|| since.split_once('.'))
            .flatten()
            .filter(|(epoch, _)| *epoch == self.epoch)
            .and_then(|(_, seq)| seq.parse::<u64>().ok())
            .filter(|seq| *seq <= self.head);
        let Some(seq) = seq else {
            return ChatRead {
                cursor,
                events: Vec::new(),
                gap: true,
            };
        };
        ChatRead {
            cursor,
            events: self
                .events
                .iter()
                .filter(|(event, _)| event.seq > seq)
                .map(|(event, _)| event.clone())
                .collect(),
            gap: seq < self.dropped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const T0: &str = "2026-12-17T00:00:00Z";
    /// When the tests' journals count as enabled.
    const ENABLED: &str = "2026-12-17T00:00:05Z";

    fn agent(
        session: &str,
        response: Option<(&str, &str)>,
        question: Option<(&str, &str)>,
    ) -> Value {
        let mut agent = json!({
            "kind": "claude_code", "agent_session_id": session, "pane": "%1",
            "state": "idle", "started_at": T0, "state_entered_at": T0, "last_activity_at": T0,
        });
        if let Some((text, at)) = response {
            agent["last_response"] = json!(text);
            agent["last_response_at"] = json!(at);
        }
        if let Some((text, since)) = question {
            agent["awaiting_reply"] = json!({ "question": text, "since": since });
        }
        agent
    }

    fn host(alias: &str, agents: Vec<Value>) -> FleetHostSnapshot {
        serde_json::from_value(json!({
            "alias": alias, "local": false, "ssh_target": alias, "labels": {}, "annotations": {},
            "mode": "control", "state": "online",
            "remote": { "revision": 1, "observed_at": T0, "sessions": [], "backends": [],
                        "panes": [], "agents": agents },
        }))
        .unwrap()
    }

    fn said(alias: &str, session: &str, text: &str, at: &str) -> FleetHostSnapshot {
        host(alias, vec![agent(session, Some((text, at)), None)])
    }

    /// A distinct stamp per answer, as a real new answer has.
    fn second(i: usize) -> String {
        format!("2026-12-17T00:{:02}:{:02}Z", i / 60, i % 60)
    }

    fn enabled(hosts: &[FleetHostSnapshot]) -> ChatJournal {
        let mut journal = ChatJournal::new();
        let map = hosts
            .iter()
            .map(|host| (host.alias.clone(), host.clone()))
            .collect::<BTreeMap<_, _>>();
        journal.enable(&map);
        journal.enabled_at =
            OffsetDateTime::parse(ENABLED, &time::format_description::well_known::Rfc3339).unwrap();
        journal
    }

    fn responses(read: &ChatRead) -> Vec<String> {
        read.events
            .iter()
            .map(|event| event.agent.last_response.clone().unwrap_or_default())
            .collect()
    }

    #[test]
    fn each_new_answer_is_recorded_once_even_a_b_a_and_a_repeat_at_a_new_time() {
        let a1 = said("mini", "s", "A", "2026-12-17T00:00:01Z");
        let mut journal = enabled(std::slice::from_ref(&a1));
        let start = journal.read(None);
        assert!(start.events.is_empty() && !start.gap);
        // The baseline itself is no event; seeing it again is none either.
        journal.observe("mini", &a1);
        assert!(journal.read(Some(&start.cursor)).events.is_empty());
        journal.observe("mini", &said("mini", "s", "B", "2026-12-17T00:00:02Z"));
        journal.observe("mini", &said("mini", "s", "A", "2026-12-17T00:00:03Z"));
        // The same answer again, later ("Done." twice).
        journal.observe("mini", &said("mini", "s", "A", "2026-12-17T00:00:04Z"));
        let read = journal.read(Some(&start.cursor));
        assert!(!read.gap);
        assert_eq!(responses(&read), ["B", "A", "A"]);
        let seqs: Vec<u64> = read.events.iter().map(|event| event.seq).collect();
        assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(read.events[0].host, "mini");
        // Read up to date: nothing more.
        let again = journal.read(Some(&read.cursor));
        assert!(again.events.is_empty() && !again.gap);
    }

    #[test]
    fn another_text_of_the_same_stamp_and_length_is_new() {
        let at = "2026-12-17T00:00:01Z";
        let mut journal = enabled(&[said("mini", "s", "AAAA", at)]);
        let start = journal.read(None);
        journal.observe("mini", &said("mini", "s", "BBBB", at));
        journal.observe("mini", &said("mini", "s", "BBBB", at));
        assert_eq!(responses(&journal.read(Some(&start.cursor))), ["BBBB"]);
    }

    #[test]
    fn a_clock_or_state_change_or_a_cleared_question_records_nothing() {
        let asked = agent("s", Some(("A", T0)), Some(("Proceed?", T0)));
        let mut journal = enabled(&[host("mini", vec![asked.clone()])]);
        let start = journal.read(None);
        let mut ticked = asked.clone();
        ticked["last_activity_at"] = json!("2026-12-17T01:00:00Z");
        ticked["state"] = json!("working");
        journal.observe("mini", &host("mini", vec![ticked.clone()]));
        // The question goes away (answered, or working again)...
        ticked.as_object_mut().unwrap().remove("awaiting_reply");
        journal.observe("mini", &host("mini", vec![ticked]));
        // ... and the same question seen again is not new.
        journal.observe("mini", &host("mini", vec![asked]));
        let read = journal.read(Some(&start.cursor));
        assert!(read.events.is_empty(), "{:?}", responses(&read));
    }

    #[test]
    fn a_waiting_notification_is_a_question_each_time_it_is_asked() {
        let waiting = |state: &str, entered: &str| {
            let mut agent = agent("s", None, None);
            agent["state"] = json!(state);
            agent["state_entered_at"] = json!(entered);
            agent["last_notification"] = json!("Allow Bash?");
            host("mini", vec![agent])
        };
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        let start = journal.read(None);
        let first = waiting("waiting_input", "2026-12-17T00:00:06Z");
        journal.observe("mini", &first);
        journal.observe("mini", &first);
        // Answered: working again with the notification left over is nothing.
        journal.observe("mini", &waiting("working", "2026-12-17T00:00:07Z"));
        // The same question asked again.
        journal.observe("mini", &waiting("waiting_choice", "2026-12-17T00:00:08Z"));
        let read = journal.read(Some(&start.cursor));
        let notes: Vec<_> = read
            .events
            .iter()
            .map(|event| event.agent.last_notification.clone().unwrap())
            .collect();
        assert_eq!(notes, ["Allow Bash?", "Allow Bash?"]);
    }

    #[test]
    fn questions_in_a_row_and_an_answer_with_a_question_are_one_event_each() {
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        let start = journal.read(None);
        for (text, since) in [
            ("Q1?", "2026-12-17T00:00:01Z"),
            ("Q2?", "2026-12-17T00:00:02Z"),
            // The same question asked again in a later turn.
            ("Q2?", "2026-12-17T00:00:03Z"),
        ] {
            journal.observe(
                "mini",
                &host("mini", vec![agent("s", None, Some((text, since)))]),
            );
        }
        // An answer that ends in a question: one event.
        let at = "2026-12-17T00:00:04Z";
        journal.observe(
            "mini",
            &host(
                "mini",
                vec![agent("s", Some(("Done. Ship?", at)), Some(("Ship?", at)))],
            ),
        );
        let read = journal.read(Some(&start.cursor));
        let questions: Vec<String> = read
            .events
            .iter()
            .map(|event| {
                event
                    .agent
                    .awaiting_reply
                    .as_ref()
                    .unwrap()
                    .question
                    .clone()
            })
            .collect();
        assert_eq!(questions, ["Q1?", "Q2?", "Q2?", "Ship?"]);
    }

    #[test]
    fn a_new_agents_first_answer_is_recorded_but_a_new_hosts_old_answers_are_not() {
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        let start = journal.read(None);
        // A host first seen after the opt-in (connecting after a restart):
        // what its agents said before the opt-in is the baseline.
        journal.observe("mbp", &said("mbp", "old", "old answer", T0));
        journal.observe(
            "mini",
            &host(
                "mini",
                vec![
                    agent("s", None, None),
                    agent("helper", Some(("first", T0)), None),
                ],
            ),
        );
        let read = journal.read(Some(&start.cursor));
        assert_eq!(responses(&read), ["first"]);
        assert_eq!(read.events[0].agent.session_id, "helper");
        // A known host that went away and came back with a newer answer.
        journal.observe("mbp", &host("mbp", vec![]));
        journal.observe(
            "mbp",
            &said("mbp", "old", "while away", "2026-12-17T00:00:09Z"),
        );
        assert_eq!(responses(&journal.read(Some(&read.cursor))), ["while away"]);
    }

    #[test]
    fn a_new_hosts_first_answer_after_the_opt_in_is_kept_even_overwritten() {
        let mut journal = enabled(&[]);
        let start = journal.read(None);
        journal.observe("mbp", &said("mbp", "s", "first", "2026-12-17T00:00:06Z"));
        journal.observe("mbp", &said("mbp", "s", "second", "2026-12-17T00:00:07Z"));
        assert_eq!(
            responses(&journal.read(Some(&start.cursor))),
            ["first", "second"]
        );
    }

    #[test]
    fn a_foreign_bad_or_future_cursor_is_a_gap_with_no_events() {
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        journal.observe("mini", &said("mini", "s", "A", T0));
        let head = journal.read(None).cursor;
        // Another process (a restart) has another epoch.
        let restarted = ChatJournal::new();
        assert_ne!(restarted.epoch, journal.epoch);
        let epoch = journal.epoch.clone();
        for cursor in [
            format!("{}.0", restarted.epoch),
            "garbage".to_owned(),
            String::new(),
            format!("{epoch}.x"),
            format!("{epoch}.99"),
            format!("{epoch}.{}0", "0".repeat(200)),
        ] {
            let read = journal.read(Some(&cursor));
            assert!(read.gap, "{cursor}");
            assert!(read.events.is_empty(), "{cursor}");
            assert_eq!(read.cursor, head);
        }
        // URL-safe as is.
        assert!(head.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'));
    }

    #[test]
    fn expired_events_are_a_gap_with_what_is_still_kept() {
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        let start = journal.read(None);
        for i in 0..MAX_EVENTS + 10 {
            journal.observe(
                "mini",
                &said("mini", "s", &format!("answer {i}"), &second(i)),
            );
        }
        let read = journal.read(Some(&start.cursor));
        assert!(read.gap);
        assert_eq!(read.events.len(), MAX_EVENTS);
        assert_eq!(
            read.events.last().unwrap().agent.last_response.as_deref(),
            Some(format!("answer {}", MAX_EVENTS + 9).as_str())
        );
        // A cursor right before the oldest kept is no gap.
        let oldest = read.events[0].seq;
        let read = journal.read(Some(&format!("{}.{}", journal.epoch, oldest - 1)));
        assert!(!read.gap);
        assert_eq!(read.events.len(), MAX_EVENTS);
    }

    #[test]
    fn kept_text_is_bounded_in_bytes_too() {
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        let big = "x".repeat(1 << 20);
        for i in 0..20 {
            journal.observe("mini", &said("mini", "s", &format!("{i}{big}"), &second(i)));
        }
        assert!(journal.bytes <= MAX_BYTES);
        assert!(journal.events.len() < 20);
    }

    #[test]
    fn an_event_too_big_to_keep_is_a_gap_not_kept() {
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        let start = journal.read(None);
        journal.observe("mini", &said("mini", "s", "small", &second(1)));
        let before = journal.read(None).cursor;
        let huge = "x".repeat(MAX_BYTES);
        journal.observe("mini", &said("mini", "s", &huge, &second(2)));
        journal.observe("mini", &said("mini", "s", "after", &second(3)));
        assert!(journal.bytes <= MAX_BYTES);
        let read = journal.read(Some(&start.cursor));
        assert!(read.gap);
        assert_eq!(responses(&read), ["small", "after"]);
        assert!(journal.read(Some(&before)).gap);
        // Past the dropped one: no gap.
        let past = format!("{}.{}", journal.epoch, read.events[1].seq - 1);
        let read = journal.read(Some(&past));
        assert!(!read.gap);
        assert_eq!(responses(&read), ["after"]);
    }

    #[test]
    fn an_event_keeps_the_hosts_trust_facts_and_public_omit_as_recorded() {
        let mut journal = enabled(&[host("mini", vec![agent("s", None, None)])]);
        let start = journal.read(None);
        // A local host that classified its own agents.
        let mut classified = host(
            "mini",
            vec![{
                let mut agent = agent("s", Some(("A", second(6).as_str())), None);
                agent["public_omit"] = json!(["cwd"]);
                agent
            }],
        );
        classified.local = true;
        classified.capabilities = vec![crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY.to_owned()];
        journal.observe("mini", &classified);
        // The same alias later: remote, without the capability.
        journal.observe("mini", &said("mini", "s", "B", &second(7)));
        let read = journal.read(Some(&start.cursor));
        assert_eq!(responses(&read), ["A", "B"]);
        let [first, later] = &read.events[..] else {
            panic!("{:?}", responses(&read));
        };
        assert!(first.local && first.public_view);
        assert_eq!(
            first.agent.public_omit.as_deref(),
            Some(&["cwd".to_owned()][..])
        );
        assert!(!later.local && !later.public_view);
        assert_eq!(later.agent.public_omit, None);
    }

    #[test]
    fn nothing_is_tracked_before_the_opt_in() {
        let mut journal = ChatJournal::new();
        journal.observe("mini", &said("mini", "s", "A", T0));
        assert!(journal.seen.is_empty() && journal.events.is_empty());
    }
}
