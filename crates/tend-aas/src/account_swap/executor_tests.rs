//! The executor against a scripted pane: virtual time, a screen, processes
//! that die or appear when the right keys arrive. Each test pins the exact
//! sequence of operations a branch performs, failure and keep branches
//! included, and that every one of them went through the [`Runner`].

use super::effects::{
    Effect, EffectObserver, Key, NoObserver, ObserverError, Op, Purpose, Runner, Transport,
};
use super::io::{AgentArgv, Clock, SwapIo};
use super::{execute, AccountVerdict, LaunchLine, PaneLaunch, Refusal, Target};
use crate::swap_job::{
    AccountCheck, ContinueDecision, Observation, Phase, Readiness, Submission, TurnEvidence,
    WithheldReason,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tend::event::AgentKind;

const AGENT: u32 = 10;
const WRAPPER: u32 = 11;

type React = Box<dyn Fn(&FakeIo, &str)>;

/// A pane and its processes on a virtual clock. Every operation is logged
/// as one line and handed to `react`, which plays the agent's part.
struct FakeIo {
    base: Instant,
    now: Cell<Duration>,
    screen: RefCell<String>,
    /// When each pid exits; absent means it keeps running.
    dies_at: RefCell<HashMap<u32, Duration>>,
    /// When the relaunched agent shows up in the pane.
    agent_from: Cell<Option<Duration>>,
    /// When the relaunched agent exits again (absent: it keeps running).
    agent_until: Cell<Option<Duration>>,
    pane_pid: Cell<Option<u32>>,
    remain_ok: Cell<bool>,
    respawn_ok: Cell<bool>,
    enter_ok: Cell<bool>,
    sent: RefCell<Vec<String>>,
    react: React,
    /// The relaunched agent processes' arguments; by default one process
    /// that resumes the target's conversation the provider's way.
    argvs: RefCell<Option<Vec<AgentArgv>>>,
    kind: Cell<AgentKind>,
    /// Whether the daemon's prompt hooks can be read, and when (virtual
    /// time) a hook for the target arrived.
    probe: Cell<bool>,
    hooks: RefCell<Vec<Duration>>,
    /// What each path is; anything unlisted reads as a directory.
    paths: RefCell<HashMap<String, super::io::PathFacts>>,
    digests: RefCell<HashMap<String, String>>,
    shell_cwd: RefCell<Option<super::io::ShellCwd>>,
    /// The line each respawn was given.
    respawned: RefCell<Vec<String>>,
    /// Whether a follow-up can be registered with the daemon, the tokens
    /// forgotten again, and whether the hook that comes back is the one
    /// registered.
    registers: Cell<bool>,
    forgotten: RefCell<Vec<u64>>,
    hook_is_registered: Cell<bool>,
    /// The launch id the relaunched agent carries (`None`: unreadable).
    launch_mark: RefCell<Option<String>>,
    /// The homes a test watches, and whether they were held at each capture.
    watched: RefCell<Option<crate::home_gate::HeldHomes>>,
    held_at_capture: RefCell<Vec<bool>>,
    /// The next captures that fail.
    blind: Cell<usize>,
    /// Whether the target's conversation reads as saved: from the running
    /// agent, and once it has exited.
    saved_live: Cell<tend::agent_conversation::Saved>,
    saved_exit: Cell<tend::agent_conversation::Saved>,
    /// Whether the planned agent is still the pane's, as planned.
    owner_ok: Cell<bool>,
    /// The pane's foreground process, and from when (virtual time) it is
    /// that; before then, or with none, it cannot be read.
    foreground: RefCell<Option<(String, Duration)>>,
    /// Each pid's start, as read now (absent: unknown).
    starts: RefCell<HashMap<u32, String>>,
    /// Why the target account cannot start (absent: it can).
    account_refusal: RefCell<Option<String>>,
}

impl FakeIo {
    fn new(screen: &str, react: React) -> Self {
        Self {
            base: Instant::now(),
            now: Cell::new(Duration::ZERO),
            screen: RefCell::new(screen.to_owned()),
            dies_at: RefCell::new(HashMap::new()),
            agent_from: Cell::new(None),
            agent_until: Cell::new(None),
            pane_pid: Cell::new(Some(200)),
            remain_ok: Cell::new(true),
            respawn_ok: Cell::new(true),
            enter_ok: Cell::new(true),
            sent: RefCell::new(Vec::new()),
            react,
            argvs: RefCell::new(None),
            kind: Cell::new(AgentKind::Codex),
            probe: Cell::new(false),
            hooks: RefCell::new(Vec::new()),
            paths: RefCell::new(HashMap::from([(
                "/bin/sh".to_owned(),
                super::io::PathFacts::File {
                    executable: true,
                    interpreter: None,
                },
            )])),
            digests: RefCell::new(HashMap::new()),
            shell_cwd: RefCell::new(None),
            respawned: RefCell::new(Vec::new()),
            registers: Cell::new(false),
            forgotten: RefCell::new(Vec::new()),
            hook_is_registered: Cell::new(false),
            launch_mark: RefCell::new(None),
            saved_live: Cell::new(tend::agent_conversation::Saved::No),
            saved_exit: Cell::new(tend::agent_conversation::Saved::No),
            owner_ok: Cell::new(true),
            watched: RefCell::new(None),
            held_at_capture: RefCell::new(Vec::new()),
            blind: Cell::new(0),
            foreground: RefCell::new(None),
            starts: RefCell::new(HashMap::new()),
            account_refusal: RefCell::new(None),
        }
    }

    fn show(&self, screen: &str) {
        *self.screen.borrow_mut() = screen.to_owned();
    }

    fn kill(&self, pid: u32) {
        self.dies_at.borrow_mut().insert(pid, self.now.get());
    }

    fn agent_appears_in(&self, after: Duration) {
        self.agent_from.set(Some(self.now.get() + after));
    }

    fn previous(&self) -> Option<String> {
        let sent = self.sent.borrow();
        sent.len().checked_sub(2).map(|i| sent[i].clone())
    }

    fn record(&self, line: String) {
        self.sent.borrow_mut().push(line.clone());
        (self.react)(self, &line);
    }

    fn sent(&self) -> Vec<String> {
        self.sent.borrow().clone()
    }
}

impl Clock for FakeIo {
    fn now(&self) -> Instant {
        self.base + self.now.get()
    }

    fn sleep(&self, duration: Duration) {
        self.now.set(self.now.get() + duration);
    }
}

impl SwapIo for FakeIo {
    fn path_facts(&self, path: &str) -> super::io::PathFacts {
        self.paths
            .borrow()
            .get(path)
            .cloned()
            .unwrap_or(super::io::PathFacts::Directory)
    }

    fn file_digest(&self, path: &str) -> Option<String> {
        self.digests.borrow().get(path).cloned()
    }

    fn process_cwd(&self, _pid: u32) -> Option<super::io::ShellCwd> {
        self.shell_cwd.borrow().clone()
    }

    fn launch_id_of(&self, _pid: u32) -> super::LaunchMark {
        self.launch_mark
            .borrow()
            .clone()
            .map_or(super::LaunchMark::Unreadable, super::LaunchMark::Carries)
    }

    fn conversation_saved(&self, _pid: u32) -> tend::agent_conversation::Saved {
        self.saved_live.get()
    }

    fn saved_after_exit(&self) -> tend::agent_conversation::Saved {
        self.saved_exit.get()
    }

    fn still_planned(&self, _pid: u32, _start: Option<&str>) -> bool {
        self.owner_ok.get()
    }

    fn account_starts(&self, check: &super::AccountCheck) -> Result<(), String> {
        self.record(format!("account {}", check.account));
        self.account_refusal.borrow().clone().map_or(Ok(()), Err)
    }

    fn capture(&self) -> Option<String> {
        if let Some(homes) = self.watched.borrow().as_ref() {
            self.held_at_capture.borrow_mut().push(homes.holding());
        }
        if self.blind.get() > 0 {
            self.blind.set(self.blind.get() - 1);
            return None;
        }
        Some(self.screen.borrow().clone())
    }

    fn send_text(&self, text: &str) -> bool {
        self.record(format!("text {text:?}"));
        text != "\r" || self.enter_ok.get()
    }

    fn send_prompt_text(&self, text: &str) -> bool {
        self.record(format!("prompt {text:?}"));
        true
    }

    fn set_remain_on_exit(&self, on: bool) -> bool {
        self.record(format!("remain {on}"));
        self.remain_ok.get()
    }

    fn respawn(&self, _cwd: &str, line: &str) -> bool {
        self.respawned.borrow_mut().push(line.to_owned());
        self.record("respawn".into());
        self.respawn_ok.get()
    }

    fn pane_pid_now(&self) -> Option<u32> {
        self.pane_pid.get()
    }

    fn foreground_command(&self) -> Option<String> {
        self.foreground
            .borrow()
            .as_ref()
            .filter(|(_, from)| self.now.get() >= *from)
            .map(|(command, _)| command.clone())
    }

    fn agent_running(&self, _pane_pid: u32) -> bool {
        self.agent_from
            .get()
            .is_some_and(|from| self.now.get() >= from)
            && self
                .agent_until
                .get()
                .is_none_or(|until| self.now.get() < until)
    }

    fn prompt_cursor(&self) -> Option<u64> {
        self.probe
            .get()
            .then(|| u64::try_from(self.now.get().as_millis()).unwrap_or(u64::MAX))
    }

    fn prompt_seen_after(&self, cursor: u64) -> bool {
        let now = self.now.get();
        self.hooks
            .borrow()
            .iter()
            .any(|at| u64::try_from(at.as_millis()).unwrap_or(u64::MAX) > cursor && *at <= now)
    }

    fn agent_argvs(&self, pane_pid: u32) -> Vec<AgentArgv> {
        if let Some(argvs) = self.argvs.borrow().clone() {
            return argvs;
        }
        if !self.agent_running(pane_pid) {
            return Vec::new();
        }
        let argv = match self.kind.get() {
            AgentKind::Codex => ["codex", "resume", "S"],
            _ => ["claude", "--resume", "S"],
        };
        vec![(20, Some(argv.iter().map(|w| (*w).to_owned()).collect()))]
    }

    fn alive(&self, pid: u32) -> bool {
        self.dies_at
            .borrow()
            .get(&pid)
            .is_none_or(|at| self.now.get() < *at)
    }

    fn signal(&self, signal: &str, pids: &[u32]) {
        self.record(format!("signal {signal} {pids:?}"));
    }

    fn start_of(&self, pid: u32) -> Option<String> {
        self.starts.borrow().get(&pid).cloned()
    }

    fn writer_owners(&self, _pane_pid: u32) -> String {
        String::new()
    }

    fn submit_grace(&self) -> Duration {
        Duration::from_millis(100)
    }

    fn expect_prompt(&self, _text: &str) -> Option<u64> {
        self.registers.get().then_some(7)
    }

    fn forget_prompt(&self, token: u64) {
        self.forgotten.borrow_mut().push(token);
    }

    fn registration_consumed(&self, _token: u64) -> bool {
        let now = self.now.get();
        self.hook_is_registered.get() && self.hooks.borrow().iter().any(|at| *at <= now)
    }
}

fn target(kind: AgentKind, direct: bool, busy: bool) -> Target {
    Target {
        socket: None,
        pane: "%1".into(),
        pane_pid: Cell::new(100),
        direct,
        respawn_shell_pane: false,
        launch_id: None,
        cwd: "/work".into(),
        kind,
        session_id: "S".into(),
        fresh: Cell::new(false),
        resume_command: None,
        saved_roots: Vec::new(),
        resumed_on_exit: Cell::new(false),
        launched_fresh: Cell::new(false),
        process_start: Some("start".into()),
        busy,
        force: busy,
        stopped_background: RefCell::new(None),
        conversation_verified: true,
        evidence: super::ContinueEvidence::Binding,
        restore_draft: true,
        ran_with_bypass: true,
        prerequisites: super::preflight::Prerequisites {
            respawn_shell: Some("/bin/sh".into()),
            ..super::preflight::Prerequisites::default()
        },
        homes: crate::home_gate::HeldHomes::none(),
        stale_prompt: std::cell::Cell::new(false),
        screen: None,
        continue_limited: None,
        resumed_capped: std::cell::Cell::new(false),
        pane_pinned: std::cell::Cell::new(false),
    }
}

fn launch() -> PaneLaunch {
    PaneLaunch {
        agent_pid: AGENT,
        top_pid: AGENT,
        line: LaunchLine::bare("codex"),
        resumed_id: None,
        bound: None,
    }
}

fn claude_launch() -> PaneLaunch {
    PaneLaunch {
        agent_pid: AGENT,
        top_pid: WRAPPER,
        line: LaunchLine::bare("claude"),
        resumed_id: None,
        bound: None,
    }
}

const CODEX_IDLE: &str = "› Ask Codex to do anything\n";
const CODEX_WORKING: &str = "• Working (3s • esc to interrupt)\n› Ask Codex to do anything\n";
const CLAUDE_WITH_DRAFT: &str = "──────────\n❯ half typed\n──────────\n  ⏵⏵ auto mode on\n";
const SCHEDULED: &str = "Exiting will stop 1 scheduled task\n❯ Exit and stop tasks\n  Cancel\n";

/// A Codex agent that stops on TERM, comes back on the relaunch and starts a
/// turn on the follow-up.
fn codex_agent() -> React {
    Box::new(|io: &FakeIo, line: &str| {
        if line.starts_with("signal TERM") {
            io.kill(AGENT);
        }
        if line == "text \"\\r\"" {
            match io.previous().as_deref() {
                // The relaunch, or the resume a fresh start falls back to,
                // with or without its launch id exported.
                Some(typed)
                    if typed.starts_with("text \"")
                        && (typed.ends_with("RELAUNCH\"") || typed.ends_with("RESUME\"")) =>
                {
                    io.agent_appears_in(Duration::from_secs(1));
                    io.show(CODEX_IDLE);
                }
                Some("prompt \"continue\"") => io.show(CODEX_WORKING),
                _ => {}
            }
        }
    })
}

/// What a run returned, every effect it made, and why it halted.
type Ran = (
    Result<String, Refusal>,
    Vec<(Effect, Transport)>,
    Option<String>,
);

/// Run the executor with an account check that always passes.
fn run(
    io: &FakeIo,
    target: &Target,
    launch: &PaneLaunch,
    follow_up: Option<&str>,
    observer: &mut dyn EffectObserver,
) -> Ran {
    io.kind.set(target.kind);
    let runner = Runner::new(io, observer);
    let verified = |_: &Target, _: Option<u32>| {
        Ok(AccountVerdict {
            check: AccountCheck::Matched,
            observed: Some("b".into()),
            source: "test",
            note: String::new(),
        })
    };
    let result = execute(&runner, target, launch, "RELAUNCH", follow_up, &verified);
    (result, runner.log(), runner.halted())
}

/// A stop signals only the processes the line was bound to: one started
/// anew under the agent's pid since is never signalled.
#[test]
fn a_process_started_anew_under_its_pid_is_not_signalled() {
    let bound = PaneLaunch {
        bound: Some(super::Bound {
            line_pid: AGENT,
            line_start: "epoch:1".into(),
            agent_start: "epoch:1".into(),
            top_start: "epoch:1".into(),
        }),
        ..launch()
    };
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    io.starts.borrow_mut().insert(AGENT, "epoch:1".into());
    let (result, _, _) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &bound,
        None,
        &mut NoObserver,
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(io.sent()[0], "signal TERM [10]");

    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    io.starts.borrow_mut().insert(AGENT, "epoch:2".into());
    let (result, _, _) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &bound,
        None,
        &mut NoObserver,
    );
    assert!(result.is_err());
    assert!(
        !io.sent().iter().any(|op| op.starts_with("signal")),
        "{:?}",
        io.sent()
    );
}

