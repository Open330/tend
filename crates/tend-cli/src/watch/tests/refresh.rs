use super::*;

/// A wake request sent from the input side must trigger a refresh on
/// the outcome channel. The fetcher counts calls and returns a marker
/// outcome so the assertion can confirm it actually came from us.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn wake_request_drives_a_refresh_outcome() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_fetch = Arc::clone(&calls);

    let (wake_tx, wake_rx) = mpsc::channel::<()>(WAKE_CAPACITY);
    let (out_tx, mut out_rx) = mpsc::channel::<RefreshOutcome>(OUTCOME_CAPACITY);

    let task = tokio::spawn(refresh_task(
        move || {
            let n = calls_for_fetch.fetch_add(1, Ordering::SeqCst);
            async move { outcome_with_marker(&format!("call-{n}")) }
        },
        || async { None },
        wake_rx,
        out_tx,
        || async { None },
    ));

    // The 500 ms tick is paused; force the wake path.
    wake_tx.try_send(()).expect("wake slot empty at start");
    let outcome = out_rx.recv().await.expect("refresh outcome on wake");
    let RefreshOutcome::Full(full) = outcome else {
        panic!("wake path always sends a Full refresh");
    };
    assert_eq!(full.agents.len(), 1);
    assert_eq!(full.agents[0].session_id, "call-0");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Dropping the wake sender ends the task cleanly.
    drop(wake_tx);
    task.await.expect("refresh_task joins on shutdown");
}

#[cfg(unix)]
#[tokio::test]
async fn ask_progress_notifies_watch_without_an_agent_transition() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ask-subscribe.sock");
    let listener = tend::transport::Listener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        for kind in ["hello", "ask_subscribe"] {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
                kind
            );
            writer.write_all(b"{\"ok\":true}\n").await.unwrap();
        }
        writer.write_all(b"{\"revision\":7}\n").await.unwrap();
        let mut line = String::new();
        assert_eq!(reader.read_line(&mut line).await.unwrap(), 0);
    });
    let mut updates = ask_revision_updates(Client::new(socket));
    tokio::time::timeout(Duration::from_secs(2), updates.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*updates.borrow_and_update(), 8);
    drop(updates);
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .unwrap()
        .unwrap();
}

/// On the periodic tick (no wake), the fetcher still runs and an
/// outcome lands on the channel. Validates that `MissedTickBehavior`
/// + the consume-first-tick dance still produces deliveries.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn periodic_tick_drives_a_refresh_outcome() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_fetch = Arc::clone(&calls);

    let (wake_tx, wake_rx) = mpsc::channel::<()>(WAKE_CAPACITY);
    let (out_tx, mut out_rx) = mpsc::channel::<RefreshOutcome>(OUTCOME_CAPACITY);

    let task = tokio::spawn(refresh_task(
        move || {
            calls_for_fetch.fetch_add(1, Ordering::SeqCst);
            async { outcome_with_marker("tick") }
        },
        || async { None },
        wake_rx,
        out_tx,
        || async { None },
    ));

    // Time is paused; the first tick lands one full POLL_INTERVAL after
    // refresh_task starts.
    tokio::time::advance(POLL_INTERVAL + Duration::from_millis(50)).await;
    let outcome = out_rx.recv().await.expect("refresh outcome on tick");
    let RefreshOutcome::Full(full) = outcome else {
        panic!("periodic tick always sends a Full refresh");
    };
    assert_eq!(full.agents[0].session_id, "tick");
    assert!(calls.load(Ordering::SeqCst) >= 1);

    drop(wake_tx);
    task.await.expect("refresh_task joins on shutdown");
}

#[tokio::test]
async fn streaming_activity_refresh_is_event_driven() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("subscribe.sock");
    let listener = tend::transport::Listener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        for expected in ["hello", "subscribe_agent_changes"] {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["kind"], expected);
            writer.write_all(b"{\"ok\":true}\n").await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;
        writer
            .write_all(b"{\"event\":\"agents_changed\"}\n")
            .await
            .unwrap();
        std::future::pending::<()>().await;
    });
    let stream = Client::new(socket).subscribe_agent_changes().await.unwrap();
    let full_calls = Arc::new(AtomicUsize::new(0));
    let count = full_calls.clone();
    let (wake_tx, wake_rx) = mpsc::channel(1);
    let (out_tx, mut out_rx) = mpsc::channel(1);
    let mut stream = Some(stream);
    let task = tokio::spawn(refresh_task(
        move || {
            count.fetch_add(1, Ordering::SeqCst);
            async { outcome_with_marker("full") }
        },
        || async {
            Some(vec![fake_agent_at(
                "activity",
                "%1",
                OffsetDateTime::now_utc(),
            )])
        },
        wake_rx,
        out_tx,
        move || std::future::ready(stream.take()),
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(1100), out_rx.recv())
            .await
            .is_err(),
        "idle stream must not poll activity"
    );
    let outcome = tokio::time::timeout(Duration::from_secs(3), out_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let RefreshOutcome::Agents(agents) = outcome else {
        panic!("expected lightweight activity refresh")
    };
    assert_eq!(agents[0].session_id, "activity");
    assert_eq!(full_calls.load(Ordering::SeqCst), 0);
    drop(wake_tx);
    task.await.unwrap();
    server.abort();
}