#[test]
fn a_codex_swap_stops_relaunches_and_sends_the_follow_up_in_order() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let (result, log, halted) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut NoObserver,
    );
    assert_eq!(
        result.unwrap(),
        "sent \"continue\" (delivered; the screen shows activity)"
    );
    assert_eq!(
        io.sent(),
        [
            "signal TERM [10]",
            "text \"RELAUNCH\"",
            "text \"\\r\"",
            "prompt \"continue\"",
            "text \"\\r\"",
        ]
    );
    assert!(halted.is_none());
    // The prompt and its Enter are two effects of one act.
    let follow: Vec<_> = log
        .iter()
        .filter(|(effect, _)| effect.purpose == Purpose::FollowUp)
        .collect();
    assert_eq!(follow.len(), 2);
    assert_eq!(follow[0].0.group, follow[1].0.group);
    assert_eq!(follow[0].0.op, Op::Prompt { chars: 8 });
    assert_eq!(follow[1].0.op, Op::Key(Key::Enter));
    // The relaunch line is recorded by length, never by content.
    assert!(log.iter().any(
        |(effect, _)| effect.op == Op::Text { chars: 8 } && effect.purpose == Purpose::Relaunch
    ));
}

/// The scheduled-task refusal is a skip that still typed into the pane:
/// the interrupted turn's follow-up and the draft go back on the original
/// account, and both are recorded.
#[test]
fn a_session_with_scheduled_tasks_is_kept_and_what_was_typed_is_recorded() {
    let io = FakeIo::new(
        CLAUDE_WITH_DRAFT,
        Box::new(|io: &FakeIo, line: &str| {
            if line == "text \"\\r\"" && io.previous().as_deref() == Some("prompt \"/exit\"") {
                io.show(SCHEDULED);
            }
        }),
    );
    let (result, log, _) = run(
        &io,
        &target(AgentKind::ClaudeCode, false, true),
        &claude_launch(),
        Some("continue"),
        &mut NoObserver,
    );
    let Err(Refusal::Kept(note)) = result else {
        panic!("a session owning scheduled tasks must be kept");
    };
    assert!(note.contains("scheduled tasks"), "{note}");
    assert_eq!(
        io.sent(),
        [
            "text \"\\u{1b}\"",
            "text \"\\u{3}\"",
            "prompt \"/exit\"",
            "text \"\\r\"",
            "text \"\\u{1b}\"",
            "prompt \"continue\"",
            "text \"\\r\"",
            "prompt \"half typed\"",
        ]
    );
    let purposes: Vec<Purpose> = log.iter().map(|(effect, _)| effect.purpose).collect();
    assert_eq!(
        purposes,
        [
            Purpose::Interrupt,
            Purpose::ClearPrompt,
            Purpose::Exit,
            Purpose::Exit,
            Purpose::CancelExit,
            Purpose::KeptFollowUp,
            Purpose::KeptFollowUp,
            Purpose::KeptDraft,
        ]
    );
}

/// A relaunched agent that runs but never reaches its prompt is a failure,
/// and nothing is typed into it.
#[test]
fn a_readiness_timeout_with_the_agent_running_sends_nothing() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\"" {
                io.agent_appears_in(Duration::from_secs(1));
                io.show("loading…\n");
            }
        }),
    );
    let (result, _, _) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut NoObserver,
    );
    let Err(Refusal::Failed(note)) = result else {
        panic!("an unsettled resume must fail");
    };
    assert!(note.contains("did not become ready within 30s"), "{note}");
    assert!(!io.sent().iter().any(|line| line.contains("continue")));
}

/// A respawn the multiplexer accepted, followed by a pane that cannot be
/// found again: the effect happened, the observation failed, the pane stays
/// open.
#[test]
fn a_respawn_whose_pane_cannot_be_found_again_keeps_it_open() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
        }),
    );
    io.pane_pid.set(None);
    let (result, log, _) = run(
        &io,
        &target(AgentKind::Codex, true, false),
        &launch(),
        None,
        &mut NoObserver,
    );
    let Err(Refusal::Failed(note)) = result else {
        panic!("a lost pane must fail");
    };
    assert!(note.contains("could not find it again"), "{note}");
    assert_eq!(io.sent(), ["remain true", "signal TERM [10]", "respawn"]);
    assert!(log
        .iter()
        .any(|(effect, transport)| effect.op == Op::Respawn && *transport == Transport::Accepted));
}

/// An agent that will not die: TERM, TERM, KILL, then the pane kept open
/// for the swap is released again.
#[test]
fn an_agent_that_will_not_exit_is_signalled_then_its_pane_released() {
    let io = FakeIo::new(CODEX_IDLE, Box::new(|_: &FakeIo, _: &str| {}));
    let (result, log, _) = run(
        &io,
        &target(AgentKind::Codex, true, false),
        &launch(),
        None,
        &mut NoObserver,
    );
    let Err(Refusal::Failed(note)) = result else {
        panic!("an agent that does not exit must fail");
    };
    assert_eq!(note, "the agent did not exit");
    assert_eq!(
        io.sent(),
        [
            "remain true",
            "signal TERM [10]",
            "signal TERM [10]",
            "signal KILL [10]",
            "remain false",
        ]
    );
    // A signal is attempted, never confirmed; liveness is read separately.
    assert!(log
        .iter()
        .filter(|(effect, _)| matches!(effect.op, Op::Signal { .. }))
        .all(|(_, transport)| *transport == Transport::Unconfirmed));
}

/// The prompt reached the pane but its Enter did not: two effects, the
/// second refused, and the report says the follow-up was not typed.
#[test]
fn a_follow_up_whose_enter_fails_is_reported_and_recorded_apart() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
            }
            if line == "prompt \"continue\"" {
                io.enter_ok.set(false);
            }
        }),
    );
    let (result, log, _) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut NoObserver,
    );
    assert_eq!(
        result.unwrap(),
        "the pane refused the follow-up \"continue\" (it may still have arrived; no prompt hook \
         or activity seen within 20s)"
    );
    let follow: Vec<_> = log
        .iter()
        .filter(|(effect, _)| effect.purpose == Purpose::FollowUp)
        .map(|(_, transport)| *transport)
        .collect();
    assert_eq!(follow, [Transport::Accepted, Transport::Refused]);
}

/// Fails `before` or `after` on the nth effect.
struct Failing {
    before_at: Option<usize>,
    after_at: Option<usize>,
    seen: usize,
}

/// Fails the observation of entering `phase`.
struct FailsAt(Phase);

impl EffectObserver for FailsAt {
    fn before(&mut self, _: &Effect) -> Result<(), ObserverError> {
        Ok(())
    }

    fn after(&mut self, _: &Effect, _: Transport) -> Result<(), ObserverError> {
        Ok(())
    }

    fn observe(&mut self, observation: &Observation) -> Result<(), ObserverError> {
        match observation {
            Observation::Phase { phase } if *phase == self.0 => {
                Err(ObserverError("journal full".into()))
            }
            _ => Ok(()),
        }
    }
}

impl EffectObserver for Failing {
    fn before(&mut self, _: &Effect) -> Result<(), ObserverError> {
        if self.before_at == Some(self.seen) {
            return Err(ObserverError("journal full".into()));
        }
        Ok(())
    }

    fn after(&mut self, _: &Effect, _: Transport) -> Result<(), ObserverError> {
        let at = self.seen;
        self.seen += 1;
        if self.after_at == Some(at) {
            return Err(ObserverError("journal gone".into()));
        }
        Ok(())
    }
}

/// An intent that cannot be recorded is never acted on, nor anything after.
#[test]
fn an_unrecorded_intent_does_nothing_at_all() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let mut observer = Failing {
        before_at: Some(0),
        after_at: None,
        seen: 0,
    };
    let (_, log, halted) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut observer,
    );
    assert!(io.sent().is_empty(), "{:?}", io.sent());
    assert!(log.is_empty());
    assert!(halted.unwrap().contains("could not be recorded"));
}

/// A result that cannot be recorded leaves the effect done exactly once and
/// stops everything after it.
#[test]
fn an_unrecorded_result_is_done_once_and_stops_the_run() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let mut observer = Failing {
        before_at: None,
        after_at: Some(0),
        seen: 0,
    };
    let (_, log, halted) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut observer,
    );
    assert_eq!(io.sent(), ["signal TERM [10]"]);
    assert_eq!(log.len(), 1);
    assert!(halted
        .unwrap()
        .contains("attempted but its result could not be recorded"));
}

/// Every phase, the readiness seen and the account found are reported, in
/// the order they happen.
#[test]
fn a_swap_reports_what_it_saw_in_order() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let mut observer = NoObserver;
    let runner = Runner::new(&io, &mut observer);
    let verified = |_: &Target, _: Option<u32>| {
        Ok(AccountVerdict {
            check: AccountCheck::Matched,
            observed: Some("b".into()),
            source: "test",
            note: String::new(),
        })
    };
    execute(
        &runner,
        &target(AgentKind::Codex, false, false),
        &launch(),
        "RELAUNCH",
        Some("continue"),
        &verified,
    )
    .unwrap();
    let observations = runner.observations();
    // First, before anything is done, what the relaunch needs.
    assert!(matches!(observations[0], Observation::Preflight { .. }));
    assert_eq!(
        observations[1..],
        [
            Observation::Phase {
                phase: Phase::Stopping
            },
            Observation::Phase {
                phase: Phase::Launching
            },
            Observation::Phase {
                phase: Phase::Readiness
            },
            Observation::Readiness {
                result: Readiness::Ready,
                why: None,
            },
            Observation::Phase {
                phase: Phase::Verifying
            },
            Observation::AccountCheck {
                result: AccountCheck::Matched,
                observed: Some("b".into()),
                source: "test".into(),
            },
            Observation::Continuation {
                decision: ContinueDecision::Allowed,
                withheld: None,
                draft_allowed: true,
            },
            Observation::Phase {
                phase: Phase::FollowThrough
            },
            Observation::FollowUpSent {
                kept: false,
                submission: Submission::Delivered,
            },
            Observation::FollowUpEvidence {
                kept: false,
                evidence: TurnEvidence::ScreenActivity,
                receipt: None,
            },
        ]
    );
}

/// A phase that cannot be recorded stops the run before its first effect:
/// the agent was stopped, the relaunch is never typed.
#[test]
fn an_unrecorded_phase_stops_the_run_before_its_effects() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let (result, _, halted) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut FailsAt(Phase::Launching),
    );
    assert!(result.is_err());
    assert!(halted
        .unwrap()
        .contains("observation could not be recorded"));
    assert_eq!(io.sent(), ["signal TERM [10]"]);
}

/// A mismatched account is reported as such, with the account found, and
/// refuses the follow-up.
#[test]
fn a_mismatched_account_is_reported_with_what_was_found() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let mut observer = NoObserver;
    let runner = Runner::new(&io, &mut observer);
    let wrong = |_: &Target, _: Option<u32>| {
        Err(AccountVerdict {
            check: AccountCheck::Mismatched,
            observed: Some("c".into()),
            source: "test",
            note: "the resumed agent runs on c".into(),
        })
    };
    let result = execute(
        &runner,
        &target(AgentKind::Codex, false, false),
        &launch(),
        "RELAUNCH",
        Some("continue"),
        &wrong,
    );
    let Err(Refusal::Failed(note)) = result else {
        panic!("a mismatched account must refuse");
    };
    assert_eq!(
        note,
        "relaunched, but the resumed agent runs on c; nothing was sent to the pane"
    );
    assert!(runner.observations().contains(&Observation::AccountCheck {
        result: AccountCheck::Mismatched,
        observed: Some("c".into()),
        source: "test".into(),
    }));
    assert!(!io.sent().iter().any(|line| line.contains("continue")));
}

// --- continuation evidence ------------------------------------------------

const CODEX_WITH_DRAFT: &str = "› half typed\n";

fn words(argv: &[&str]) -> Vec<String> {
    argv.iter().map(|w| (*w).to_owned()).collect()
}

/// What a run returned, what was typed, what was observed, and which bound
/// process each account check was asked about.
type EvidenceRun = (
    Result<String, Refusal>,
    Vec<String>,
    Vec<Observation>,
    Vec<Option<u32>>,
);

/// Run a Codex swap with a draft in the composer under `evidence`, the
/// relaunch's processes as given, and an account check that says `account`.
fn run_with_evidence(
    evidence: super::ContinueEvidence,
    verified: bool,
    argvs: Option<Vec<AgentArgv>>,
    account: AccountCheck,
    observer: &mut dyn EffectObserver,
) -> EvidenceRun {
    let io = FakeIo::new(CODEX_WITH_DRAFT, codex_agent());
    *io.argvs.borrow_mut() = argvs;
    let mut target = target(AgentKind::Codex, false, false);
    target.evidence = evidence;
    target.conversation_verified = verified;
    let asked = RefCell::new(Vec::new());
    let check = |_: &Target, bound: Option<u32>| {
        asked.borrow_mut().push(bound);
        Ok(AccountVerdict {
            check: account,
            observed: None,
            source: "test",
            note: String::new(),
        })
    };
    let runner = Runner::new(&io, observer);
    let result = execute(
        &runner,
        &target,
        &launch(),
        "RELAUNCH",
        Some("continue"),
        &check,
    );
    let observations = runner.observations();
    drop(runner);
    (result, io.sent(), observations, asked.into_inner())
}

fn decision(
    observations: &[Observation],
) -> Option<(ContinueDecision, Option<WithheldReason>, bool)> {
    observations.iter().find_map(|o| match o {
        Observation::Continuation {
            decision,
            withheld,
            draft_allowed,
        } => Some((*decision, *withheld, *draft_allowed)),
        _ => None,
    })
}

/// The account is read on the very process bound to the conversation.
#[test]
fn a_bound_relaunch_gets_its_follow_up_and_its_draft_back() {
    let (result, sent, observations, asked) = run_with_evidence(
        super::ContinueEvidence::Binding,
        false,
        Some(vec![(31, Some(words(&["codex", "resume", "S"])))]),
        AccountCheck::Unchecked,
        &mut NoObserver,
    );
    let note = result.unwrap();
    assert!(sent.contains(&"prompt \"continue\"".to_owned()), "{sent:?}");
    assert!(
        sent.contains(&"prompt \"half typed\"".to_owned()),
        "{sent:?}"
    );
    assert!(note.contains("restored the half-typed prompt"), "{note}");
    assert_eq!(
        decision(&observations),
        Some((ContinueDecision::Allowed, None, true))
    );
    assert_eq!(asked, [Some(31)]);
}

/// A fresh Claude target: planned with nothing saved to resume.
fn fresh_claude() -> Target {
    let target = Target {
        resume_command: Some("RESUME".into()),
        ..target(AgentKind::ClaudeCode, false, false)
    };
    target.fresh.set(true);
    target
}

/// Run `target` on `io` with no follow-up: what it returned, and which
/// bound process the account was read on.
fn run_fresh(io: &FakeIo, target: &Target) -> (Result<String, Refusal>, Vec<Option<u32>>) {
    let asked = RefCell::new(Vec::new());
    let check = |_: &Target, bound: Option<u32>| {
        asked.borrow_mut().push(bound);
        Ok(AccountVerdict {
            check: AccountCheck::Matched,
            observed: None,
            source: "test",
            note: String::new(),
        })
    };
    let mut observer = NoObserver;
    let runner = Runner::new(io, &mut observer);
    let result = execute(&runner, target, &launch(), "RELAUNCH", None, &check);
    drop(runner);
    (result, asked.into_inner())
}

/// A fresh start (nothing was saved to resume): the relaunched Claude is
/// the one process started under the planned id, its account is read on
/// it, and the report does not say it resumed.
#[test]
fn a_fresh_claude_start_binds_its_session_id_and_says_relaunched() {
    let io = FakeIo::new(CODEX_WITH_DRAFT, codex_agent());
    *io.argvs.borrow_mut() = Some(vec![(31, Some(words(&["claude", "--session-id", "S"])))]);
    let target = fresh_claude();
    let (result, asked) = run_fresh(&io, &target);
    let note = result.unwrap();
    assert!(note.starts_with("relaunched"), "{note}");
    assert!(!note.contains("resumed"), "{note}");
    assert!(!note.contains("unconfirmed"), "{note}");
    assert_eq!(asked, [Some(31)]);
    assert!(target.launched_fresh.get());
    // A process resuming "S" is not the fresh start, nor is a new id.
    for argv in [
        &["claude", "--resume", "S"][..],
        &["claude", "--session-id", "T"],
    ] {
        let io = FakeIo::new(CODEX_WITH_DRAFT, codex_agent());
        *io.argvs.borrow_mut() = Some(vec![(31, Some(words(argv)))]);
        let (result, asked) = run_fresh(&io, &fresh_claude());
        assert!(result.unwrap().contains("binding unconfirmed"));
        assert_eq!(asked, [None]);
    }
}

/// A first prompt saved while the swap was preparing (after the plan's
/// recheck), or the pane's agent no longer the planned process: the agent
/// is left alone, with nothing typed into it or signalled.
#[test]
fn a_fresh_start_that_changed_before_the_stop_is_left_alone() {
    use tend::agent_conversation::Saved;
    for (saved, owner) in [
        (Saved::Yes, true),
        (Saved::Unknown, true),
        (Saved::No, false),
    ] {
        let io = FakeIo::new(CODEX_WITH_DRAFT, codex_agent());
        io.saved_live.set(saved);
        io.owner_ok.set(owner);
        let target = fresh_claude();
        let (result, asked) = run_fresh(&io, &target);
        assert!(
            matches!(&result, Err(Refusal::Kept(note)) if note.contains("left alone")),
            "{result:?}"
        );
        assert!(io.sent().is_empty(), "{:?}", io.sent());
        assert!(asked.is_empty());
        assert!(!target.launched_fresh.get());
        assert!(!target.resumed_on_exit.get());
    }
}

/// Possibly saved as it exited: resumed with the resume line after all.
#[test]
fn a_conversation_saved_on_exit_is_resumed_instead() {
    use tend::agent_conversation::Saved;
    for saved in [Saved::Yes, Saved::Unknown] {
        let io = FakeIo::new(CODEX_WITH_DRAFT, codex_agent());
        io.saved_exit.set(saved);
        *io.argvs.borrow_mut() = Some(vec![(31, Some(words(&["claude", "--resume", "S"])))]);
        let target = fresh_claude();
        let (result, asked) = run_fresh(&io, &target);
        let note = result.unwrap();
        assert!(note.starts_with("resumed"), "{note}");
        let sent = io.sent();
        assert!(sent.iter().any(|l| l.contains("RESUME")), "{sent:?}");
        assert!(!sent.iter().any(|l| l.contains("RELAUNCH")), "{sent:?}");
        assert!(!target.fresh.get());
        assert!(!target.launched_fresh.get());
        assert!(target.resumed_on_exit.get());
        assert_eq!(asked, [Some(31)]);
    }
}

/// No process resuming exactly the conversation: neither the follow-up nor
/// the draft is typed, and the report does not claim a resume.
#[test]
fn a_relaunch_without_the_resume_binding_gets_neither_follow_up_nor_draft() {
    for argvs in [
        vec![(31, Some(words(&["codex", "resume", "S-other"])))],
        vec![(31, Some(words(&["codex", "resume", "--last"])))],
        vec![],
    ] {
        let (result, sent, observations, asked) = run_with_evidence(
            super::ContinueEvidence::Binding,
            true,
            Some(argvs),
            AccountCheck::Matched,
            &mut NoObserver,
        );
        let note = result.unwrap();
        assert!(!sent.iter().any(|l| l.contains("continue")), "{sent:?}");
        assert!(!sent.iter().any(|l| l.contains("half typed")), "{sent:?}");
        assert!(
            note.starts_with("relaunched; resume binding unconfirmed"),
            "{note}"
        );
        assert!(
            note.contains("follow-up withheld (binding_missing)"),
            "{note}"
        );
        assert!(note.contains("not put back"), "{note}");
        assert_eq!(
            decision(&observations),
            Some((
                ContinueDecision::Withheld,
                Some(WithheldReason::BindingMissing),
                false
            ))
        );
        assert_eq!(asked, [None]);
    }
}

/// Two processes resuming it, or one that cannot be read, is not a binding.
#[test]
fn an_ambiguous_or_unreadable_relaunch_is_not_a_binding() {
    let (_, sent, observations, _) = run_with_evidence(
        super::ContinueEvidence::Binding,
        true,
        Some(vec![
            (31, Some(words(&["codex", "resume", "S"]))),
            (32, Some(words(&["codex", "resume", "S"]))),
        ]),
        AccountCheck::Matched,
        &mut NoObserver,
    );
    assert!(!sent.iter().any(|l| l.contains("continue")), "{sent:?}");
    assert_eq!(
        decision(&observations).map(|d| d.1),
        Some(Some(WithheldReason::BindingAmbiguous))
    );
    let (_, sent, observations, _) = run_with_evidence(
        super::ContinueEvidence::Binding,
        true,
        Some(vec![(31, None)]),
        AccountCheck::Matched,
        &mut NoObserver,
    );
    assert!(!sent.iter().any(|l| l.contains("continue")), "{sent:?}");
    assert_eq!(
        decision(&observations).map(|d| d.1),
        Some(Some(WithheldReason::BindingUnreadable))
    );
    // A match beside an unreadable agent process is no binding either.
    let (_, sent, observations, _) = run_with_evidence(
        super::ContinueEvidence::Binding,
        true,
        Some(vec![
            (31, Some(words(&["codex", "resume", "S"]))),
            (32, None),
        ]),
        AccountCheck::Matched,
        &mut NoObserver,
    );
    assert!(
        !sent
            .iter()
            .any(|l| l.contains("continue") || l.contains("half typed")),
        "{sent:?}"
    );
    assert_eq!(
        decision(&observations),
        Some((
            ContinueDecision::Withheld,
            Some(WithheldReason::BindingUnreadable),
            false
        ))
    );
}

/// `verified` also needs the stopped process read and the account matched;
/// the draft still goes back into a bound relaunch.
#[test]
fn verified_evidence_withholds_the_follow_up_but_not_the_draft() {
    let bound = || Some(vec![(31, Some(words(&["codex", "resume", "S"])))]);
    let cases = [
        (
            false,
            AccountCheck::Matched,
            Some(WithheldReason::UnverifiedConversation),
        ),
        (
            true,
            AccountCheck::Unchecked,
            Some(WithheldReason::AccountUnconfirmed),
        ),
        (
            true,
            AccountCheck::Unreadable,
            Some(WithheldReason::AccountUnconfirmed),
        ),
        (true, AccountCheck::Matched, None),
    ];
    for (verified, account, withheld) in cases {
        let (_, sent, observations, _) = run_with_evidence(
            super::ContinueEvidence::Verified,
            verified,
            bound(),
            account,
            &mut NoObserver,
        );
        assert_eq!(
            sent.iter().any(|l| l == "prompt \"continue\""),
            withheld.is_none(),
            "{verified} {account:?}: {sent:?}"
        );
        assert!(
            sent.contains(&"prompt \"half typed\"".to_owned()),
            "{sent:?}"
        );
        assert_eq!(decision(&observations).map(|d| d.1), Some(withheld));
    }
    // `binding` asks for none of that.
    for (verified, account) in [
        (false, AccountCheck::Unchecked),
        (true, AccountCheck::Unreadable),
    ] {
        let (_, sent, _, _) = run_with_evidence(
            super::ContinueEvidence::Binding,
            verified,
            bound(),
            account,
            &mut NoObserver,
        );
        assert!(sent.contains(&"prompt \"continue\"".to_owned()), "{sent:?}");
    }
}