/// One real subscribe handshake answered with `ack`. The daemon's write half
/// pushes changes; dropping it ends the stream.
async fn agent_changes_handshake(
    ack: &str,
) -> (
    Option<tend::ipc::TransitionStream>,
    tend::transport::WriteHalf,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("agent-changes.sock");
    let listener = tend::transport::Listener::bind(&socket).unwrap();
    let daemon = async {
        let (reader, mut writer) = listener.accept().await.unwrap().into_split();
        let mut reader = BufReader::new(reader);
        for reply in ["{\"ok\":true}", ack] {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
        writer
    };
    tokio::join!(connect_agent_changes(Client::new(socket.clone())), daemon)
}

/// What `compute_refresh` reports when the daemon read fails.
fn failed_outcome(panes: Vec<PaneInfo>) -> RefreshOutcome {
    RefreshOutcome::Full(FullRefresh {
        agents: vec![],
        panes,
        sessions: vec![],
        session_activity: vec![],
        pipeline_runs: vec![],
        error: Some(DaemonError {
            self_describing: false,
            message: "boom".into(),
        }),
    })
}

type Instants = std::sync::Arc<std::sync::Mutex<Vec<tokio::time::Instant>>>;

/// How long each scripted handshake takes. Off the 500 ms polling grid, so a
/// reconcile on connect cannot be mistaken for a tick.
const SCRIPTED_HANDSHAKE: Duration = Duration::from_millis(150);

/// `refresh_task` on scripted subscribe results; attempts past the script are
/// refused.
struct ScriptedRefresh {
    attempts: Instants,
    fulls: Instants,
    activities: Instants,
    wake: mpsc::Sender<()>,
    out: mpsc::Receiver<RefreshOutcome>,
    task: tokio::task::JoinHandle<()>,
}

impl ScriptedRefresh {
    fn spawn(script: Vec<Option<tend::ipc::TransitionStream>>) -> Self {
        Self::spawn_with(script, |_| false, Some(Vec::new()))
    }

    /// `full_fails` is asked with each full refresh's index; `activity` is
    /// what every activity read returns.
    fn spawn_with(
        script: Vec<Option<tend::ipc::TransitionStream>>,
        full_fails: impl Fn(usize) -> bool + Send + 'static,
        activity: Option<Vec<Agent>>,
    ) -> Self {
        let attempts = Instants::default();
        let fulls = Instants::default();
        let activities = Instants::default();
        let (wake, wake_rx) = mpsc::channel(WAKE_CAPACITY);
        let (out_tx, out) = mpsc::channel(OUTCOME_CAPACITY);
        let (attempt_log, full_log) = (attempts.clone(), fulls.clone());
        let activity_log = activities.clone();
        let mut script = script.into_iter();
        let task = tokio::spawn(refresh_task(
            move || {
                let mut log = full_log.lock().unwrap();
                let outcome = if full_fails(log.len()) {
                    failed_outcome(vec![])
                } else {
                    outcome_with_marker("full")
                };
                log.push(tokio::time::Instant::now());
                std::future::ready(outcome)
            },
            move || {
                activity_log
                    .lock()
                    .unwrap()
                    .push(tokio::time::Instant::now());
                std::future::ready(activity.clone())
            },
            wake_rx,
            out_tx,
            move || {
                attempt_log
                    .lock()
                    .unwrap()
                    .push(tokio::time::Instant::now());
                let result = script.next().flatten();
                async move {
                    tokio::time::sleep(SCRIPTED_HANDSHAKE).await;
                    result
                }
            },
        ));
        Self {
            attempts,
            fulls,
            activities,
            wake,
            out,
            task,
        }
    }

    /// Push one change and return when its activity read ran. The short steps
    /// keep the paused clock from jumping to a later tick before the socket
    /// delivers the change.
    async fn push_change(
        &mut self,
        daemon: &mut tend::transport::WriteHalf,
    ) -> tokio::time::Instant {
        use tokio::io::AsyncWriteExt;
        let before = self.activities.lock().unwrap().len();
        daemon
            .write_all(b"{\"event\":\"agents_changed\"}\n")
            .await
            .unwrap();
        for _ in 0..50 {
            self.run_for(Duration::from_millis(10)).await;
            if let Some(at) = self.activities.lock().unwrap().get(before) {
                return *at;
            }
        }
        panic!("the pushed change was never read");
    }

    /// Drain outcomes for `duration` of paused time.
    async fn run_for(&mut self, duration: Duration) {
        let _ = tokio::time::timeout(duration, async { while self.out.recv().await.is_some() {} })
            .await;
    }

    fn attempts(&self) -> Vec<tokio::time::Instant> {
        self.attempts.lock().unwrap().clone()
    }

    fn fulls_between(&self, from: tokio::time::Instant, to: tokio::time::Instant) -> usize {
        let fulls = self.fulls.lock().unwrap();
        fulls.iter().filter(|at| **at >= from && **at < to).count()
    }

    async fn quit(self) {
        drop(self.wake);
        drop(self.out);
        tokio::time::timeout(Duration::from_millis(100), self.task)
            .await
            .expect("quit must not wait for the subscription")
            .unwrap();
    }
}

#[tokio::test]
async fn refused_subscribe_attempts_report_no_stream() {
    let (stream, _daemon) =
        agent_changes_handshake("{\"ok\":false,\"error\":\"unsupported\"}").await;
    assert!(stream.is_none(), "a rejection is a failed attempt");
    let dir = tempfile::tempdir().unwrap();
    let absent = Client::new(dir.path().join("absent.sock"));
    assert!(connect_agent_changes(absent).await.is_none());
}

#[tokio::test]
async fn refused_first_subscription_polls_backs_off_and_recovers() {
    let (stream, _daemon) = agent_changes_handshake("{\"ok\":true}").await;
    assert!(stream.is_some());
    tokio::time::pause();
    let mut refresh = ScriptedRefresh::spawn(vec![None, None, None, stream]);
    refresh.run_for(Duration::from_secs(20)).await;

    let attempts = refresh.attempts();
    assert_eq!(attempts.len(), 4, "a live stream needs no retries");
    for (pair, seconds) in attempts.windows(2).zip([1, 2, 4]) {
        let waited = pair[1] - pair[0];
        let expected = SCRIPTED_HANDSHAKE + Duration::from_secs(seconds);
        assert!(waited >= expected, "waited {waited:?}");
        assert!(waited < expected + POLL_INTERVAL, "waited {waited:?}");
    }
    let connected = attempts[3] + SCRIPTED_HANDSHAKE;
    assert!(
        refresh.fulls_between(attempts[0], connected) >= 10,
        "polling continues while the subscription is down"
    );
    let reconciled = connected + Duration::from_millis(50);
    assert_eq!(
        refresh.fulls_between(connected, reconciled),
        1,
        "recovery reconciles fully at once"
    );
    let next_tick = connected + STREAMING_FALLBACK_INTERVAL;
    assert_eq!(
        refresh.fulls_between(reconciled, next_tick),
        0,
        "recovery ends the 500 ms polling"
    );
    assert_eq!(
        refresh.fulls_between(next_tick, next_tick + Duration::from_millis(50)),
        1,
        "the slow topology tick is back"
    );
    refresh.quit().await;
}

#[tokio::test]
async fn lost_subscription_polls_then_streams_again() {
    use tokio::io::AsyncWriteExt;
    let (first, first_daemon) = agent_changes_handshake("{\"ok\":true}").await;
    let (second, mut second_daemon) = agent_changes_handshake("{\"ok\":true}").await;
    tokio::time::pause();
    let mut refresh = ScriptedRefresh::spawn(vec![first, second]);
    refresh.run_for(Duration::from_secs(2)).await;
    assert_eq!(refresh.attempts().len(), 1);

    let lost = tokio::time::Instant::now();
    drop(first_daemon);
    refresh.run_for(Duration::from_secs(10)).await;
    let attempts = refresh.attempts();
    assert_eq!(attempts.len(), 2, "a lost stream is replaced once");
    assert!(attempts[1] >= lost + RESUBSCRIBE_MIN_DELAY);
    assert!(
        refresh.fulls_between(lost, attempts[1]) >= 1,
        "polling covers the gap"
    );
    let connected = attempts[1] + SCRIPTED_HANDSHAKE;
    assert_eq!(
        refresh.fulls_between(connected, connected + Duration::from_millis(50)),
        1,
        "changes missed during the gap are reconciled at once"
    );

    second_daemon
        .write_all(b"{\"event\":\"agents_changed\"}\n")
        .await
        .unwrap();
    let pushed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let RefreshOutcome::Agents(_) = refresh.out.recv().await.unwrap() {
                break;
            }
        }
    });
    pushed.await.expect("the new stream delivers changes");
    refresh.quit().await;
}

/// A daemon that accepts and at once drops every subscription must not turn
/// recovery into a reconnect-and-reconcile loop.
#[tokio::test]
async fn short_lived_subscriptions_keep_backing_off() {
    let mut script = Vec::new();
    for _ in 0..4 {
        let (stream, daemon) = agent_changes_handshake("{\"ok\":true}").await;
        assert!(stream.is_some());
        drop(daemon);
        script.push(stream);
    }
    tokio::time::pause();
    let mut refresh = ScriptedRefresh::spawn(script);
    refresh.run_for(Duration::from_secs(200)).await;

    let attempts = refresh.attempts();
    assert!(attempts.len() >= 8, "retries never stop: {attempts:?}");
    for (pair, seconds) in attempts.windows(2).zip([1, 2, 4, 8, 16, 30, 30]) {
        let waited = pair[1] - pair[0];
        assert!(
            waited >= Duration::from_secs(seconds),
            "retried after {waited:?}, expected at least {seconds}s"
        );
    }
    refresh.quit().await;
}

/// Slack for timer rounding when matching a refresh to its deadline.
const TIMER_SLACK: Duration = Duration::from_millis(50);

/// The pushed change is consumed by the failed read, so the task itself must
/// come back for it, and keep backing off until a refresh succeeds.
#[tokio::test]
async fn failed_activity_read_is_retried_until_a_refresh_succeeds() {
    let (stream, mut daemon) = agent_changes_handshake("{\"ok\":true}").await;
    tokio::time::pause();
    let mut refresh = ScriptedRefresh::spawn_with(vec![stream], |call| call == 0, None);
    refresh.run_for(Duration::from_millis(200)).await;
    let failed = refresh.push_change(&mut daemon).await;
    refresh.run_for(Duration::from_secs(8)).await;

    let first = failed + Duration::from_secs(1);
    let second = first + Duration::from_secs(2);
    assert_eq!(refresh.fulls_between(failed, first), 0, "no tight loop");
    assert_eq!(refresh.fulls_between(first, first + TIMER_SLACK), 1);
    assert_eq!(refresh.fulls_between(first + TIMER_SLACK, second), 0);
    assert_eq!(refresh.fulls_between(second, second + TIMER_SLACK), 1);
    let next_tick = refresh.attempts()[0] + SCRIPTED_HANDSHAKE + STREAMING_FALLBACK_INTERVAL;
    assert_eq!(
        refresh.fulls_between(second + TIMER_SLACK, next_tick),
        0,
        "a successful refresh ends the retries"
    );
    refresh.quit().await;
}

#[tokio::test]
async fn failed_reconcile_on_connect_is_retried_before_the_slow_tick() {
    let (stream, _daemon) = agent_changes_handshake("{\"ok\":true}").await;
    tokio::time::pause();
    // Polls at 0.5 s and 1 s succeed; the reconcile at 1.3 s fails.
    let mut refresh = ScriptedRefresh::spawn_with(vec![None, stream], |call| call == 2, None);
    refresh.run_for(Duration::from_secs(5)).await;

    let connected = refresh.attempts()[1] + SCRIPTED_HANDSHAKE;
    let retried = connected + Duration::from_secs(1);
    assert_eq!(
        refresh.fulls_between(connected, connected + TIMER_SLACK),
        1,
        "the failing reconcile"
    );
    assert_eq!(refresh.fulls_between(connected + TIMER_SLACK, retried), 0);
    assert_eq!(refresh.fulls_between(retried, retried + TIMER_SLACK), 1);
    refresh.quit().await;
}

#[tokio::test]
async fn persistent_refresh_failure_backs_off_and_still_quits() {
    let (stream, mut daemon) = agent_changes_handshake("{\"ok\":true}").await;
    tokio::time::pause();
    let mut refresh = ScriptedRefresh::spawn_with(vec![stream], |_| true, None);
    refresh.run_for(Duration::from_millis(200)).await;
    let failed = refresh.push_change(&mut daemon).await;
    refresh.run_for(Duration::from_secs(60)).await;

    // Slow ticks every 5 s, plus retries after 1, 2, 4, 8 and 16 s.
    let fulls = refresh.fulls_between(failed, failed + Duration::from_secs(60));
    assert!((14..=20).contains(&fulls), "{fulls} refreshes in 60 s");
    refresh.quit().await;
}

#[tokio::test]
async fn wake_is_served_during_a_pending_retry_and_settles_it() {
    let (stream, mut daemon) = agent_changes_handshake("{\"ok\":true}").await;
    tokio::time::pause();
    let mut refresh = ScriptedRefresh::spawn_with(vec![stream], |_| false, None);
    refresh.run_for(Duration::from_millis(200)).await;
    let failed = refresh.push_change(&mut daemon).await;
    refresh.wake.try_send(()).unwrap();
    refresh.run_for(Duration::from_secs(3)).await;

    let retry = failed + Duration::from_secs(1);
    assert_eq!(refresh.fulls_between(failed, retry), 1, "served at once");
    assert_eq!(
        refresh.fulls_between(retry, retry + Duration::from_secs(1)),
        0,
        "a successful wake leaves nothing to retry"
    );
    refresh.quit().await;
}

#[test]
fn failed_refresh_keeps_the_last_good_agents_until_the_daemon_answers() {
    let agent = |session: &str, pane: Option<&str>| {
        fake_agent(
            session,
            pane,
            AgentKind::ClaudeCode,
            AgentState::Working,
            None,
            None,
            None,
            None,
        )
    };
    let sessions = |app: &App| -> Vec<String> {
        app.current_agents()
            .into_iter()
            .map(|agent| agent.session_id)
            .collect()
    };
    let mut app = App::new();
    app.watch_cfg.hide_paneless = true;

    apply_outcome(&mut app, failed_outcome(vec![]));
    assert!(app.rows.is_empty(), "nothing good to keep yet");
    assert!(app.last_error.is_some());

    let pane = fake_pane("%1", "main", 0, 0, "claude");
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![agent("s1", Some("%1")), agent("hidden", None)],
            panes: vec![pane.clone()],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );
    assert!(app.last_error.is_none());

    // Twice: the retained state must survive repeated failures.
    for _ in 0..2 {
        let panes = vec![pane.clone(), fake_pane("%2", "side", 0, 0, "vim")];
        apply_outcome(&mut app, failed_outcome(panes));
        assert_eq!(sessions(&app), ["s1"]);
        assert_eq!(app.paneless_hidden, 1, "hidden agents are kept too");
        assert_eq!(app.panes.len(), 2, "the pane inventory stays fresh");
        assert_eq!(app.last_error.as_ref().unwrap().message, "boom");
    }
    apply_outcome(&mut app, failed_outcome(vec![]));
    assert_eq!(app.panes.len(), 2, "a failure without panes keeps them");

    apply_outcome(
        &mut app,
        RefreshOutcome::Agents(vec![agent("s2", Some("%1"))]),
    );
    assert_eq!(sessions(&app), ["s2"], "a good read replaces kept rows");
    assert!(app.last_error.is_none(), "and clears the error");

    apply_outcome(&mut app, RefreshOutcome::Agents(vec![]));
    assert!(sessions(&app).is_empty(), "a good empty read is believed");
}

/// A daemon that accepts but never answers the handshake must not hold back
/// ticks, wakes or quit, and quitting drops the attempt.
#[tokio::test(start_paused = true)]
async fn pending_handshake_blocks_neither_refresh_nor_quit() {
    use std::sync::Arc;
    let attempt = Arc::new(());
    let held = attempt.clone();
    let (wake_tx, wake_rx) = mpsc::channel(WAKE_CAPACITY);
    let (out_tx, mut out_rx) = mpsc::channel(OUTCOME_CAPACITY);
    let mut connects = 0;
    let task = tokio::spawn(refresh_task(
        || async { outcome_with_marker("full") },
        || async { None },
        wake_rx,
        out_tx,
        move || {
            connects += 1;
            assert_eq!(connects, 1, "ticks and wakes must not restart the attempt");
            let held = held.clone();
            async move {
                std::future::pending::<()>().await;
                // Keeps `held` captured until the pending attempt is dropped.
                drop(held);
                None
            }
        },
    ));

    let started = tokio::time::Instant::now();
    wake_tx.try_send(()).unwrap();
    assert!(out_rx.recv().await.is_some());
    assert!(started.elapsed() < POLL_INTERVAL, "the wake is served now");
    assert!(out_rx.recv().await.is_some(), "polling still runs");
    assert_eq!(Arc::strong_count(&attempt), 3, "the handshake is pending");

    drop(wake_tx);
    tokio::time::timeout(Duration::from_millis(100), task)
        .await
        .expect("quit must not wait for the handshake")
        .unwrap();
    assert_eq!(Arc::strong_count(&attempt), 1, "quit drops the handshake");
}

// ---- detail row -------------------------------------------------------

/// `apply_outcome` is the only path data flows back into `App`. It
/// must mirror what the old inline `refresh` helper did: stash the
/// error and feed agents+panes through `set_data`.
#[test]
fn apply_outcome_mirrors_old_refresh_helper() {
    let mut app = App::new();
    let outcome = RefreshOutcome::Full(FullRefresh {
        agents: vec![fake_agent(
            "s1",
            Some("%1"),
            AgentKind::ClaudeCode,
            AgentState::Idle,
            None,
            None,
            None,
            None,
        )],
        panes: vec![fake_pane("%99", "side", 0, 0, "vim")],
        sessions: vec![],
        session_activity: vec![],
        pipeline_runs: vec![],
        error: Some(DaemonError {
            self_describing: false,
            message: "boom".into(),
        }),
    });
    apply_outcome(&mut app, outcome);
    assert_eq!(app.rows.len(), 2);
    assert!(app.last_error.is_some());
    assert_eq!(app.last_error.as_ref().unwrap().message, "boom");
}