/// A decision that cannot be recorded stops the run: nothing more is typed.
#[test]
fn an_unrecorded_continuation_decision_types_nothing_more() {
    struct FailsOnDecision;
    impl EffectObserver for FailsOnDecision {
        fn before(&mut self, _: &Effect) -> Result<(), ObserverError> {
            Ok(())
        }
        fn after(&mut self, _: &Effect, _: Transport) -> Result<(), ObserverError> {
            Ok(())
        }
        fn observe(&mut self, observation: &Observation) -> Result<(), ObserverError> {
            match observation {
                Observation::Continuation { .. } => Err(ObserverError("journal full".into())),
                _ => Ok(()),
            }
        }
    }
    let (result, sent, _, _) = run_with_evidence(
        super::ContinueEvidence::Binding,
        true,
        Some(vec![(31, Some(words(&["codex", "resume", "S"])))]),
        AccountCheck::Matched,
        &mut FailsOnDecision,
    );
    assert!(result.is_err());
    assert!(
        !sent
            .iter()
            .any(|l| l.contains("continue") || l.contains("half typed")),
        "{sent:?}"
    );
}

/// No follow-up due is not missing evidence: the draft still goes back.
#[test]
fn a_swap_with_no_follow_up_due_still_restores_the_draft() {
    let io = FakeIo::new(CODEX_WITH_DRAFT, codex_agent());
    let (result, _, _) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        None,
        &mut NoObserver,
    );
    assert!(result.unwrap().contains("restored the half-typed prompt"));
    assert!(io.sent().contains(&"prompt \"half typed\"".to_owned()));
}

/// A run that may not restore the draft (a retry) types it back on no path,
/// the kept session's included.
#[test]
fn a_run_without_draft_restoration_never_types_the_draft() {
    let io = FakeIo::new(
        CLAUDE_WITH_DRAFT,
        Box::new(|io: &FakeIo, line: &str| {
            if line == "text \"\\r\"" && io.previous().as_deref() == Some("prompt \"/exit\"") {
                io.show(SCHEDULED);
            }
        }),
    );
    let mut target = target(AgentKind::ClaudeCode, false, true);
    target.restore_draft = false;
    let (result, log, _) = run(
        &io,
        &target,
        &claude_launch(),
        Some("continue"),
        &mut NoObserver,
    );
    assert!(matches!(result, Err(Refusal::Kept(_))));
    assert!(
        !io.sent().iter().any(|line| line.contains("half typed")),
        "{:?}",
        io.sent()
    );
    assert!(!log
        .iter()
        .any(|(effect, _)| matches!(effect.purpose, Purpose::KeptDraft | Purpose::RestoreDraft)));
}

// --- follow-up evidence ---------------------------------------------------

/// A Codex agent whose prompt hook fires the moment the follow-up's Enter
/// lands (before the transport answers), and whose turn may end at once.
fn codex_with_hook(screen_after: &'static str) -> React {
    Box::new(move |io: &FakeIo, line: &str| {
        if line.starts_with("signal TERM") {
            io.kill(AGENT);
        }
        if line == "text \"\\r\"" {
            match io.previous().as_deref() {
                Some("text \"RELAUNCH\"") => {
                    io.agent_appears_in(Duration::from_secs(1));
                    io.show(CODEX_IDLE);
                }
                Some("prompt \"continue\"") => {
                    io.hooks.borrow_mut().push(io.now.get());
                    io.show(screen_after);
                }
                _ => {}
            }
        }
    })
}

fn evidence_of(observations: &[Observation]) -> Vec<Observation> {
    observations
        .iter()
        .filter(|o| {
            matches!(
                o,
                Observation::FollowUpSent { .. } | Observation::FollowUpEvidence { .. }
            )
        })
        .cloned()
        .collect()
}

fn follow_up_run(
    io: &FakeIo,
    observer: &mut dyn EffectObserver,
) -> (Result<String, Refusal>, Vec<Observation>) {
    let target = target(AgentKind::Codex, false, false);
    io.kind.set(target.kind);
    let runner = Runner::new(io, observer);
    let verified = |_: &Target, _: Option<u32>| {
        Ok(AccountVerdict {
            check: AccountCheck::Matched,
            observed: Some("b".into()),
            source: "test",
            note: String::new(),
        })
    };
    let result = execute(
        &runner,
        &target,
        &launch(),
        "RELAUNCH",
        Some("continue"),
        &verified,
    );
    let observations = runner.observations();
    (result, observations)
}

/// A hook that beats the transport's answer, for a turn that is over before
/// the first look at the screen, still counts: the cursor was taken first.
#[test]
fn a_prompt_hook_during_the_enter_is_the_evidence() {
    let io = FakeIo::new(CODEX_IDLE, codex_with_hook(CODEX_IDLE));
    io.probe.set(true);
    let (result, observations) = follow_up_run(&io, &mut NoObserver);
    assert_eq!(
        result.unwrap(),
        "sent \"continue\" (delivered; a prompt hook followed)"
    );
    assert_eq!(
        evidence_of(&observations),
        [
            Observation::FollowUpSent {
                kept: false,
                submission: Submission::Delivered
            },
            Observation::FollowUpEvidence {
                kept: false,
                evidence: TurnEvidence::PromptHook,
                receipt: None,
            },
        ]
    );
}

/// A hook from before the follow-up is not its evidence; with nothing else
/// seen, none is claimed, and without a probe only the screen can speak.
#[test]
fn a_stale_hook_or_no_probe_is_no_hook_evidence() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent_idle_after_follow_up());
    io.probe.set(true);
    io.hooks.borrow_mut().push(Duration::ZERO);
    let (result, observations) = follow_up_run(&io, &mut NoObserver);
    assert!(result
        .unwrap()
        .contains("no prompt hook or activity seen within 20s"));
    assert!(
        evidence_of(&observations).contains(&Observation::FollowUpEvidence {
            kept: false,
            evidence: TurnEvidence::NoneSeen,
            receipt: None,
        })
    );
    // No probe: a fresh hook cannot be read, the screen's activity can.
    let io = FakeIo::new(CODEX_IDLE, codex_with_hook(CODEX_WORKING));
    let (result, _) = follow_up_run(&io, &mut NoObserver);
    assert_eq!(
        result.unwrap(),
        "sent \"continue\" (delivered; the screen shows activity)"
    );
}

fn codex_agent_idle_after_follow_up() -> React {
    Box::new(|io: &FakeIo, line: &str| {
        if line.starts_with("signal TERM") {
            io.kill(AGENT);
        }
        if line == "text \"\\r\"" && io.previous().as_deref() == Some("text \"RELAUNCH\"") {
            io.agent_appears_in(Duration::from_secs(1));
            io.show(CODEX_IDLE);
        }
    })
}

/// The transport's word and the evidence are independent: a refused Enter
/// with a hook after it is reported as both, and nothing is sent again.
#[test]
fn a_refused_enter_with_a_hook_after_it_is_not_resent() {
    let io = FakeIo::new(CODEX_IDLE, codex_with_hook(CODEX_IDLE));
    io.probe.set(true);
    io.enter_ok.set(false);
    // The relaunch's own Enter must still land.
    let (result, observations) = {
        let react_io = &io;
        react_io.enter_ok.set(true);
        let target = target(AgentKind::Codex, false, false);
        react_io.kind.set(target.kind);
        let mut observer = NoObserver;
        let runner = Runner::new(react_io, &mut observer);
        let verified = |_: &Target, _: Option<u32>| {
            // Refuse every Enter from here on: the follow-up's.
            react_io.enter_ok.set(false);
            Ok(AccountVerdict {
                check: AccountCheck::Matched,
                observed: Some("b".into()),
                source: "test",
                note: String::new(),
            })
        };
        let result = execute(
            &runner,
            &target,
            &launch(),
            "RELAUNCH",
            Some("continue"),
            &verified,
        );
        (result, runner.observations())
    };
    assert!(result
        .unwrap()
        .starts_with("the pane refused the follow-up"));
    assert_eq!(
        evidence_of(&observations),
        [
            Observation::FollowUpSent {
                kept: false,
                submission: Submission::Refused
            },
            Observation::FollowUpEvidence {
                kept: false,
                evidence: TurnEvidence::PromptHook,
                receipt: None,
            },
        ]
    );
    let prompts = io
        .sent()
        .iter()
        .filter(|line| *line == "prompt \"continue\"")
        .count();
    assert_eq!(prompts, 1);
}

/// A follow-up whose record cannot be written stops the run: no evidence
/// wait, no draft.
#[test]
fn an_unrecorded_follow_up_stops_before_the_draft() {
    struct FailsOnSent;
    impl EffectObserver for FailsOnSent {
        fn before(&mut self, _: &Effect) -> Result<(), ObserverError> {
            Ok(())
        }
        fn after(&mut self, _: &Effect, _: Transport) -> Result<(), ObserverError> {
            Ok(())
        }
        fn observe(&mut self, observation: &Observation) -> Result<(), ObserverError> {
            match observation {
                Observation::FollowUpSent { .. } => Err(ObserverError("journal full".into())),
                _ => Ok(()),
            }
        }
    }
    // Nothing would ever show up: only stopping spares the wait.
    let io = FakeIo::new(CODEX_WITH_DRAFT, codex_agent_idle_after_follow_up());
    let (result, observations) = follow_up_run(&io, &mut FailsOnSent);
    assert!(
        result.is_err()
            || result
                .as_deref()
                .is_ok_and(|n| n.contains("could not be recorded"))
    );
    assert!(
        !io.sent().iter().any(|l| l.contains("half typed")),
        "{:?}",
        io.sent()
    );
    assert!(!observations
        .iter()
        .any(|o| matches!(o, Observation::FollowUpEvidence { .. })));
    // Stopped at once: no wait for evidence that could not be kept anyway.
    assert!(io.now.get() < Duration::from_secs(20), "{:?}", io.now.get());
}

/// A kept session's follow-up is reported the same way, marked kept.
#[test]
fn a_kept_follow_up_records_the_same_evidence() {
    let io = FakeIo::new(
        CLAUDE_WITH_DRAFT,
        Box::new(|io: &FakeIo, line: &str| {
            if line == "text \"\\r\"" && io.previous().as_deref() == Some("prompt \"/exit\"") {
                io.show(SCHEDULED);
            }
        }),
    );
    let target = target(AgentKind::ClaudeCode, false, true);
    io.kind.set(target.kind);
    let mut observer = NoObserver;
    let runner = Runner::new(&io, &mut observer);
    let verified = |_: &Target, _: Option<u32>| unreachable!("a kept session is not relaunched");
    let result = execute(
        &runner,
        &target,
        &claude_launch(),
        "RELAUNCH",
        Some("continue"),
        &verified,
    );
    assert!(matches!(result, Err(Refusal::Kept(_))));
    let seen = evidence_of(&runner.observations());
    assert_eq!(
        seen[0],
        Observation::FollowUpSent {
            kept: true,
            submission: Submission::Delivered
        }
    );
    assert!(matches!(
        seen[1],
        Observation::FollowUpEvidence { kept: true, .. }
    ));
}

/// A startup dialog is answered only for the relaunch bound to its
/// conversation: with no such process, nothing is typed into it.
#[test]
fn a_startup_dialog_of_an_unbound_relaunch_is_not_answered() {
    const TRUST: &str =
        "  Do you trust this folder? Trust this folder to continue.\n› 1. Trust and continue\n  2. Quit\n  enter continue · esc quit\n";
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(TRUST);
            }
        }),
    );
    *io.argvs.borrow_mut() = Some(vec![(31, Some(words(&["codex", "resume", "other"])))]);
    let (result, log, _) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut NoObserver,
    );
    assert!(result.is_err(), "{result:?}");
    assert!(!log
        .iter()
        .any(|(effect, _)| effect.purpose == Purpose::StartupDialog));
}

#[test]
fn swap_dismisses_the_announcement_and_reports_it() {
    const ANNOUNCEMENT: &str = "Autocompact now defaults to 400k tokens\n\
        ❯ Apply\n  Keep\nEnter to confirm · Esc to cancel";
    let io = FakeIo::new(
        CLAUDE_IDLE,
        Box::new(|io, line| match (line, io.previous().as_deref()) {
            ("text \"\\r\"", Some(EXIT)) => {
                io.kill(AGENT);
                io.kill(WRAPPER);
                io.show("$ ");
            }
            ("text \"\\r\"", Some("text \"RELAUNCH\"")) => {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(ANNOUNCEMENT);
            }
            (ESC, _) => io.show(CLAUDE_IDLE),
            _ => {}
        }),
    );
    let (result, log, _) = run(
        &io,
        &target(AgentKind::ClaudeCode, false, false),
        &claude_launch(),
        None,
        &mut NoObserver,
    );
    assert_eq!(result.unwrap(), "resumed (dismissed announcement)");
    let keys: Vec<_> = log
        .iter()
        .filter(|(effect, _)| effect.purpose == Purpose::StartupDialog)
        .map(|(effect, _)| &effect.op)
        .collect();
    assert_eq!(keys, [&Op::Key(Key::Esc)]);
}

/// Bypass mode is accepted only when the stopped agent ran with it AND the
/// relaunch bound to the conversation does too, both read from their own
/// arguments.
#[test]
fn bypass_mode_is_accepted_only_when_both_processes_run_with_it() {
    const BYPASS: &str = " WARNING: Claude Code running in Bypass Permissions mode\n \
        ❯ No, exit\n   Yes, I accept\n Enter to confirm · Esc to cancel\n";
    let swap = |ran_with: bool, relaunched: &[&str]| {
        let io = FakeIo::new(
            CODEX_IDLE,
            Box::new(|io: &FakeIo, line: &str| {
                if line.starts_with("signal TERM") {
                    io.kill(AGENT);
                }
                if line == "text \"\\r\""
                    && io
                        .previous()
                        .is_some_and(|typed| typed.contains("RELAUNCH"))
                {
                    io.agent_appears_in(Duration::from_secs(1));
                    io.show(BYPASS);
                }
            }),
        );
        *io.argvs.borrow_mut() = Some(vec![(31, Some(words(relaunched)))]);
        let mut target = target(AgentKind::Codex, false, false);
        target.kind = AgentKind::ClaudeCode;
        target.ran_with_bypass = ran_with;
        let (_, log, _) = run(&io, &target, &launch(), None, &mut NoObserver);
        log.iter()
            .any(|(effect, _)| effect.purpose == Purpose::StartupDialog)
    };
    let with = ["claude", "--dangerously-skip-permissions", "--resume", "S"];
    let without = ["claude", "--resume", "S"];
    assert!(swap(true, &with));
    assert!(!swap(false, &with));
    assert!(!swap(true, &without));
}

mod preflight_tests {
    use super::super::io::PathFacts;
    use super::super::preflight::{Prerequisites, Stage, Verdict};
    use super::*;

    fn file(executable: bool, interpreter: Option<&str>) -> PathFacts {
        PathFacts::File {
            executable,
            interpreter: interpreter.map(str::to_owned),
        }
    }

    fn with(target: &mut Target, prerequisites: Prerequisites) {
        target.prerequisites = Prerequisites {
            respawn_shell: target.prerequisites.respawn_shell.clone(),
            ..prerequisites
        };
    }

    /// A refused preflight: failed, its reason given, and nothing at all
    /// done to the pane: no key, no signal, not even keeping it open.
    fn refused(io: &FakeIo, target: &Target, why: &str) {
        let (result, log, halted) = run(io, target, &launch(), None, &mut NoObserver);
        let Err(Refusal::Failed(note)) = result else {
            panic!("a missing prerequisite must refuse, got {result:?}");
        };
        assert!(note.starts_with("preflight_failed:"), "{note}");
        assert!(note.contains(why), "{note}");
        assert!(io.sent().is_empty(), "{:?}", io.sent());
        assert!(log.is_empty());
        assert!(halted.is_none());
    }

    fn env_file(path: &str, digest: Option<&str>) -> Prerequisites {
        Prerequisites {
            programs: vec![
                (Stage::Shell, "sh".into()),
                (Stage::Provider, "codex".into()),
            ],
            env_file: Some((path.into(), digest.map(str::to_owned))),
            respawn_shell: None,
            account: None,
        }
    }

    #[test]
    fn a_missing_or_changed_env_file_refuses_before_anything() {
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        io.paths
            .borrow_mut()
            .insert("/acct/env".into(), PathFacts::Missing);
        let mut target = target(AgentKind::Codex, false, false);
        with(&mut target, env_file("/acct/env", Some("aa")));
        refused(&io, &target, "env_file /acct/env: it is gone");
        // There, but not the file the swap was planned with.
        io.paths
            .borrow_mut()
            .insert("/acct/env".into(), file(false, None));
        io.digests
            .borrow_mut()
            .insert("/acct/env".into(), "bb".into());
        refused(&io, &target, "changed since the relaunch was built");
        // Put back as planned: the same target goes through.
        io.digests
            .borrow_mut()
            .insert("/acct/env".into(), "aa".into());
        let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn a_directory_that_is_gone_refuses_before_anything() {
        // A typed line runs where the pane's shell is now.
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        *io.shell_cwd.borrow_mut() = Some(super::super::io::ShellCwd {
            path: "/gone (deleted)".into(),
            removed: true,
        });
        refused(
            &io,
            &target(AgentKind::Codex, false, false),
            "cwd /gone (deleted): the pane's shell is in a directory that was removed",
        );
        // A respawn starts where it is told to.
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        io.paths
            .borrow_mut()
            .insert("/work".into(), PathFacts::Missing);
        refused(&io, &target(AgentKind::Codex, true, false), "cwd /work");
    }

    #[test]
    fn a_respawn_runs_through_the_shell_it_checked() {
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        io.paths
            .borrow_mut()
            .insert("/bin/sh".into(), PathFacts::Missing);
        refused(
            &io,
            &target(AgentKind::Codex, true, false),
            "respawn_shell /bin/sh",
        );
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        io.paths
            .borrow_mut()
            .insert("/opt/zsh".into(), file(true, None));
        io.pane_pid.set(None);
        let mut target = target(AgentKind::Codex, true, false);
        target.prerequisites.respawn_shell = Some("/opt/zsh".into());
        let _ = run(&io, &target, &launch(), None, &mut NoObserver);
        let respawned = io.respawned.borrow();
        assert_eq!(respawned.len(), 1);
        assert!(respawned[0].contains("/opt/zsh"), "{respawned:?}");
    }

    /// A FIFO or device where a file should be is refused, never read.
    #[test]
    fn a_path_that_is_not_a_regular_file_is_refused() {
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        io.paths
            .borrow_mut()
            .insert("/acct/env".into(), PathFacts::Other);
        let mut target = target(AgentKind::Codex, false, false);
        with(&mut target, env_file("/acct/env", None));
        refused(&io, &target, "not a regular file");
    }

    #[test]
    fn a_program_named_by_path_must_run_with_its_interpreter() {
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        io.paths
            .borrow_mut()
            .insert("/tools/codex".into(), file(true, Some("/usr/bin/node")));
        io.paths
            .borrow_mut()
            .insert("/usr/bin/node".into(), PathFacts::Missing);
        let mut target = target(AgentKind::Codex, false, false);
        with(
            &mut target,
            Prerequisites {
                programs: vec![(Stage::Provider, "/tools/codex".into())],
                ..Prerequisites::default()
            },
        );
        refused(&io, &target, "interpreter /usr/bin/node cannot run");
        io.paths
            .borrow_mut()
            .insert("/tools/codex".into(), file(false, None));
        refused(&io, &target, "not executable");
    }

    /// What is found through the pane's own PATH is not certified, and not
    /// refused: it is recorded as unknown and the swap goes on as before.
    #[test]
    fn a_program_found_on_the_pane_path_is_unknown_not_refused() {
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        let mut target = target(AgentKind::Codex, false, false);
        with(
            &mut target,
            Prerequisites {
                programs: vec![
                    (Stage::Wrapper, "aas".into()),
                    (Stage::Provider, "codex".into()),
                ],
                ..Prerequisites::default()
            },
        );
        let mut observer = NoObserver;
        let runner = Runner::new(&io, &mut observer);
        let verified = |_: &Target, _: Option<u32>| {
            Ok(AccountVerdict {
                check: AccountCheck::Matched,
                observed: Some("b".into()),
                source: "test",
                note: String::new(),
            })
        };
        execute(&runner, &target, &launch(), "RELAUNCH", None, &verified).unwrap();
        let observations = runner.observations();
        let Observation::Preflight { checks } = &observations[0] else {
            panic!("no preflight first: {observations:?}");
        };
        let verdicts: Vec<_> = checks
            .iter()
            .map(|check| (check.name.as_str(), check.verdict))
            .collect();
        assert_eq!(
            verdicts,
            [
                ("cwd", Verdict::Unknown),
                ("wrapper", Verdict::Unknown),
                ("provider", Verdict::Unknown),
            ]
        );
    }

    /// A preflight that cannot be journalled stops everything, too.
    #[test]
    fn an_unrecorded_preflight_does_nothing() {
        struct NoPreflight;
        impl EffectObserver for NoPreflight {
            fn before(&mut self, _: &Effect) -> Result<(), ObserverError> {
                Ok(())
            }
            fn after(&mut self, _: &Effect, _: Transport) -> Result<(), ObserverError> {
                Ok(())
            }
            fn observe(&mut self, observation: &Observation) -> Result<(), ObserverError> {
                match observation {
                    Observation::Preflight { .. } => Err(ObserverError("journal full".into())),
                    _ => Ok(()),
                }
            }
        }
        let io = FakeIo::new(CODEX_IDLE, codex_agent());
        let (result, log, halted) = run(
            &io,
            &target(AgentKind::Codex, true, false),
            &launch(),
            None,
            &mut NoPreflight,
        );
        assert!(result.is_err());
        assert!(halted.is_some());
        assert!(io.sent().is_empty(), "{:?}", io.sent());
        assert!(log.is_empty());
    }
}

/// `[swap] relaunch = "respawn"`: a pane with its shell is respawned with
/// the relaunch and its launch id, a shell kept after it; nothing is typed
/// into the pane but the follow-up.
#[test]
fn a_shell_pane_is_respawned_with_its_launch_id_when_asked() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "respawn" {
                io.agent_appears_in(Duration::from_secs(1));
            }
            if line == "text \"\\r\"" && io.previous().as_deref() == Some("prompt \"continue\"") {
                io.show(CODEX_WORKING);
            }
        }),
    );
    let mut target = target(AgentKind::Codex, false, false);
    target.respawn_shell_pane = true;
    target.launch_id = Some("L-1".into());
    let (result, _, _) = run(&io, &target, &launch(), Some("continue"), &mut NoObserver);
    result.unwrap();
    assert_eq!(
        io.sent(),
        [
            "remain true",
            "signal TERM [10]",
            "respawn",
            "remain false",
            "prompt \"continue\"",
            "text \"\\r\"",
        ]
    );
    assert_eq!(
        io.respawned.borrow().as_slice(),
        ["env TEND_SWAP_LAUNCH_ID=L-1 /bin/sh -lic 'RELAUNCH; exec /bin/sh -l'"]
    );
}

/// A respawned pane whose relaunch exits before its conversation is ready
/// (seen live: `aas e` refused an expired credential) keeps its pane open
/// with what it printed, rather than closing it with the agent.
#[test]
fn a_relaunch_that_exits_during_readiness_keeps_its_pane() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "respawn" {
                io.agent_appears_in(Duration::from_secs(1));
                io.agent_until
                    .set(Some(io.now.get() + Duration::from_secs(2)));
                io.show("✗ Cannot run e-effie@codex: access token is still expired\n");
            }
        }),
    );
    let (result, _, _) = run(
        &io,
        &target(AgentKind::Codex, true, false),
        &launch(),
        Some("continue"),
        &mut NoObserver,
    );
    let Err(Refusal::Failed(note)) = result else {
        panic!("a relaunch that exits must fail");
    };
    assert!(
        note.contains("exited before its conversation was ready"),
        "{note}"
    );
    assert!(
        note.ends_with("the pane is kept open so its output can be read"),
        "{note}"
    );
    assert_eq!(io.sent(), ["remain true", "signal TERM [10]", "respawn"]);
}

/// A respawned shell pane whose agent never starts is kept open with its
/// output, like a direct one.
#[test]
fn a_shell_pane_whose_respawn_fails_is_kept_open() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
        }),
    );
    let mut target = target(AgentKind::Codex, false, false);
    target.respawn_shell_pane = true;
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    let Err(Refusal::Failed(note)) = result else {
        panic!("an agent that never appears must fail");
    };
    assert!(note.contains("kept open"), "{note}");
    assert_eq!(io.sent(), ["remain true", "signal TERM [10]", "respawn"]);
}

/// The typed relaunch exports the launch id through `env`.
#[test]
fn a_typed_relaunch_carries_its_launch_id() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\""
                && io.previous().as_deref() == Some("text \"env TEND_SWAP_LAUNCH_ID=L-2 RELAUNCH\"")
            {
                io.agent_appears_in(Duration::from_secs(1));
            }
        }),
    );
    let mut target = target(AgentKind::Codex, false, false);
    target.launch_id = Some("L-2".into());
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    result.unwrap();
    assert_eq!(
        io.sent(),
        [
            "signal TERM [10]",
            "text \"env TEND_SWAP_LAUNCH_ID=L-2 RELAUNCH\"",
            "text \"\\r\"",
        ]
    );
}

/// A follow-up registered with the daemon before it is typed: the hook that
/// reports it is tend's receipt for it, and one that is not still counts as
/// a prompt hook, as before.
#[test]
fn a_registered_follow_up_reports_its_receipt() {
    for registered_hook in [true, false] {
        let io = FakeIo::new(CODEX_IDLE, codex_with_hook(CODEX_IDLE));
        io.probe.set(true);
        io.registers.set(true);
        io.hook_is_registered.set(registered_hook);
        let (result, observations) = follow_up_run(&io, &mut NoObserver);
        result.unwrap();
        assert_eq!(
            evidence_of(&observations)[1],
            Observation::FollowUpEvidence {
                kept: false,
                evidence: TurnEvidence::PromptHook,
                receipt: Some(registered_hook),
            }
        );
        assert!(io.forgotten.borrow().is_empty());
    }
}