/// Regression for the "all rows flicker through Starting" report on
/// v0.5.0. The push-based `Subscribe` stream triggers a fresh
/// snapshot per transition; if any of those snapshots momentarily
/// returns a row in `Starting` (e.g. because a new entry was just
/// inserted by an event that didn't carry an explicit transition),
/// the row would visibly flicker cyan for one tick before settling
/// back. `apply_outcome` MUST keep the previously-known steady
/// state for an `(kind, session_id)` already in `app.rows`.
#[test]
fn apply_outcome_preserves_state_on_unchanged_rows() {
    let mut app = App::new();

    // First refresh: row %1 lands in `Working`.
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![fake_agent(
                "s1",
                Some("%1"),
                AgentKind::ClaudeCode,
                AgentState::Working,
                None,
                None,
                None,
                None,
            )],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );
    assert_eq!(app.rows.len(), 1);
    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    assert_eq!(a.state, AgentState::Working);

    // Second refresh: same `(kind, session_id)`, but state has
    // regressed to `Starting` — the daemon-side bug we're papering
    // over here. `apply_outcome` must NOT propagate that to the
    // table; the user sees `Working` continuously.
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![fake_agent(
                "s1",
                Some("%1"),
                AgentKind::ClaudeCode,
                AgentState::Starting,
                None,
                None,
                None,
                None,
            )],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );
    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    assert_eq!(
        a.state,
        AgentState::Working,
        "row that was Working must not flicker through Starting on a transient placeholder snapshot",
    );

    // Third refresh: legitimate transition Working → Idle. The
    // merge MUST let real state changes through — the invariant
    // is "Starting placeholder doesn't override steady state",
    // not "state never changes".
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![fake_agent(
                "s1",
                Some("%1"),
                AgentKind::ClaudeCode,
                AgentState::Idle,
                None,
                None,
                None,
                None,
            )],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );
    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    assert_eq!(a.state, AgentState::Idle);
}

/// A genuinely fresh agent (no prior row at the same
/// `(kind, session_id)`) is allowed to appear as `Starting` — the
/// merge only suppresses the `Starting` placeholder when we have
/// a steady state to fall back on.
#[test]
fn apply_outcome_lets_starting_through_for_brand_new_rows() {
    let mut app = App::new();
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![fake_agent(
                "s1",
                Some("%1"),
                AgentKind::ClaudeCode,
                AgentState::Starting,
                None,
                None,
                None,
                None,
            )],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );
    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    assert_eq!(a.state, AgentState::Starting);
}

/// `SingleAgent` push only touches the matching `(kind, session_id)`
/// row. Other rows keep their existing values byte-for-byte —
/// this is what stops the UI from "redrawing every row on every
/// tick".
#[test]
fn single_agent_outcome_only_updates_matching_row() {
    let mut app = App::new();

    // Seed two agent rows.
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![
                fake_agent(
                    "s1",
                    Some("%1"),
                    AgentKind::ClaudeCode,
                    AgentState::Working,
                    Some("first prompt"),
                    None,
                    None,
                    None,
                ),
                fake_agent(
                    "s2",
                    Some("%2"),
                    AgentKind::ClaudeCode,
                    AgentState::Idle,
                    Some("second prompt"),
                    None,
                    None,
                    None,
                ),
            ],
            panes: vec![
                fake_pane("%1", "main", 0, 0, "claude"),
                fake_pane("%2", "side", 1, 0, "claude"),
            ],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );
    assert_eq!(app.rows.len(), 2);

    // SingleAgent push for s2 only — last_prompt and state change.
    apply_outcome(
        &mut app,
        RefreshOutcome::SingleAgent(fake_agent(
            "s2",
            Some("%2"),
            AgentKind::ClaudeCode,
            AgentState::Working,
            Some("second prompt UPDATED"),
            None,
            None,
            None,
        )),
    );

    // s1 must be untouched.
    let WatchRow::Agent(a1) = &app.rows[0] else {
        panic!("row 0 should be agent s1");
    };
    assert_eq!(a1.session_id, "s1");
    assert_eq!(a1.state, AgentState::Working);
    assert_eq!(a1.last_prompt.as_deref(), Some("first prompt"));

    // s2 reflects the push.
    let WatchRow::Agent(a2) = &app.rows[1] else {
        panic!("row 1 should be agent s2");
    };
    assert_eq!(a2.session_id, "s2");
    assert_eq!(a2.state, AgentState::Working);
    assert_eq!(a2.last_prompt.as_deref(), Some("second prompt UPDATED"));
}

/// `SingleAgent` push for an unknown `(kind, session_id)` appends.
/// The next periodic Full refresh handles sort order.
#[test]
fn single_agent_outcome_appends_unknown_row() {
    let mut app = App::new();
    apply_outcome(
        &mut app,
        RefreshOutcome::SingleAgent(fake_agent(
            "fresh",
            Some("%9"),
            AgentKind::ClaudeCode,
            AgentState::Idle,
            None,
            None,
            None,
            None,
        )),
    );
    assert_eq!(app.rows.len(), 1);
    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    assert_eq!(a.session_id, "fresh");
}

/// A `SingleAgent` push whose payload carries `last_prompt: None`
/// must not wipe the prompt the user already sees. This happens
/// when the daemon's broadcast captures a transition that didn't
/// touch the prompt field (e.g. `ToolStarted` → `Working`).
#[test]
fn single_agent_preserves_last_prompt_when_none() {
    let mut app = App::new();
    // Seed with a row that has a prompt.
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![fake_agent(
                "s1",
                Some("%1"),
                AgentKind::ClaudeCode,
                AgentState::Working,
                Some("original prompt"),
                Some("Opus"),
                Some(34.0),
                Some(0.12),
            )],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );

    // Push a state-only update (no prompt).
    apply_outcome(
        &mut app,
        RefreshOutcome::SingleAgent(fake_agent(
            "s1",
            Some("%1"),
            AgentKind::ClaudeCode,
            AgentState::Idle,
            None, // last_prompt cleared in payload
            None,
            None,
            None,
        )),
    );

    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    assert_eq!(a.state, AgentState::Idle);
    assert_eq!(a.last_prompt.as_deref(), Some("original prompt"));
    // Other optional fields should also survive.
    assert_eq!(a.model.as_deref(), Some("Opus"));
    assert_eq!(a.context_used_pct, Some(34.0));
    assert_eq!(a.cost_usd, Some(0.12));
}

/// A `Full` refresh that carries a `Starting` placeholder with
/// `last_prompt: None` must not blank the prompt we already know.
/// This is the fallback-tick path (5 s interval) hitting a daemon
/// that has a fresh store entry for a pane we've been tracking.
#[test]
fn apply_full_preserves_last_prompt_on_starting_placeholder() {
    let mut app = App::new();
    // First refresh: row is Working with a prompt.
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![fake_agent(
                "s1",
                Some("%1"),
                AgentKind::ClaudeCode,
                AgentState::Working,
                Some("original prompt"),
                Some("Sonnet"),
                Some(50.0),
                Some(0.05),
            )],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );

    // Second refresh: snapshot regressed to Starting + blank optional fields.
    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![fake_agent(
                "s1",
                Some("%1"),
                AgentKind::ClaudeCode,
                AgentState::Starting,
                None,
                None,
                None,
                None,
            )],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );

    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    // Anti-flicker: state should stay Working.
    assert_eq!(a.state, AgentState::Working);
    // Anti-data-loss: prompt and metadata must survive.
    assert_eq!(a.last_prompt.as_deref(), Some("original prompt"));
    assert_eq!(a.model.as_deref(), Some("Sonnet"));
    assert_eq!(a.context_used_pct, Some(50.0));
    assert_eq!(a.cost_usd, Some(0.05));
}