/// A registered follow-up whose Enter did not land is forgotten again, and
/// no receipt is claimed for it.
#[test]
fn an_unsubmitted_registered_follow_up_is_forgotten() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
            }
            // The relaunch's Enter lands; the follow-up's is refused.
            if line == "prompt \"continue\"" {
                io.enter_ok.set(false);
            }
        }),
    );
    io.probe.set(true);
    io.registers.set(true);
    let (result, observations) = follow_up_run(&io, &mut NoObserver);
    result.unwrap();
    assert_eq!(io.forgotten.borrow().as_slice(), [7]);
    assert_eq!(
        evidence_of(&observations),
        [
            Observation::FollowUpSent {
                kept: false,
                submission: Submission::Refused
            },
            Observation::FollowUpEvidence {
                kept: false,
                evidence: TurnEvidence::NoneSeen,
                receipt: None,
            },
        ]
    );
}

/// A registered follow-up still waiting for its own hook keeps a prompt
/// hook of the conversation that arrived meanwhile, whatever ends the wait:
/// the screen's grace, or the deadline.
#[test]
fn a_prompt_hook_seen_while_waiting_for_the_receipt_is_kept() {
    for (screen, hook_after) in [
        (CODEX_WORKING, Duration::from_secs(2)),
        (CODEX_IDLE, Duration::from_millis(19_600)),
    ] {
        let io = FakeIo::new(
            CODEX_IDLE,
            Box::new(move |io: &FakeIo, line: &str| {
                if line.starts_with("signal TERM") {
                    io.kill(AGENT);
                }
                if line == "text \"\\r\"" {
                    match io.previous().as_deref() {
                        Some("text \"RELAUNCH\"") => {
                            io.agent_appears_in(Duration::from_secs(1));
                        }
                        Some("prompt \"continue\"") => {
                            io.hooks.borrow_mut().push(io.now.get() + hook_after);
                            io.show(screen);
                        }
                        _ => {}
                    }
                }
            }),
        );
        io.probe.set(true);
        io.registers.set(true);
        let (result, observations) = follow_up_run(&io, &mut NoObserver);
        result.unwrap();
        assert_eq!(
            evidence_of(&observations)[1],
            Observation::FollowUpEvidence {
                kept: false,
                evidence: TurnEvidence::PromptHook,
                receipt: Some(false),
            },
            "{hook_after:?}"
        );
    }
}

/// A relaunched Codex that stops on "Hooks need review" is never answered:
/// the swap ends with a named outcome naming the pane, and nothing is typed
/// into it after the relaunch.
#[test]
fn a_relaunch_waiting_on_the_hook_review_ends_with_a_named_outcome() {
    const REVIEW: &str = "  Hooks need review\n  6 hooks are new or changed.\n  Hooks can run outside the\n  sandbox after you trust\n  them.\n› 1. Review hooks\n  2. Trust all and continue\n  3. Continue without trusting\n     (hooks won't run)\n  enter confirm · esc skip";
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(REVIEW);
            }
        }),
    );
    let (result, _, _) = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        Some("continue"),
        &mut NoObserver,
    );
    let Err(Refusal::Failed(note)) = result else {
        panic!("a hook review must end the swap");
    };
    assert!(note.starts_with(super::HOOK_REVIEW_PENDING), "{note}");
    assert!(note.contains("pane %1"), "{note}");
    assert_eq!(
        io.sent(),
        ["signal TERM [10]", "text \"RELAUNCH\"", "text \"\\r\""]
    );
}

fn held_homes(name: &str) -> crate::home_gate::HeldHomes {
    let key =
        crate::home_gate::HomeKey::unknown(&format!("executor-{name}-{}", std::process::id()));
    crate::home_gate::try_acquire_all(&key, &key, "%1").expect("a home of this test's own")
}

/// A prompt already on screen when the relaunch is typed may be the old
/// agent's: the relaunch's home is kept through readiness, never let go on
/// it, and goes when the run ends.
#[test]
fn an_old_prompt_on_screen_keeps_the_home_until_readiness_ends() {
    // The old prompt stays on screen until the relaunch draws its own.
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
            }
        }),
    );
    *io.launch_mark.borrow_mut() = Some("L1".into());
    let homes = held_homes("stale");
    *io.watched.borrow_mut() = Some(homes.clone());
    let mut target = target(AgentKind::Codex, false, false);
    target.launch_id = Some("L1".into());
    target.homes = homes.clone();
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
    let seen = io.held_at_capture.borrow().clone();
    let after_relaunch = seen.iter().skip_while(|held| **held).count();
    assert_eq!(after_relaunch, 0, "held at every capture: {seen:?}");
    assert!(!homes.holding(), "and let go when the run ended");
}

/// A relaunch that draws its own prompt on a cleared screen, bound to this
/// launch's id, lets its home go there, before readiness has ended.
#[test]
fn a_fresh_prompt_of_this_launch_lets_the_home_go_before_readiness_ends() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
                // The old agent is gone: its screen with it.
                io.show("$ ");
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(CODEX_IDLE);
            }
        }),
    );
    *io.launch_mark.borrow_mut() = Some("L1".into());
    let homes = held_homes("fresh");
    *io.watched.borrow_mut() = Some(homes.clone());
    let mut first = target(AgentKind::Codex, false, false);
    first.launch_id = Some("L1".into());
    first.homes = homes.clone();
    let (result, _, _) = run(&io, &first, &launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
    let seen = io.held_at_capture.borrow().clone();
    assert!(
        seen.iter().any(|held| !held) && seen.last() == Some(&false),
        "let go during readiness: {seen:?}"
    );
    // A second launch's id on the process is not this one's.
    let other = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
                io.show("$ ");
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(CODEX_IDLE);
            }
        }),
    );
    *other.launch_mark.borrow_mut() = Some("someone-else".into());
    let homes = held_homes("other-launch");
    *other.watched.borrow_mut() = Some(homes.clone());
    let mut second = target(AgentKind::Codex, false, false);
    second.launch_id = Some("L1".into());
    second.homes = homes;
    let _ = run(&other, &second, &launch(), None, &mut NoObserver);
    let seen = other.held_at_capture.borrow().clone();
    assert!(
        seen.iter().rev().skip(1).all(|held| *held),
        "another launch never lets it go early: {seen:?}"
    );
}

/// A screen that could not be read when the relaunch was typed may have
/// shown the old prompt: the home is kept, even for a correctly marked
/// relaunch, until readiness ends.
#[test]
fn an_unreadable_screen_before_the_relaunch_keeps_the_home_until_readiness_ends() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
                // The capture taken before the relaunch fails; the old prompt stays.
                io.blind.set(1);
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
            }
        }),
    );
    *io.launch_mark.borrow_mut() = Some("L1".into());
    let homes = held_homes("blind");
    *io.watched.borrow_mut() = Some(homes.clone());
    let mut blind = target(AgentKind::Codex, false, false);
    blind.launch_id = Some("L1".into());
    blind.homes = homes.clone();
    let (result, _, _) = run(&io, &blind, &launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
    let seen = io.held_at_capture.borrow().clone();
    assert!(
        seen.iter().all(|held| *held),
        "held at every capture: {seen:?}"
    );
    assert!(!homes.holding());
}

/// When (virtual time) each line was typed, for tests of the waits between
/// keys.
type Typed = std::rc::Rc<RefCell<Vec<(String, Duration)>>>;

fn typed_at(typed: &Typed, key: &str) -> Duration {
    typed
        .borrow()
        .iter()
        .find(|(line, _)| line == key)
        .map_or_else(
            || panic!("{key} never typed: {:?}", typed.borrow()),
            |(_, at)| *at,
        )
}

const ESC: &str = "text \"\\u{1b}\"";
const CTRL_C: &str = "text \"\\u{3}\"";
const EXIT: &str = "prompt \"/exit\"";
const CLAUDE_BUSY: &str = "✻ Thinking… (3s · esc to interrupt)\n❯ \n  ⏵⏵ auto mode on\n";
const CLAUDE_IDLE: &str = "❯ \n  ⏵⏵ auto mode on\n";

/// A busy Claude that answers Esc and Ctrl-C on screen as the real one does
/// (or, with `answers` false, shows nothing for them), and exits on `/exit`.
fn keyed_claude(typed: &Typed, answers: bool) -> FakeIo {
    let seen = typed.clone();
    FakeIo::new(
        CLAUDE_BUSY,
        Box::new(move |io: &FakeIo, line: &str| {
            seen.borrow_mut().push((line.to_owned(), io.now.get()));
            match line {
                ESC if answers => io.show(&format!("Interrupted by user\n{CLAUDE_IDLE}")),
                CTRL_C if answers => io.show(
                    "Interrupted by user\n❯ \n  Press Ctrl-C again to exit\n  ⏵⏵ auto mode on\n",
                ),
                "text \"\\r\"" if io.previous().as_deref() == Some(EXIT) => {
                    io.kill(AGENT);
                    io.kill(WRAPPER);
                    io.show("$ ");
                }
                _ => {}
            }
        }),
    )
}

/// Each key that must be read before the next goes once the screen shows it
/// read: the turn stopped after Esc, Claude's answer to Ctrl-C.
#[test]
fn claude_keys_follow_each_other_once_the_screen_shows_them_read() {
    let typed = Typed::default();
    let io = keyed_claude(&typed, true);
    let _ = run(
        &io,
        &target(AgentKind::ClaudeCode, false, true),
        &claude_launch(),
        None,
        &mut NoObserver,
    );
    let (esc, ctrl_c, exit) = (
        typed_at(&typed, ESC),
        typed_at(&typed, CTRL_C),
        typed_at(&typed, EXIT),
    );
    assert!(ctrl_c > esc && ctrl_c.saturating_sub(esc) < super::INTERRUPT_SETTLE);
    assert!(exit > ctrl_c && exit.saturating_sub(ctrl_c) < super::CLEAR_SETTLE);
}

/// A screen that never shows the keys read waits the old full pauses.
#[test]
fn keys_the_screen_never_shows_read_wait_the_full_ceilings() {
    let typed = Typed::default();
    let io = keyed_claude(&typed, false);
    let _ = run(
        &io,
        &target(AgentKind::ClaudeCode, false, true),
        &claude_launch(),
        None,
        &mut NoObserver,
    );
    let (esc, ctrl_c, exit) = (
        typed_at(&typed, ESC),
        typed_at(&typed, CTRL_C),
        typed_at(&typed, EXIT),
    );
    assert!(ctrl_c.saturating_sub(esc) >= super::INTERRUPT_SETTLE);
    assert!(exit.saturating_sub(ctrl_c) >= super::CLEAR_SETTLE);
}

/// Unrelated output (a timer, a status line) is not the key read; nor is
/// any screen when the one before the key could not be read.
#[test]
fn unrelated_output_or_an_unreadable_screen_is_not_a_key_read() {
    let typed = Typed::default();
    let seen = typed.clone();
    let io = FakeIo::new(
        CLAUDE_BUSY,
        Box::new(move |io: &FakeIo, line: &str| {
            seen.borrow_mut().push((line.to_owned(), io.now.get()));
            match line {
                // The spinner ticks on; the key has not been read yet.
                ESC => io.show("✻ Thinking… (4s · esc to interrupt)\n❯ \n  ⏵⏵ auto mode on\n"),
                CTRL_C => io.show("✻ Thinking… (5s · esc to interrupt)\n❯ \n"),
                "text \"\\r\"" if io.previous().as_deref() == Some(EXIT) => {
                    io.kill(AGENT);
                    io.kill(WRAPPER);
                }
                _ => {}
            }
        }),
    );
    let _ = run(
        &io,
        &target(AgentKind::ClaudeCode, false, true),
        &claude_launch(),
        None,
        &mut NoObserver,
    );
    assert!(
        typed_at(&typed, CTRL_C).saturating_sub(typed_at(&typed, ESC)) >= super::INTERRUPT_SETTLE
    );
    assert!(typed_at(&typed, EXIT).saturating_sub(typed_at(&typed, CTRL_C)) >= super::CLEAR_SETTLE);

    // The screen before Ctrl-C cannot be read: Claude's answer, when it
    // comes, cannot be told from what was there.
    assert!(!super::clear_read(
        None,
        "❯ \n  Press Ctrl-C again to exit\n  ⏵⏵ auto mode on\n",
        AgentKind::ClaudeCode
    ));
    assert!(!super::interrupt_read(None, CLAUDE_IDLE));
    // A partial redraw without the prompt's rules is not the draft gone.
    assert!(!super::clear_read(
        Some(CLAUDE_WITH_DRAFT),
        "❯ half typed\n──────────\n  ⏵⏵ auto mode on\n",
        AgentKind::ClaudeCode
    ));
    assert!(!super::clear_read(
        Some(CLAUDE_WITH_DRAFT),
        "──────────\n  ⏵⏵ auto mode on\n",
        AgentKind::ClaudeCode
    ));
    // Rules with nothing, or only blanks, between them: no prompt seen.
    for blank in [
        "──────────\n──────────\n  ⏵⏵ auto mode on\n",
        "──────────\n   \n──────────\n  ⏵⏵ auto mode on\n",
    ] {
        assert!(
            !super::clear_read(Some(CLAUDE_WITH_DRAFT), blank, AgentKind::ClaudeCode),
            "{blank:?}"
        );
    }
    // A draft that was there and is gone is the key read.
    assert!(super::clear_read(
        Some(CLAUDE_WITH_DRAFT),
        "──────────\n❯ \n──────────\n  ⏵⏵ auto mode on\n",
        AgentKind::ClaudeCode
    ));
}

/// How long (virtual time) a Codex swap typed into its shell takes from
/// the agent's exit to the relaunch, with the pane's foreground process
/// `foreground` from `from` after the start.
fn relaunch_delay(foreground: Option<(&str, Duration)>, screen_moves: bool) -> Duration {
    let typed = Typed::default();
    let seen = typed.clone();
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(move |io: &FakeIo, line: &str| {
            seen.borrow_mut().push((line.to_owned(), io.now.get()));
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
                if screen_moves {
                    io.show("$ ");
                }
            }
            if line == "text \"\\r\""
                && io
                    .previous()
                    .is_some_and(|typed| typed.contains("RELAUNCH"))
            {
                io.agent_appears_in(Duration::from_secs(1));
            }
        }),
    );
    *io.foreground.borrow_mut() = foreground.map(|(command, from)| (command.to_owned(), from));
    let _ = run(
        &io,
        &target(AgentKind::Codex, false, false),
        &launch(),
        None,
        &mut NoObserver,
    );
    typed_at(&typed, "text \"RELAUNCH\"").saturating_sub(typed_at(&typed, "signal TERM [10]"))
}

/// The relaunch is typed once the shell is the pane's foreground process
/// and its screen has held still; never on a still screen alone.
#[test]
fn the_relaunch_waits_for_the_shell_in_the_foreground() {
    let ready = relaunch_delay(Some(("zsh", Duration::ZERO)), true);
    assert!(
        ready >= super::SHELL_QUIET && ready < super::SHELL_SETTLE,
        "a shell in front: {ready:?}"
    );
    // The old screen stays still, but the shell is not in front yet: the
    // relaunch waits for it.
    let late = relaunch_delay(Some(("zsh", Duration::from_millis(450))), false);
    assert!(
        late >= Duration::from_millis(450) + super::SHELL_QUIET,
        "{late:?}"
    );
    // The agent still in front, or nothing readable: the whole ceiling.
    assert!(relaunch_delay(Some(("node", Duration::ZERO)), true) >= super::SHELL_SETTLE);
    assert!(relaunch_delay(None, true) >= super::SHELL_SETTLE);
}

/// The journal keeps a readiness's why in tend's own words: an open
/// question's screen line is kept as its kind only.
#[test]
fn a_readiness_why_never_quotes_the_screen() {
    assert_eq!(
        super::blocked_why("a dialog is waiting for an answer (Delete ~/secret? y/n)"),
        "open_question"
    );
    assert_eq!(
        super::blocked_why("another app still owns this conversation"),
        "another app still owns this conversation"
    );
    assert_eq!(super::unsettled_why(None), "screen_unreadable");
    assert_eq!(super::unsettled_why(Some("  \n")), "screen_empty");
    assert_eq!(super::unsettled_why(Some("loading…\n")), "no_agent_prompt");
    assert_eq!(super::unsettled_why(Some(CODEX_IDLE)), "never_quiet");
}

/// An unsettled readiness is explained by the last screen the wait judged
/// (here one that never showed the agent's prompt), not by a capture taken
/// after the wait.
#[test]
fn an_unsettled_readiness_is_explained_by_the_screen_it_judged() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\"" {
                io.agent_appears_in(Duration::from_secs(1));
                io.show("loading…\n");
            }
        }),
    );
    let mut observer = NoObserver;
    let runner = Runner::new(&io, &mut observer);
    let verified = |_: &Target, _: Option<u32>| -> Result<AccountVerdict, AccountVerdict> {
        unreachable!("never verified: readiness fails first")
    };
    let _ = execute(
        &runner,
        &target(AgentKind::Codex, false, false),
        &launch(),
        "RELAUNCH",
        None,
        &verified,
    );
    let why = runner.observations().into_iter().find_map(|o| match o {
        Observation::Readiness { why, .. } => Some(why),
        _ => None,
    });
    assert_eq!(why, Some(Some("no_agent_prompt".to_owned())));
}

/// Captured on jiun-mini (%22): Codex stopped by its usage limit.
const CODEX_CAPPED: &str = "\
■ You've hit your usage limit. Try again at 4:32 PM.

›

  ? for shortcuts
";

fn account_check(account: &str) -> super::AccountCheck {
    super::AccountCheck {
        account: account.into(),
        program: "/opt/bin/aas".into(),
        args: vec![],
        env: vec![],
        cwd: None,
    }
}

/// An account `aas` cannot start fails the swap before anything is done
/// to the agent: no key, no signal, the pane not even kept open.
#[test]
fn an_account_that_cannot_start_is_refused_before_the_stop() {
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    *io.account_refusal.borrow_mut() =
        Some("✗ Cannot run e-effie@codex: access token is still expired".into());
    let mut target = target(AgentKind::Codex, false, false);
    target.prerequisites.account = Some(account_check("e-effie@codex"));
    let (result, log, halted) = run(&io, &target, &launch(), Some("continue"), &mut NoObserver);
    let Err(Refusal::Failed(note)) = result else {
        panic!("an account that cannot start must refuse, got {result:?}");
    };
    assert!(note.starts_with("preflight_failed:"), "{note}");
    assert!(note.contains("access token is still expired"), "{note}");
    assert_eq!(io.sent(), ["account e-effie@codex"]);
    assert!(log.is_empty());
    assert!(halted.is_none());

    // One that can is asked once and the swap goes on.
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        io.sent()[..2],
        ["account e-effie@codex", "signal TERM [10]"]
    );
}

/// The swap planned on what the screen showed; if it shows something else
/// by the time of the stop (the agent was answered, a turn started), the
/// agent is left alone.
#[test]
fn a_screen_that_changed_since_planning_is_left_alone() {
    let io = FakeIo::new(CODEX_WORKING, codex_agent());
    let mut target = target(AgentKind::Codex, false, false);
    target.screen = Some(super::ScreenBasis::Stop(super::ScreenStop::Limited));
    let (result, log, _) = run(&io, &target, &launch(), Some("continue"), &mut NoObserver);
    let Err(Refusal::Kept(note)) = result else {
        panic!("a changed screen must keep the agent, got {result:?}");
    };
    assert!(note.starts_with("screen_changed:"), "{note}");
    assert!(io.sent().is_empty(), "{:?}", io.sent());
    assert!(log.is_empty());

    let io = FakeIo::new(CODEX_CAPPED, codex_agent());
    let (result, _, _) = run(&io, &target, &launch(), Some("continue"), &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
}

/// A conversation that comes back on its limit banner (the cap no hook saw)
/// is sent the capped follow-up although none was planned; one that comes
/// back at an ordinary prompt is not.
#[test]
fn a_conversation_resumed_on_its_limit_banner_is_continued() {
    let capped_on_resume = || -> React {
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "text \"\\r\"" {
                match io.previous().as_deref() {
                    Some("text \"RELAUNCH\"") => {
                        io.agent_appears_in(Duration::from_secs(1));
                        io.show(CODEX_CAPPED);
                    }
                    Some("prompt \"continue\"") => io.show(CODEX_WORKING),
                    _ => {}
                }
            }
        })
    };
    let mut target = target(AgentKind::Codex, false, false);
    target.continue_limited = Some("continue".into());
    let io = FakeIo::new(CODEX_IDLE, capped_on_resume());
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
    assert!(
        io.sent().iter().any(|op| op == "prompt \"continue\""),
        "{:?}",
        io.sent()
    );
    assert!(target.resumed_capped.get());

    let target = {
        let mut target = super::executor_tests::target(AgentKind::Codex, false, false);
        target.continue_limited = Some("continue".into());
        target
    };
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
    assert!(
        !io.sent().iter().any(|op| op.starts_with("prompt")),
        "{:?}",
        io.sent()
    );
    assert!(!target.resumed_capped.get());
}

/// The account check can outlast a turn's start: an agent planned idle
/// that is mid-turn once it passes is left alone.
#[test]
fn a_turn_started_during_the_account_check_is_left_alone() {
    let io = FakeIo::new(CODEX_WORKING, codex_agent());
    let mut target = target(AgentKind::Codex, false, false);
    target.prerequisites.account = Some(account_check("e-effie@codex"));
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    let Err(Refusal::Kept(note)) = result else {
        panic!("a turn started meanwhile must keep the agent, got {result:?}");
    };
    assert!(note.starts_with("turn_started:"), "{note}");
    assert_eq!(io.sent(), ["account e-effie@codex"]);
    // A screen it cannot read, or a question on it, is no evidence of rest.
    let question = "Would you like to run the following command?\n\n  $ ls\n\n› 1. Yes, proceed\n  2. No\n\n  Press enter to confirm or esc to cancel\n";
    for (screen, blind) in [(CODEX_IDLE, 1), (question, 0), ("", 0), ("~ $ \n", 0)] {
        let io = FakeIo::new(screen, codex_agent());
        io.blind.set(blind);
        let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
        assert!(
            matches!(&result, Err(Refusal::Kept(note)) if note.starts_with("turn_started")),
            "{result:?}"
        );
    }
    // `--force` takes it whatever it is doing, planned idle or not.
    let io = FakeIo::new(CODEX_WORKING, codex_agent());
    let mut forced = super::executor_tests::target(AgentKind::Codex, false, false);
    forced.force = true;
    forced.prerequisites.account = Some(account_check("e-effie@codex"));
    let (result, _, _) = run(&io, &forced, &launch(), None, &mut NoObserver);
    assert!(
        !matches!(&result, Err(Refusal::Kept(note)) if note.starts_with("turn_started")),
        "{result:?}"
    );
}

/// A respawned pane the multiplexer will not release is reported, not
/// silently left pinned open.
#[test]
fn a_pane_that_cannot_be_released_is_reported() {
    let io = FakeIo::new(
        CODEX_IDLE,
        Box::new(|io: &FakeIo, line: &str| {
            if line.starts_with("signal TERM") {
                io.kill(AGENT);
            }
            if line == "respawn" {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(CODEX_IDLE);
                // Keeping it open worked; releasing it again does not.
                io.remain_ok.set(false);
            }
        }),
    );
    let target = target(AgentKind::Codex, true, false);
    let (result, _, _) = run(&io, &target, &launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}");
    assert!(target.pane_pinned.get(), "{:?}", io.sent());
}

/// The account check runs in the agent's start context, not the
/// relaunch's: a start is recorded as unknown, never as a pass; a refusal
/// stops the swap, said to be conservative.
#[test]
fn an_account_start_is_never_taken_as_proof() {
    use super::preflight::{run as preflight, Prerequisites, Verdict};
    let io = FakeIo::new(CODEX_IDLE, codex_agent());
    *io.shell_cwd.borrow_mut() = Some(super::io::ShellCwd {
        path: "/work".into(),
        removed: false,
    });
    let account = |io: &FakeIo, direct: bool| {
        let mut check = account_check("spare@codex");
        check.env = vec![("PATH".into(), "/usr/bin".into())];
        let prerequisites = Prerequisites {
            respawn_shell: Some("/bin/sh".into()),
            account: Some(check),
            ..Prerequisites::default()
        };
        let checks = preflight(io, &prerequisites, direct, "/work", 100);
        checks
            .into_iter()
            .find(|check| check.name == "account")
            .unwrap()
    };
    for direct in [false, true] {
        assert_eq!(account(&io, direct).verdict, Verdict::Unknown);
    }
    *io.account_refusal.borrow_mut() = Some("expired".into());
    let refused = account(&io, false);
    assert_eq!(refused.verdict, Verdict::Fail);
    assert!(refused.why.unwrap().contains("refused conservatively"));
}

/// Claude's usage-limit choice, its cursor on `Stop and wait`.
const CLAUDE_LIMIT_CHOICE: &str = "⏺ Working on it.\n\
  ⎿  You've hit your weekly limit · resets Dec 13 at 6am (Asia/Seoul)\n\
     /usage-credits to finish what you're working on.\n\
  What do you want to do?\n\
  ❯ 1. Stop and wait for limit to reset\n\
    2. Wait here, then continue automatically at Dec 13 at 6am\n\
    3. Switch to usage credits\n\
  enter to confirm · esc to cancel\n";
/// The same choice, its cursor moved to `Switch to usage credits`.
const CLAUDE_LIMIT_CREDITS: &str =
    "  ⎿  You've hit your weekly limit · resets Dec 13 at 6am (Asia/Seoul)\n\
  What do you want to do?\n\
    1. Stop and wait for limit to reset\n\
    2. Wait here, then continue automatically at Dec 13 at 6am\n\
  ❯ 3. Switch to usage credits\n\
  enter to confirm · esc to cancel\n";
/// Claude back at its prompt once `Stop and wait` was taken.
const CLAUDE_CAPPED_PROMPT: &str =
    "  ⎿  You've hit your weekly limit · resets Dec 13 at 6am (Asia/Seoul)\n\
──────────\n❯ \n──────────\n  ⏵⏵ auto mode on\n";
const CLAUDE_RESTING: &str = "──────────\n❯ \n──────────\n  ⏵⏵ auto mode on\n";

/// A Claude on its usage-limit choice: Enter there takes the option under
/// the cursor, `/exit` stops it, the relaunch brings it back at its
/// prompt, and the follow-up starts a turn.
fn claude_on_its_limit_choice() -> React {
    Box::new(|io: &FakeIo, line: &str| {
        if line != "text \"\\r\"" {
            return;
        }
        match io.previous().as_deref() {
            Some(EXIT) => {
                io.kill(AGENT);
                io.kill(WRAPPER);
                io.show("$ ");
            }
            Some("text \"RELAUNCH\"") => {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(CLAUDE_RESTING);
            }
            Some("prompt \"continue\"") => io.show(CLAUDE_BUSY),
            _ if io.screen.borrow().as_str() == CLAUDE_LIMIT_CHOICE => {
                io.show(CLAUDE_CAPPED_PROMPT);
            }
            _ => {}
        }
    })
}