/// A `SingleAgent` push whose payload carries cleared
/// rate-limit fields (`rate_limited_until`, `rate_limit_scope`,
/// `rate_limit_source`) must propagate the clear to the UI. These
/// three fields are NOT merge-preserved because events like
/// `Started` and `TurnStopped` legitimately clear them — a new
/// session or a successful turn means the cap has been lifted.
#[test]
fn single_agent_propagates_rate_limit_clear() {
    use tend::event::{RateLimitScope, RateLimitSource};
    let mut app = App::new();

    // Seed a row that is currently rate-limited.
    let mut limited = fake_agent(
        "s1",
        Some("%1"),
        AgentKind::ClaudeCode,
        AgentState::Error,
        Some("prompt"),
        Some("Opus"),
        None,
        None,
    );
    limited.rate_limited_until = Some(time::macros::datetime!(2026-05-06 15:00:00 UTC));
    limited.rate_limit_scope = Some(RateLimitScope::FiveHour);
    limited.rate_limit_source = Some(RateLimitSource::StopFailure);
    limited.rate_limit_5h_pct = Some(100.0);

    apply_outcome(
        &mut app,
        RefreshOutcome::Full(FullRefresh {
            agents: vec![limited],
            panes: vec![fake_pane("%1", "main", 0, 0, "claude")],
            sessions: vec![],
            session_activity: vec![],
            pipeline_runs: vec![],
            error: None,
        }),
    );
    assert_eq!(app.rows.len(), 1);

    // Push a transition that clears the cap (e.g. TurnStopped after
    // a successful turn, or Started for a fresh session).
    apply_outcome(
        &mut app,
        RefreshOutcome::SingleAgent(fake_agent(
            "s1",
            Some("%1"),
            AgentKind::ClaudeCode,
            AgentState::Idle,
            None, // last_prompt should be preserved
            None, // model should be preserved
            None,
            None,
        )),
    );

    let WatchRow::Agent(a) = &app.rows[0] else {
        panic!("expected agent row");
    };
    // Rate-limit markers must be gone.
    assert!(
        a.rate_limited_until.is_none(),
        "rate_limited_until must be cleared"
    );
    assert!(
        a.rate_limit_scope.is_none(),
        "rate_limit_scope must be cleared"
    );
    assert!(
        a.rate_limit_source.is_none(),
        "rate_limit_source must be cleared"
    );
    // But last_prompt and model should survive (None means "don't touch").
    assert_eq!(a.last_prompt.as_deref(), Some("prompt"));
    assert_eq!(a.model.as_deref(), Some("Opus"));
    // Rolling percentages should also survive (they're not cleared by events).
    assert_eq!(a.rate_limit_5h_pct, Some(100.0));
}

// ---- detail row: precise visual layout --------------------------------

#[cfg(unix)]
#[tokio::test]
async fn watch_previews_keep_full_search_and_fetch_details_only_on_change() {
    use serde_json::json;
    use tend::collaboration::CollaborationReadView as View;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("watch-history.sock");
    let mut full = collab_request("%2");
    full.body = format!("{}needle_tail", "body ".repeat(1000));
    let mut preview = full.clone();
    View::Preview.apply(&mut preview);
    let page = |request: &CollaborationRequest| json!({"ok":true,"collaboration_scope":"all", "collaboration_page":{"requests":[request],"total":1,"has_more":false}});
    let mut changed = full.clone();
    changed
        .updates
        .push(tend::collaboration::CollaborationUpdate {
            sequence: 1,
            author: full.from.clone(),
            body: "new progress".into(),
            at: full.created_at,
            key: None,
            question: false,
            answers: None,
        });
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![
            (
                json!({"/view":"preview","/query/limit":500}),
                page(&preview),
            ),
            (json!({"/view":"preview"}), page(&preview)),
            (json!({"/view":"full","/query/limit":8}), page(&full)),
            (json!({"/view":"preview"}), page(&preview)),
            (
                json!({"/kind":"collaboration_peek"}),
                json!({"ok":true,"collaboration_request":full}),
            ),
            (
                json!({"/kind":"collaboration_peek"}),
                json!({"ok":true,"collaboration_request":changed}),
            ),
        ],
    );
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    let (_mailbox_sender, mailbox_rx) = tokio::sync::watch::channel(None);
    app.collaboration_history.changes = Some(mailbox_rx);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    app.collaboration.origin = Some(origin.clone());
    let rows = watch_history(&client, &mut app, &origin).await.unwrap();
    assert_eq!(rows[0].body.chars().count(), 256);
    app.search_query = "needle_tail".into();
    let searched = watch_history(&client, &mut app, &origin).await.unwrap();
    assert!(searched[0].body.contains("needle_tail"));
    let cached = watch_history(&client, &mut app, &origin).await.unwrap();
    assert!(
        cached[0].body.contains("needle_tail"),
        "unchanged summaries reuse full search content"
    );
    app.search_query.clear();
    app.collaboration_history.search_full = None;
    app.collab.set_requests(rows);
    refresh_selected_collaboration_detail(&client, &mut app).await;
    refresh_selected_collaboration_detail(&client, &mut app).await;
    assert!(app
        .collaboration_history
        .detail
        .as_ref()
        .unwrap()
        .body
        .contains("needle_tail"));
    let mut summary = changed.clone();
    View::Preview.apply(&mut summary);
    app.collab.set_requests(vec![summary]);
    refresh_selected_collaboration_detail(&client, &mut app).await;
    assert_eq!(
        app.collaboration_history.detail.as_ref().unwrap().updates[0].body,
        "new progress"
    );
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn full_body_search_refreshes_only_changed_requests() {
    use serde_json::json;
    use tend::collaboration::CollaborationReadView as View;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("changed-search.sock");
    let first = collab_request("%2");
    let mut second = first.clone();
    second.id = "unchanged".into();
    let mut changed = first.clone();
    changed
        .updates
        .push(tend::collaboration::CollaborationUpdate {
            sequence: 1,
            author: first.from.clone(),
            body: "new update".into(),
            at: first.created_at,
            key: None,
            question: false,
            answers: None,
        });
    let mut previews = vec![changed.clone(), second.clone()];
    for request in &mut previews {
        View::Preview.apply(request);
    }
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![(
            json!({"/kind":"collaboration_peek","/request_id":first.id}),
            json!({"ok":true,"collaboration_request":changed}),
        )],
    );
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    let full = reconcile_search_history(&Client::new(socket), &origin, &previews, &[first, second])
        .await
        .unwrap();
    assert_eq!(full.len(), 2);
    assert_eq!(full[0].updates[0].body, "new update");
    assert_eq!(full[1].body, COLLAB_FIXTURE_BODY);
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn watch_startup_negotiates_before_the_first_badge_and_board_reads() {
    use serde_json::json;
    for supported in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("startup.sock");
        let mut human = collab_request("%2");
        human.to = Participant::console(human.from.room.clone());
        human.omit_list_bodies();
        let room = RoomContext {
            current: human.to.clone(),
            peers: vec![human.from.clone()],
            unread: 1,
            unread_replies: 0,
        };
        let page = |rows: Vec<CollaborationRequest>| {
            json!({
                "ok":true,"collaboration_scope":"all",
                "collaboration_page":{"total":rows.len(),"requests":rows,"has_more":false}
            })
        };
        let capabilities = if supported {
            vec![
                tend::collaboration::HUMAN_QUERY_CAPABILITY,
                tend::collaboration::OPEN_COUNTS_CAPABILITY,
            ]
        } else {
            vec![]
        };
        let mut calls = vec![
            (
                json!({"/kind":"hello"}),
                json!({"ok":true,"protocol":tend::event::PROTOCOL_VERSION,
                "version":env!("CARGO_PKG_VERSION"),"capabilities":capabilities}),
            ),
            (
                json!({"/kind":"collaboration_context"}),
                json!({"ok":true,"room":room}),
            ),
        ];
        if supported {
            calls.push((
                json!({"/kind":"collaboration_list","/query/human_only":true,"/view":"metadata"}),
                page(vec![human.clone(), collab_request("%3")]),
            ));
            calls.push((json!({"/kind":"collaboration_open_counts","/scope":"all"}),json!({
                "ok":true,"collaboration_open_counts":tend::collaboration::CollaborationOpenCounts::from_requests([&human])
            })));
        } else {
            for _ in 0..2 {
                calls.push((
                    json!({"/kind":"collaboration_list","/query/status":"queued"}),
                    page(vec![human.clone()]),
                ));
                calls.push((
                    json!({"/kind":"collaboration_list","/query/status":"claimed"}),
                    page(vec![]),
                ));
            }
        }
        let server = crate::collaboration_output::mock_collaboration_responses(&socket, calls);
        let client = Client::new(socket);
        let mut app = collab_app("%2");
        app.apply_screen(WatchScreen::Board);
        app.collaboration.origin = Some(CollaborationOrigin {
            exact_session: false,
            pane: "%1".into(),
            socket: Some("default".into()),
            console: true,
            agent_session_id: None,
        });
        // Exercise production initialization, without setting capability flags in the test.
        initialize_watch_collaboration(&client, &mut app).await;
        assert_eq!(app.human_query_supported, supported);
        assert_eq!(app.open_counts_supported, supported);
        assert_eq!(app.collaboration.human, vec![human.clone()]);
        assert!(app.collaboration.unavailable.is_none());
        assert!(app.version_skew.is_none());
        let (_sender, changes) = tokio::sync::watch::channel(Some(1));
        app.board_collab_cache.changes = Some(changes);
        refresh_board_collaboration(&client, &mut app);
        assert_eq!(
            app.board_collab
                .in_flight
                .take()
                .unwrap()
                .await
                .unwrap()
                .unwrap(),
            tend::collaboration::CollaborationOpenCounts::from_requests([&human])
        );
        server.await.unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn watch_startup_with_unreachable_daemon_stays_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::new(dir.path().join("absent.sock"));
    let mut app = collab_app("%2");
    app.collaboration.origin = Some(CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    });
    tokio::time::timeout(
        Duration::from_secs(3),
        initialize_watch_collaboration(&client, &mut app),
    )
    .await
    .expect("startup must return when the daemon is unreachable");
    assert!(!app.human_query_supported);
    assert!(!app.open_counts_supported);
    assert!(app.collaboration.unavailable.is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn hidden_mailbox_reads_open_badges_then_loads_history_only_when_opened() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("hidden-mailbox.sock");
    let mut human = collab_request("%2");
    human.body = "Human needs a decision".into();
    human.to = Participant::console(human.from.room.clone());
    let room = RoomContext {
        current: human.to.clone(),
        peers: vec![human.from.clone()],
        unread: 1,
        unread_replies: 0,
    };
    let page = |requests: Vec<CollaborationRequest>| {
        json!({"ok":true,"collaboration_scope":"all",
        "collaboration_page":{"total":requests.len(),"requests":requests,"has_more":false}})
    };
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![
            (
                json!({"/kind":"collaboration_context"}),
                json!({"ok":true,"room":room}),
            ),
            (
                json!({"/view":"metadata","/query/status":"queued"}),
                page(vec![human.clone()]),
            ),
            (
                json!({"/view":"metadata","/query/status":"claimed"}),
                page(vec![]),
            ),
            (
                json!({"/kind":"collaboration_context"}),
                json!({"ok":true,"room":room}),
            ),
            (json!({"/view":"preview"}), page(vec![human.clone()])),
        ],
    );
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    app.apply_screen(WatchScreen::Board);
    app.collaboration.origin = Some(CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    });
    let (_sender, changes) = tokio::sync::watch::channel(Some(9));
    app.collaboration_history.changes = Some(changes);
    refresh_watch_collaboration(&client, &mut app).await;
    assert!(
        app.collaboration.room.is_some(),
        "quick-send routing must remain available"
    );
    assert_eq!(
        app.collaboration.human.len(),
        1,
        "human-action badges must be preserved"
    );
    assert!(app.collaboration.human[0].body.is_empty());
    assert!(app.collaboration_history.previews.is_empty());
    assert!(app.collaboration_history.last_visible_refresh.is_none());
    assert!(app
        .collaboration_history
        .poll_due(std::time::Instant::now(), false));
    open_watch_collaboration_mailbox(&client, &mut app).await;
    assert_eq!(app.collaboration.human[0].body, human.body);
    assert_eq!(app.collaboration_history.previews.len(), 1);
    server.await.unwrap();
}