/// A Claude stopped on its usage-limit choice is moved: the choice closed
/// with Enter on `Stop and wait` (after the account check, before the stop),
/// then the relaunch is sent the capped follow-up. Before, the account
/// guard read the choice as a question and left every such agent alone.
#[test]
fn a_claude_on_its_usage_limit_choice_is_closed_on_stop_and_moved() {
    let io = FakeIo::new(CLAUDE_LIMIT_CHOICE, claude_on_its_limit_choice());
    let mut target = target(AgentKind::ClaudeCode, false, false);
    target.prerequisites.account = Some(account_check("t-tei@claude"));
    target.continue_limited = Some("continue".into());
    let (result, log, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
    assert!(result.is_ok(), "{result:?}\n{:?}", io.sent());
    let sent = io.sent();
    assert_eq!(
        sent[..2],
        ["account t-tei@claude", "text \"\\r\""],
        "{sent:?}"
    );
    assert!(sent.iter().any(|op| op == EXIT), "{sent:?}");
    assert!(
        sent.iter().any(|op| op == "prompt \"continue\""),
        "{sent:?}"
    );
    assert!(target.resumed_capped.get());
    let answered: Vec<_> = log
        .iter()
        .filter(|(effect, _)| effect.purpose == Purpose::LimitChoice)
        .map(|(effect, _)| &effect.op)
        .collect();
    assert_eq!(answered, [&Op::Key(Key::Enter)]);
}

/// The choice on any option but `Stop and wait` (usage credits cost money)
/// gets no key at all: the agent is left alone, said why.
#[test]
fn a_usage_limit_choice_on_another_option_is_never_confirmed() {
    let io = FakeIo::new(CLAUDE_LIMIT_CREDITS, claude_on_its_limit_choice());
    let mut target = target(AgentKind::ClaudeCode, false, false);
    target.prerequisites.account = Some(account_check("t-tei@claude"));
    target.continue_limited = Some("continue".into());
    let (result, log, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
    let Err(Refusal::Kept(note)) = result else {
        panic!("another option must keep the agent, got {result:?}");
    };
    assert!(note.starts_with("limit_choice:"), "{note}");
    assert!(note.contains("usage credits"), "{note}");
    assert_eq!(io.sent(), ["account t-tei@claude"]);
    assert!(log.is_empty(), "{log:?}");
}

/// Enter taken, but the prompt never comes back: left alone, not stopped.
#[test]
fn a_usage_limit_choice_that_does_not_close_keeps_the_agent() {
    let io = FakeIo::new(CLAUDE_LIMIT_CHOICE, Box::new(|_: &FakeIo, _: &str| {}));
    let target = target(AgentKind::ClaudeCode, false, false);
    let (result, _, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
    let Err(Refusal::Kept(note)) = result else {
        panic!("a choice that stays must keep the agent, got {result:?}");
    };
    assert!(note.starts_with("limit_choice:"), "{note}");
    assert_eq!(io.sent(), ["text \"\\r\""]);
}

/// Moves the choice's cursor to `Switch to usage credits` as the intent of
/// Enter is recorded: the person pressing Down then.
struct MovesTheCursor<'a>(&'a FakeIo);

impl EffectObserver for MovesTheCursor<'_> {
    fn before(&mut self, effect: &Effect) -> Result<(), ObserverError> {
        if effect.purpose == Purpose::LimitChoice {
            self.0.show(CLAUDE_LIMIT_CREDITS);
        }
        Ok(())
    }

    fn after(&mut self, _: &Effect, _: Transport) -> Result<(), ObserverError> {
        Ok(())
    }
}

/// The choice is read again right before Enter goes: a cursor moved off
/// `Stop and wait` meanwhile gets no key, and the agent is left alone.
#[test]
fn a_cursor_moved_before_the_enter_gets_no_key() {
    let io = FakeIo::new(CLAUDE_LIMIT_CHOICE, claude_on_its_limit_choice());
    let target = target(AgentKind::ClaudeCode, false, false);
    let mut observer = MovesTheCursor(&io);
    let (result, log, _) = run(&io, &target, &claude_launch(), None, &mut observer);
    let Err(Refusal::Kept(note)) = result else {
        panic!("a moved cursor must keep the agent, got {result:?}");
    };
    assert!(note.starts_with("limit_choice:"), "{note}");
    assert!(io.sent().is_empty(), "{:?}", io.sent());
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].1, Transport::Refused);
}

const BACKGROUND: &str = "   Background work is running\n   The following will stop when you exit:\n   \
    shell · Run the long check\n   ❯ 1. Exit and stop tasks\n     2. Move to background and exit\n     \
    3. Stay\n   Enter to confirm · Esc to cancel\n";

/// A Claude with background work: `/exit` asks about it, Enter on the first
/// row stops both, and any prompt after the relaunch starts a turn.
fn claude_with_background_work() -> React {
    Box::new(|io: &FakeIo, line: &str| {
        if line == "text \"\\u{1b}\"" {
            io.show(CLAUDE_RESTING);
        }
        if line != "text \"\\r\"" {
            return;
        }
        if io.screen.borrow().as_str() == BACKGROUND {
            io.kill(AGENT);
            io.kill(WRAPPER);
            io.show("$ ");
            return;
        }
        match io.previous().as_deref() {
            Some(EXIT) => io.show(BACKGROUND),
            Some("text \"RELAUNCH\"") => {
                io.agent_appears_in(Duration::from_secs(1));
                io.show(CLAUDE_RESTING);
            }
            Some(prompt) if prompt.starts_with("prompt ") => io.show(CLAUDE_BUSY),
            _ => {}
        }
    })
}

/// Background work is stopped only when the swap may stop it. Otherwise the
/// exit is cancelled and the agent kept, with the work named.
#[test]
fn background_work_keeps_an_agent_the_swap_may_not_stop() {
    let io = FakeIo::new(CLAUDE_RESTING, claude_with_background_work());
    let mut target = target(AgentKind::ClaudeCode, false, false);
    target.continue_limited = Some("continue".into());
    let (result, log, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
    let Err(Refusal::Kept(note)) = result else {
        panic!("an agent with background work must be kept");
    };
    assert!(note.contains("shell · Run the long check"), "{note}");
    assert!(note.contains("--force"), "{note}");
    assert!(target.stopped_background.borrow().is_none());
    let last = log.last().map(|(effect, _)| effect.purpose);
    assert_eq!(last, Some(Purpose::CancelExit));
    assert!(io.alive(AGENT));
}

/// Stopped with the agent, the work is named to it in a prompt that starts a
/// turn, though no follow-up was due; and never where none is ever sent.
#[test]
fn a_moved_agent_is_told_which_background_work_was_stopped() {
    for (due, continues) in [(None, true), (Some("continue"), true), (None, false)] {
        let io = FakeIo::new(CLAUDE_RESTING, claude_with_background_work());
        let mut target = target(AgentKind::ClaudeCode, false, false);
        target.force = true;
        target.continue_limited = continues.then(|| "continue".to_owned());
        let (result, _, _) = run(&io, &target, &claude_launch(), due, &mut NoObserver);
        assert!(result.is_ok(), "{result:?}\n{:?}", io.sent());
        assert_eq!(
            target.stopped_background.borrow().as_deref(),
            Some(&["shell · Run the long check".to_owned()][..])
        );
        let sent = io.sent();
        assert!(
            !sent.iter().any(|op| op.contains("\\u{1b}[B")),
            "never moved to the background: {sent:?}"
        );
        let prompts: Vec<&String> = sent
            .iter()
            .filter(|op| op.starts_with("prompt ") && op.as_str() != EXIT)
            .collect();
        if !continues {
            assert!(prompts.is_empty(), "{prompts:?}");
            continue;
        }
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].contains("shell · Run the long check"));
        assert_eq!(prompts[0].starts_with("prompt \"continue"), due.is_some());
    }
}

/// The cursor on "Move to background and exit" is taken up first, and Enter
/// goes only where the screen shows it on the stop. A cursor that never moves
/// gets no Enter and no signal.
#[test]
fn the_move_to_background_is_never_confirmed() {
    let on_move = BACKGROUND
        .replace("❯ 1. Exit", "  1. Exit")
        .replace("  2. Move", "❯ 2. Move");
    assert_ne!(on_move, BACKGROUND);
    for moves in [true, false] {
        let plain = claude_with_background_work();
        let shown = on_move.clone();
        let io = FakeIo::new(
            CLAUDE_RESTING,
            Box::new(move |io: &FakeIo, line: &str| {
                assert!(
                    line != "text \"\\r\"" || io.screen.borrow().as_str() != shown,
                    "confirmed the move to the background"
                );
                if line == "text \"\\u{1b}[A\"" {
                    if moves {
                        io.show(BACKGROUND);
                    }
                    return;
                }
                let asked = io.previous().as_deref() == Some(EXIT);
                plain(io, line);
                if line == "text \"\\r\"" && asked {
                    io.show(&shown);
                }
            }),
        );
        let mut target = target(AgentKind::ClaudeCode, false, false);
        target.force = true;
        let (result, _, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
        let sent = io.sent();
        assert_eq!(result.is_ok(), moves, "{result:?} {sent:?}");
        assert_eq!(target.stopped_background.borrow().is_some(), moves);
        assert!(!sent.iter().any(|op| op.starts_with("signal")), "{sent:?}");
    }
}

/// Scheduled work, or a list that cannot be read whole, keeps even a forced
/// swap's agent.
#[test]
fn a_forced_swap_keeps_scheduled_and_unreadable_background_work() {
    for (from, to, why) in [
        ("shell · Run", "scheduled task · Run", "scheduled tasks"),
        ("shell · Run the long check", "… 3 more", "read whole"),
    ] {
        let shown = BACKGROUND.replace(from, to);
        assert_ne!(shown, BACKGROUND);
        let io = FakeIo::new(
            CLAUDE_RESTING,
            Box::new(move |io: &FakeIo, line: &str| {
                if line == "text \"\\r\"" && io.previous().as_deref() == Some(EXIT) {
                    io.show(&shown);
                }
            }),
        );
        let mut target = target(AgentKind::ClaudeCode, false, false);
        target.force = true;
        let (result, log, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
        let Err(Refusal::Kept(note)) = result else {
            panic!("{why}: the agent must be kept");
        };
        assert!(note.contains(why), "{note}");
        let last = log.last().map(|(effect, _)| effect.purpose);
        assert_eq!(last, Some(Purpose::CancelExit));
    }
}

/// The list may change behind the same shown names: a ninth entry that is
/// another shell or a scheduled task by the last look gets no Enter.
#[test]
fn a_list_that_changed_past_its_shown_names_gets_no_enter() {
    let nine = |last: &str| {
        let shells: Vec<String> = (1..=8).map(|n| format!("   shell · {n}\n")).collect();
        let shells = shells.concat();
        BACKGROUND
            .replace(
                "   shell · Run the long check\n",
                &format!("{shells}   {last}\n"),
            )
            .replace("❯ 1. Exit", "  1. Exit")
            .replace("  2. Move", "❯ 2. Move")
    };
    for changed in ["scheduled task · mail check", "shell · another"] {
        let first = nine("shell · 9");
        // The cursor's move up lands on a list with another ninth entry.
        let then = nine(changed)
            .replace("  1. Exit", "❯ 1. Exit")
            .replace("❯ 2. Move", "  2. Move");
        let io = FakeIo::new(
            CLAUDE_RESTING,
            Box::new(move |io: &FakeIo, line: &str| match line {
                "text \"\\r\"" if io.previous().as_deref() == Some(EXIT) => io.show(&first),
                "text \"\\u{1b}[A\"" => io.show(&then),
                "text \"\\r\"" => panic!("confirmed a changed list"),
                _ => {}
            }),
        );
        let mut target = target(AgentKind::ClaudeCode, false, false);
        target.force = true;
        let (result, _, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
        assert!(matches!(result, Err(Refusal::Kept(_))), "{result:?}");
        assert!(target.stopped_background.borrow().is_none());
    }
}

/// A screen that cannot be read after `/exit` may hold the question about
/// background work: the agent is kept, never signalled.
#[test]
fn a_screen_unreadable_after_exit_keeps_the_agent() {
    for force in [false, true] {
        let io = FakeIo::new(
            CLAUDE_RESTING,
            Box::new(|io: &FakeIo, line: &str| {
                if line == "text \"\\r\"" && io.previous().as_deref() == Some(EXIT) {
                    io.blind.set(usize::MAX);
                }
            }),
        );
        let mut target = target(AgentKind::ClaudeCode, false, false);
        target.force = force;
        let (result, _, _) = run(&io, &target, &claude_launch(), None, &mut NoObserver);
        let Err(Refusal::Kept(note)) = result else {
            panic!("an unreadable screen must keep the agent");
        };
        assert!(note.contains("could not be read"), "{note}");
        let sent = io.sent();
        assert!(!sent.iter().any(|op| op.starts_with("signal")), "{sent:?}");
    }
}