/// An open mailbox re-polled on an unchanged revision skips the history list
/// but still re-reads the room. The room is not revision-scoped: peers follow
/// agent topology, and the header's unread badge reads it, so reusing the
/// previous context would be a stale cache rather than a saved round trip.
#[cfg(unix)]
#[tokio::test]
async fn open_mailbox_repoll_rereads_room_but_not_unchanged_history() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("repoll-mailbox.sock");
    let mut human = collab_request("%2");
    human.to = Participant::console(human.from.room.clone());
    let room = |unread: usize, peers: Vec<Participant>| RoomContext {
        current: human.to.clone(),
        peers,
        unread,
        unread_replies: 0,
    };
    let first_room = room(1, vec![human.from.clone()]);
    let second_room = room(0, vec![]);
    let page = |requests: Vec<CollaborationRequest>| {
        json!({"ok":true,"collaboration_scope":"all",
        "collaboration_page":{"total":requests.len(),"requests":requests,"has_more":false}})
    };
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![
            (
                json!({"/kind":"collaboration_context"}),
                json!({"ok":true,"room":first_room}),
            ),
            (json!({"/view":"preview"}), page(vec![human.clone()])),
            // Same revision: the second poll's only read is the room.
            (
                json!({"/kind":"collaboration_context"}),
                json!({"ok":true,"room":second_room}),
            ),
        ],
    );
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    app.apply_screen(WatchScreen::Board);
    app.collaboration_mailbox.open = true;
    app.collaboration.origin = Some(CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    });
    let (_sender, changes) = tokio::sync::watch::channel(Some(4));
    app.collaboration_history.changes = Some(changes);

    refresh_watch_collaboration(&client, &mut app).await;
    assert_eq!(
        app.collaboration.room.as_ref().map(|room| room.unread),
        Some(1)
    );
    assert_eq!(app.collaboration_history.previews.len(), 1);

    let cache = &app.collaboration_history;
    let refreshed = cache
        .last_visible_refresh
        .expect("visible refresh recorded");
    assert!(!cache.poll_due(refreshed, false));
    assert!(!cache.poll_due(refreshed + Duration::from_millis(199), true));
    assert!(cache.poll_due(refreshed + Duration::from_millis(200), true));
    assert!(!cache.poll_due(refreshed + Duration::from_secs(1), false));
    assert!(cache.poll_due(refreshed + Duration::from_secs(2), false));

    refresh_watch_collaboration(&client, &mut app).await;
    let room = app.collaboration.room.as_ref().expect("room stays loaded");
    assert_eq!(room.unread, 0, "the header badge follows the fresh room");
    assert!(room.peers.is_empty(), "routing follows the fresh peer list");
    assert_eq!(
        app.collaboration_history.previews.len(),
        1,
        "an unchanged revision reuses the history it already read"
    );
    assert!(app.collaboration.unavailable.is_none());
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .expect("every scripted read, and no extra list, was served")
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn board_reuses_unchanged_revision_and_queries_only_open_metadata() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("board-open.sock");
    let queued = collab_request("%2");
    let mut claimed = queued.clone();
    claimed.status = RequestStatus::Claimed;
    let response = |row: &CollaborationRequest| {
        json!({"ok":true,"collaboration_scope":"all",
        "collaboration_page":{"requests":[row],"total":1,"has_more":false}})
    };
    let mut calls = Vec::new();
    for _ in 0..2 {
        calls.push((
            json!({"/kind":"collaboration_list","/view":"metadata","/query/status":"queued"}),
            response(&queued),
        ));
        calls.push((
            json!({"/kind":"collaboration_list","/view":"metadata","/query/status":"claimed"}),
            response(&claimed),
        ));
    }
    let server = crate::collaboration_output::mock_collaboration_responses(&socket, calls);
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    let (sender, changes) = tokio::sync::watch::channel(Some(7));
    app.board_collab_cache.changes = Some(changes);
    app.collaboration.origin = Some(CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    });
    refresh_board_collaboration(&client, &mut app);
    let rows = app
        .board_collab
        .in_flight
        .take()
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rows,
        tend::collaboration::CollaborationOpenCounts::from_requests([&claimed])
    );
    app.board_collab.value = Some(Ok(rows));
    refresh_board_collaboration(&client, &mut app);
    assert!(
        app.board_collab.in_flight.is_none(),
        "idle mailbox must do no list RPCs"
    );
    sender.send_replace(Some(8));
    refresh_board_collaboration(&client, &mut app);
    let rows = app
        .board_collab
        .in_flight
        .take()
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rows,
        tend::collaboration::CollaborationOpenCounts::from_requests([&claimed])
    );
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn board_summary_uses_one_aggregate_and_skips_idle_reads() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("board-counts.sock");
    let counts =
        tend::collaboration::CollaborationOpenCounts::from_requests([&collab_request("%2")]);
    let response = json!({"ok":true,"collaboration_open_counts":counts});
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![
            (
                json!({"/kind":"collaboration_open_counts","/scope":"all"}),
                response.clone(),
            ),
            (
                json!({"/kind":"collaboration_open_counts","/scope":"all"}),
                response,
            ),
        ],
    );
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    app.open_counts_supported = true;
    app.collaboration.origin = Some(CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    });
    let (sender, changes) = tokio::sync::watch::channel(Some(7));
    app.board_collab_cache.changes = Some(changes);
    refresh_board_collaboration(&client, &mut app);
    let first = app
        .board_collab
        .in_flight
        .take()
        .unwrap()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, counts);
    app.board_collab.value = Some(Ok(first));
    refresh_board_collaboration(&client, &mut app);
    assert!(app.board_collab.in_flight.is_none());
    sender.send_replace(Some(8));
    refresh_board_collaboration(&client, &mut app);
    assert_eq!(
        app.board_collab
            .in_flight
            .take()
            .unwrap()
            .await
            .unwrap()
            .unwrap(),
        counts
    );
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn human_badges_push_the_filter_before_pagination() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("human-query.sock");
    let mut human = collab_request("%2");
    human.to = Participant::console(human.from.room.clone());
    human.omit_list_bodies();
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![(
            json!({"/kind":"collaboration_list","/view":"metadata","/query/human_only":true}),
            json!({"ok":true,"collaboration_scope":"all","collaboration_page":{"requests":[human.clone()],"total":1,"has_more":false}}),
        )],
    );
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    assert_eq!(
        read_human_requests(&Client::new(socket), &origin, true)
            .await
            .unwrap(),
        vec![human]
    );
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn board_legacy_listing_filters_terminal_bodies_in_one_read() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("board-legacy.sock");
    let queued = collab_request("%2");
    let mut terminal = queued.clone();
    terminal.id = "old".into();
    terminal.status = RequestStatus::Completed;
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![(
            json!({"/kind":"collaboration_list","/view":"metadata"}),
            json!({"ok":true,"collaboration_scope":"all","collaboration_requests":[queued,terminal]}),
        )],
    );
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    let rows = read_board_open_requests(&Client::new(socket), &origin)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].body.is_empty());
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn rejected_subscription_backs_off_without_caching_legacy_snapshots() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("legacy.sock");
    let reject = (
        json!({"/kind":"collaboration_subscribe"}),
        json!({"ok":false,"error":"unsupported"}),
    );
    let page = |items: Vec<CollaborationRequest>| {
        (
            json!({"/view":"preview"}),
            json!({"ok":true,"collaboration_scope":"all","collaboration_page":{"total":items.len(),"requests":items,"has_more":false}}),
        )
    };
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![
            reject.clone(),
            page(vec![]),
            page(vec![collab_request("%2")]),
            reject,
            page(vec![]),
        ],
    );
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    let origin = CollaborationOrigin {
        console: true,
        exact_session: false,
        pane: "%1".into(),
        socket: None,
        agent_session_id: None,
    };
    assert!(watch_history(&client, &mut app, &origin)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        watch_history(&client, &mut app, &origin)
            .await
            .unwrap()
            .len(),
        1
    );
    app.collaboration_history.subscribe_retry_after = Some(std::time::Instant::now());
    assert!(watch_history(&client, &mut app, &origin)
        .await
        .unwrap()
        .is_empty());
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn unchanged_mailbox_revision_does_not_reload_history() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("revision-history.sock");
    let request = collab_request("%2");
    let response = json!({"ok":true,"collaboration_scope":"all","collaboration_page":{"requests":[request],"total":1,"has_more":false}});
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![
            (json!({"/view":"preview"}), response.clone()),
            (json!({"/view":"preview"}), response),
        ],
    );
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    let (sender, changes) = tokio::sync::watch::channel(Some(7));
    app.collaboration_history.changes = Some(changes);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    let first = watch_history(&client, &mut app, &origin).await.unwrap();
    let idle = watch_history(&client, &mut app, &origin).await.unwrap();
    assert_eq!(first, idle, "no additional RPC for an unchanged revision");
    sender.send_replace(Some(8));
    let updated = watch_history(&client, &mut app, &origin).await.unwrap();
    assert_eq!(first, updated);
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn first_history_snapshot_waits_for_subscription_and_keeps_racing_updates() {
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("first-history.sock");
    let listener = tend::transport::Listener::bind(&socket).unwrap();
    let (race, race_rx) = tokio::sync::oneshot::channel();
    let (finish, finish_rx) = tokio::sync::oneshot::channel();
    let row = collab_request("%2");
    let server = tokio::spawn(async move {
        let mut race_rx = Some(race_rx);
        // The subscription must be acknowledged before the first list.
        let stream = listener.accept().await.unwrap();
        let (read, mut subscription) = stream.into_split();
        let mut reader = BufReader::new(read);
        for kind in ["hello", "collaboration_subscribe"] {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["kind"], kind);
            if kind == "collaboration_subscribe" {
                assert_eq!(request["requests_only"], true);
            }
            subscription.write_all(b"{\"ok\":true}\n").await.unwrap();
        }
        // First snapshot, then a refresh whose read races an invalidation,
        // then the necessary refresh of that dirty snapshot.
        for index in 0..3 {
            if index == 1 {
                race_rx.take().unwrap().await.unwrap();
                subscription.write_all(b"{\"revision\":1}\n").await.unwrap();
            }
            let stream = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            for kind in ["hello", "collaboration_list"] {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
                    kind
                );
                if kind == "hello" {
                    write.write_all(b"{\"ok\":true}\n").await.unwrap();
                }
            }
            if index == 1 {
                subscription.write_all(b"{\"revision\":2}\n").await.unwrap();
            }
            let response = json!({"ok":true,"collaboration_scope":"all",
                "collaboration_page":{"requests":[row],"total":1,"has_more":false}});
            write
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
        tokio::select! {
            extra = listener.accept() => panic!("unchanged history opened another connection (accepted: {})", extra.is_ok()),
            _ = finish_rx => (),
        }
    });
    let client = Client::new(socket);
    let mut app = collab_app("%2");
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    let first = watch_history(&client, &mut app, &origin).await.unwrap();
    assert_eq!(app.collaboration_history.revision, Some(0));
    assert_eq!(
        watch_history(&client, &mut app, &origin).await.unwrap(),
        first
    );
    race.send(()).unwrap();
    let changes = app.collaboration_history.changes.as_mut().unwrap();
    changes.changed().await.unwrap();
    watch_history(&client, &mut app, &origin).await.unwrap();
    let changes = app.collaboration_history.changes.as_mut().unwrap();
    if *changes.borrow() != Some(2) {
        changes.changed().await.unwrap();
    }
    watch_history(&client, &mut app, &origin).await.unwrap();
    assert_eq!(app.collaboration_history.revision, Some(2));
    assert_eq!(
        watch_history(&client, &mut app, &origin).await.unwrap(),
        first
    );
    finish.send(()).unwrap();
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn mailbox_subscription_ack_establishes_idle_baseline_without_a_revision_event() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("idle-subscription.sock");
    let listener = tend::transport::Listener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        for kind in ["hello", "collaboration_subscribe"] {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&line).unwrap()["kind"],
                kind
            );
            write.write_all(b"{\"ok\":true}\n").await.unwrap();
        }
        assert_eq!(
            reader.read_line(&mut line).await.unwrap(),
            0,
            "dropping watch must close its subscription"
        );
    });
    let mut changes = collaboration_revision_updates(Client::new(socket));
    tokio::time::timeout(Duration::from_secs(2), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*changes.borrow_and_update(), Some(0));
    drop(changes);
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_watch_history_is_received_once_not_once_per_page() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("legacy-watch-history.sock");
    let records: Vec<_> = (0..501)
        .map(|index| {
            let mut request = collab_request("%2");
            request.id = format!("row-{index}");
            request
        })
        .collect();
    let server = crate::collaboration_output::mock_collaboration_responses(
        &socket,
        vec![(
            json!({"/kind":"collaboration_list"}),
            json!({"ok":true,"collaboration_scope":"all","collaboration_requests":records}),
        )],
    );
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    let rows = read_watch_history(&Client::new(socket), &origin, false)
        .await
        .unwrap();
    assert_eq!(rows.len(), 501);
    assert_eq!(rows.last().unwrap().id, "row-500");
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn full_history_widens_pages_only_after_budget_acknowledgement() {
    use serde_json::json;
    for acknowledged in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("page-budget.sock");
        let first = collab_request("%2");
        let mut second = first.clone();
        second.id = "second".into();
        let cursor = tend::collaboration::CollaborationCursor {
            created_at: first.created_at,
            id: first.id.clone(),
        };
        let mut response = json!({"ok":true,"collaboration_scope":"all","collaboration_page":{"requests":[first],"total":2,"has_more":true,"next_cursor":cursor}});
        if acknowledged {
            response["collaboration_byte_budget"] = json!(4 * 1024 * 1024);
        }
        let next_limit = if acknowledged { 500 } else { 8 };
        let server = crate::collaboration_output::mock_collaboration_responses(
            &socket,
            vec![
                (
                    json!({"/query/limit":8,"/query/max_bytes":4*1024*1024}),
                    response,
                ),
                (
                    json!({"/query/limit":next_limit}),
                    json!({"ok":true,"collaboration_scope":"all","collaboration_page":{"requests":[second],"total":2,"has_more":false}}),
                ),
            ],
        );
        let origin = CollaborationOrigin {
            exact_session: false,
            pane: "%1".into(),
            socket: Some("default".into()),
            console: true,
            agent_session_id: None,
        };
        let rows = read_watch_history(&Client::new(socket), &origin, true)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].body, COLLAB_FIXTURE_BODY);
        server.await.unwrap();
    }
}

/// The background startup read fills a hidden mailbox's badges, but never
/// replaces a mailbox the operator loaded (or opened) while it was in flight.
#[test]
fn startup_mailbox_fills_hidden_badges_without_overwriting_later_loads() {
    let mut human = collab_request("%2");
    human.to = Participant::console(human.from.room.clone());
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    let room = RoomContext {
        current: human.to.clone(),
        peers: vec![human.from.clone()],
        unread: 1,
        unread_replies: 0,
    };
    let startup = |human: &CollaborationRequest| super::super::collaboration::StartupMailbox {
        origin: origin.clone(),
        room: Ok(room.clone()),
        human: Ok(vec![human.clone()]),
    };
    let fresh = || {
        let mut app = collab_app("%2");
        app.apply_screen(WatchScreen::Board);
        app.collaboration = WatchCollaboration {
            origin: Some(origin.clone()),
            ..WatchCollaboration::default()
        };
        app
    };

    let mut app = fresh();
    apply_startup_mailbox(&mut app, startup(&human));
    assert_eq!(app.collaboration.human, vec![human.clone()]);
    assert_eq!(
        app.collaboration.room.as_ref().map(|room| room.unread),
        Some(1)
    );

    let mut opened = fresh();
    opened.collaboration_mailbox.open = true;
    apply_startup_mailbox(&mut opened, startup(&human));
    assert!(
        opened.collaboration.room.is_none(),
        "an open mailbox loads its own history"
    );

    let mut loaded = fresh();
    loaded.collaboration.room = Some(room.clone());
    apply_startup_mailbox(&mut loaded, startup(&human));
    assert!(loaded.collaboration.human.is_empty(), "a newer load wins");
}

/// Startup hands over `hello` before the mailbox stage answers, so the
/// capability flags and skew banner never wait on a slow mailbox.
#[cfg(unix)]
#[tokio::test]
async fn startup_capabilities_arrive_before_a_slow_mailbox() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("slow-mailbox.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        // The `hello` request answers at once (after the connection's own
        // handshake line).
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        write.write_all(b"{\"ok\":true}\n").await.unwrap();
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let hello = serde_json::json!({"ok":true,"protocol":tend::event::PROTOCOL_VERSION,
            "version":env!("CARGO_PKG_VERSION"),
            "capabilities":[tend::collaboration::HUMAN_QUERY_CAPABILITY,
                tend::collaboration::OPEN_COUNTS_CAPABILITY,
                tend::collaboration::EXACT_SESSION_CAPABILITY]});
        let mut bytes = serde_json::to_vec(&hello).unwrap();
        bytes.push(b'\n');
        write.write_all(&bytes).await.unwrap();
        // The mailbox stage's connection is held open, unanswered.
        let (held, _) = listener.accept().await.unwrap();
        let _ = release_rx.await;
        drop(held);
    });
    let client = Client::new(socket);
    let origin = CollaborationOrigin {
        exact_session: false,
        pane: "%1".into(),
        socket: Some("default".into()),
        console: true,
        agent_session_id: None,
    };
    let (hello_tx, hello_rx) = tokio::sync::oneshot::channel();
    let mailbox = tokio::spawn(async move {
        super::super::collaboration::read_startup_mailbox(&client, origin, hello_tx).await
    });
    let hello = tokio::time::timeout(Duration::from_secs(3), hello_rx)
        .await
        .expect("hello arrives without waiting for the mailbox")
        .expect("hello sent");
    assert!(!mailbox.is_finished(), "the mailbox stage is still waiting");
    let mut app = collab_app("%2");
    apply_hello(&mut app, &hello);
    assert!(app.human_query_supported);
    assert!(app.open_counts_supported);
    assert!(app.exact_session_supported);
    assert!(app.version_skew.is_none());
    release_tx.send(()).unwrap();
    let startup = mailbox.await.unwrap();
    assert!(
        startup.room.is_err(),
        "the dropped connection fails the room read"
    );
    server.await.unwrap();
}
