//! `tend workers` — the worker agents tend launched for peer work, host-wide.
//!
//! Read-only. A worker is listed only when tend positively knows it is one:
//! its session consumed a launch grant, or its launch is verified and still
//! registering. Unmarked agents are never guessed into this list.

use std::fmt::Write as _;

use anyhow::{Context, Result};
use serde::Serialize;
use tend::collaboration::{
    WorkerEntry, WorkerFlag, WorkerInventory, WorkerSpawnPhase, WorkerSpawnView,
};
use tend::ipc::Client;

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Option<Action>,
    /// Hours of observed idle time after which a worker is flagged.
    #[arg(long, default_value_t = 24)]
    idle_hours: u64,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// Give up the capacity an unfinished worker launch still holds, so the
    /// room can launch a worker again. tendd refuses while a live process
    /// still matches the launch; it never stops a process. Verify the old
    /// launcher has stopped first. Audited.
    Release {
        /// The launch id `tend workers` lists under launches.
        launch_id: String,
        /// Why it is safe to release, recorded in the audit log.
        #[arg(long)]
        reason: String,
    },
    /// Quit idle (or, with --error, errored) workers tend launched, after
    /// tendd confirms each has no open work. A dry run unless --execute.
    /// Each quit is the provider's own command, typed once into an empty
    /// prompt; nothing is forced, and the pane is kept.
    Prune {
        /// Hours a worker must have been observed idle.
        #[arg(long, default_value_t = 24)]
        idle_hours: u64,
        /// Also retire workers in an error state.
        #[arg(long)]
        error: bool,
        /// Restrict the plan and execution to this exact agent session ID.
        /// Repeat for several workers. Missing or ambiguous IDs stop the whole run.
        #[arg(long = "session-id", value_name = "ID")]
        session_ids: Vec<String>,
        /// Retire at most N workers this run, longest idle first. The rest
        /// stay eligible for a later run and are listed as deferred. Without
        /// it every eligible worker is in the plan.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        limit: Option<u64>,
        /// Quit the eligible workers. Without it only the plan is shown.
        #[arg(long)]
        execute: bool,
        #[arg(long)]
        json: bool,
    },
}

/// What `tend workers --json` prints: the inventory, plus launches that
/// still hold capacity without a registered worker. `launches` is `null`
/// when the daemon predates launch coordination, never an empty list
/// standing in for "could not tell".
#[derive(Serialize)]
struct Listing<'a> {
    #[serde(flatten)]
    inventory: &'a WorkerInventory,
    launches: Option<Vec<&'a WorkerSpawnView>>,
}

pub(crate) async fn run(args: Args, client: &Client) -> Result<()> {
    if let Some(Action::Prune {
        idle_hours,
        error,
        session_ids,
        limit,
        execute,
        json,
    }) = args.action
    {
        let limit = limit.map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        return prune(
            client,
            idle_hours,
            error,
            &session_ids,
            limit,
            execute,
            json,
        )
        .await;
    }
    if let Some(Action::Release { launch_id, reason }) = args.action {
        let origin = crate::watch::watch_collaboration_origin(crate::mcp::own_tmux_pane());
        client
            .collaboration_worker_spawn_release(&origin, &launch_id, &reason)
            .await
            .with_context(|| format!("releasing worker launch {launch_id}"))?;
        println!("released {launch_id}");
        return Ok(());
    }
    let inventory = client
        .collaboration_workers(args.idle_hours.saturating_mul(3600))
        .await
        .context("reading the worker inventory from tendd (an older daemon lacks it)")?;
    // Launch records come from the spawn coordinator. Only a daemon that
    // lacks it may show none; any other failure is reported, because an empty
    // list would hide the very launch that blocks a room.
    let supported = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("asking tendd what it supports")?
        .capabilities
        .iter()
        .any(|cap| cap == tend::collaboration::WORKER_SPAWN_RELEASE_CAPABILITY);
    let spawns = if supported {
        Some(
            client
                .collaboration_worker_spawns()
                .await
                .context("reading worker launch records from tendd")?,
        )
    } else {
        None
    };
    let launches = spawns
        .as_deref()
        .map(|spawns| unfinished(spawns, &inventory));
    if args.json {
        println!(
            "{}",
            serde_json::to_string(&Listing {
                inventory: &inventory,
                launches,
            })?
        );
    } else {
        print!("{}", render(&inventory));
        match &launches {
            Some(launches) => print!("{}", render_launches(launches)),
            None => println!(
                "\nLaunch records: not available from this tendd (it predates launch \
                 coordination); upgrade and restart it."
            ),
        }
    }
    Ok(())
}

/// Launches still holding capacity that the worker list does not already
/// account for. A bound launch is hidden only when its worker is listed: a
/// bound worker that started a new (protected) session still holds the
/// launch's capacity, and that launch is what a caller's `launch_pending`
/// points at.
fn unfinished<'a>(
    spawns: &'a [WorkerSpawnView],
    inventory: &WorkerInventory,
) -> Vec<&'a WorkerSpawnView> {
    let listed = |spawn: &WorkerSpawnView| {
        inventory.workers.iter().any(|worker| {
            spawn.pane.as_deref() == Some(worker.pane.as_str()) && spawn.room == worker.room
        })
    };
    spawns
        .iter()
        .filter(|spawn| {
            spawn.closed_at.is_none()
                && spawn.phase != WorkerSpawnPhase::Failed
                && !(spawn.phase == WorkerSpawnPhase::SessionBound && listed(spawn))
        })
        .collect()
}

fn render_launches(launches: &[&WorkerSpawnView]) -> String {
    if launches.is_empty() {
        return String::new();
    }
    let mut out = String::from("\nLaunches holding capacity:\n");
    for spawn in launches {
        let phase = wire_name(spawn.phase);
        let _ = writeln!(
            out,
            "  {}  {} {} in {}  {}  pane {}{}",
            spawn.launch_id,
            wire_name(spawn.agent_kind),
            spawn.role,
            spawn.room.window_id,
            phase,
            spawn.pane.as_deref().unwrap_or("-"),
            spawn
                .detail
                .as_deref()
                .map_or_else(String::new, |detail| format!(" — {detail}")),
        );
    }
    if launches
        .iter()
        .any(|spawn| spawn.phase == WorkerSpawnPhase::Uncertain)
    {
        out.push_str(
            "An uncertain launch blocks new workers of that kind in its room. Once \
             you have checked its launcher stopped, free it with \
             `tend workers release <launch-id> --reason <why>`.\n",
        );
    }
    out
}

fn duration(seconds: u64) -> String {
    match seconds {
        s if s >= 86_400 => format!("{}d{}h", s / 86_400, (s % 86_400) / 3600),
        s if s >= 3600 => format!("{}h", s / 3600),
        s => format!("{}m", s / 60),
    }
}

fn flag_label(flag: WorkerFlag) -> &'static str {
    match flag {
        WorkerFlag::Error => "error",
        WorkerFlag::LongIdle => "long-idle",
        WorkerFlag::PossibleOverlap => "possible-overlap",
    }
}

/// A kind or state as tend names it on the wire (`claude_code`, `idle`).
fn wire_name(value: impl Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The columns of one worker row, before alignment.
fn cells(worker: &WorkerEntry) -> [String; 7] {
    let place = match (&worker.tmux_session_name, &worker.window_name) {
        (Some(session), Some(window)) => format!("{session}:{window}"),
        _ => worker.room.window_id.clone(),
    };
    let role = if worker.roles.is_empty() {
        "-".to_owned()
    } else {
        worker.roles.join(",")
    };
    let state = if worker.pending {
        "registering".to_owned()
    } else {
        wire_name(worker.state)
    };
    let idle = worker
        .observed_idle
        .as_ref()
        .map_or_else(|| "-".to_owned(), |idle| duration(idle.seconds));
    let flags: Vec<&str> = worker.flags.iter().map(|f| flag_label(*f)).collect();
    [
        worker.pane.clone(),
        wire_name(worker.agent_kind),
        place,
        role,
        state,
        idle,
        format!(
            "q{} c{}  {}",
            worker.queued_requests,
            worker.claimed_requests,
            flags.join(",")
        ),
    ]
}

/// Rows aligned to their widest cell, so long room names keep columns.
fn table(rows: &[[String; 7]]) -> String {
    let mut widths = [0usize; 7];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        for (i, (cell, width)) in row.iter().zip(widths).enumerate() {
            if i + 1 == row.len() {
                line.push_str(cell);
            } else {
                let _ = write!(line, "{cell:<width$}  ");
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn render(inventory: &WorkerInventory) -> String {
    let mut out = String::new();
    if inventory.workers.is_empty() {
        out.push_str("No live workers.\n");
    } else {
        let header = [
            "PANE",
            "AGENT",
            "ROOM",
            "ROLE",
            "STATE",
            "IDLE",
            "OPEN  FLAGS",
        ]
        .map(str::to_owned);
        let rows: Vec<[String; 7]> = std::iter::once(header)
            .chain(inventory.workers.iter().map(cells))
            .collect();
        out.push_str(&table(&rows));
    }
    let error = inventory.flagged(WorkerFlag::Error);
    let idle = inventory.flagged(WorkerFlag::LongIdle);
    let overlap = inventory.flagged(WorkerFlag::PossibleOverlap);
    let _ = write!(
        out,
        "\n{} live worker(s); {} in error (not reused; a replacement may be spawned), \
         {} observed idle over {}, {} possibly overlapping.\n",
        inventory.workers.len(),
        error,
        idle,
        duration(inventory.idle_threshold_secs),
        overlap,
    );
    if idle > 0 {
        // Idle is a flag, not a verdict: tendd still refuses a worker with
        // open work, a primary, or one it cannot reach. Say which is which.
        let quiet = inventory
            .workers
            .iter()
            .filter(|w| {
                w.flags.contains(&WorkerFlag::LongIdle)
                    && w.queued_requests == 0
                    && w.claimed_requests == 0
            })
            .count();
        let _ = writeln!(
            out,
            "{quiet} of the {idle} long-idle worker(s) hold no open request. Only tendd \
             decides which can be retired: preview with `tend workers prune` (a dry run; \
             add --limit N to work through them a few at a time)."
        );
    }
    let _ = writeln!(
        out,
        "{} launch grant(s) on record, including finished sessions.",
        inventory.recorded_grants
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::collaboration::RoomId;
    use tend::event::{AgentKind, AgentState};

    fn worker(pane: &str, flags: Vec<WorkerFlag>) -> WorkerEntry {
        WorkerEntry {
            pane: pane.into(),
            agent_kind: AgentKind::Codex,
            agent_session_id: "s".into(),
            room: RoomId {
                host: "rmux".into(),
                socket: None,
                window_id: "@1".into(),
            },
            tmux_session_name: Some("tend".into()),
            window_name: Some("main".into()),
            roles: vec!["reviewer".into()],
            alias: None,
            state: AgentState::Error,
            pending: false,
            draining: false,
            observed_idle: None,
            queued_requests: 1,
            claimed_requests: 0,
            flags,
        }
    }

    #[test]
    fn render_names_each_finding_without_calling_it_a_failure() {
        let inventory = WorkerInventory {
            workers: vec![worker("rmux:%304", vec![WorkerFlag::Error])],
            idle_threshold_secs: 86_400,
            recorded_grants: 96,
        };
        let text = render(&inventory);
        assert!(text.contains("rmux:%304"), "{text}");
        assert!(text.contains("tend:main"), "{text}");
        assert!(text.contains("codex"), "{text}");
        assert!(text.contains("error"), "{text}");
        assert!(text.contains("q1 c0"), "{text}");
        assert!(text.contains("1 in error (not reused; a replacement may be spawned)"));
        assert!(text.contains("96 launch grant(s) on record, including finished sessions"));
        assert!(render(&WorkerInventory {
            workers: vec![],
            idle_threshold_secs: 3600,
            recorded_grants: 0
        })
        .starts_with("No live workers."));
    }

    fn spawn(id: &str, phase: WorkerSpawnPhase, closed: bool) -> WorkerSpawnView {
        let at = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        WorkerSpawnView {
            launch_id: id.into(),
            room: RoomId {
                host: "rmux".into(),
                socket: None,
                window_id: "@34".into(),
            },
            agent_kind: AgentKind::Codex,
            role: "reviewer".into(),
            phase,
            pane: None,
            socket: None,
            detail: Some("create result unknown".into()),
            lease_until: at,
            closed_at: closed.then_some(at),
        }
    }

    #[test]
    fn only_launches_still_holding_capacity_are_shown_with_how_to_free_them() {
        let mut bound = spawn("bound", WorkerSpawnPhase::SessionBound, false);
        bound.pane = Some("rmux:%5".into());
        // Bound, but its worker started a new protected session and is no
        // longer listed: it still holds capacity, so it must show.
        let mut orphaned = spawn("orphaned", WorkerSpawnPhase::SessionBound, false);
        orphaned.pane = Some("rmux:%6".into());
        let spawns = [
            bound,
            orphaned,
            spawn("failed", WorkerSpawnPhase::Failed, false),
            spawn("closed", WorkerSpawnPhase::Uncertain, true),
            spawn("stuck", WorkerSpawnPhase::Uncertain, false),
            spawn("starting", WorkerSpawnPhase::Launching, false),
        ];
        let mut listed = worker("rmux:%5", vec![]);
        listed.room.window_id = "@34".into();
        let inventory = WorkerInventory {
            workers: vec![listed],
            idle_threshold_secs: 3600,
            recorded_grants: 0,
        };
        let open = unfinished(&spawns, &inventory);
        assert_eq!(
            open.iter()
                .map(|s| s.launch_id.as_str())
                .collect::<Vec<_>>(),
            ["orphaned", "stuck", "starting"]
        );
        let text = render_launches(&open);
        assert!(
            text.contains("stuck  codex reviewer in @34  uncertain"),
            "{text}"
        );
        assert!(text.contains("create result unknown"), "{text}");
        assert!(
            text.contains("tend workers release <launch-id> --reason"),
            "{text}"
        );
        // Nothing uncertain, no release advice.
        assert!(!render_launches(&open[2..]).contains("release"));
        assert!(render_launches(&[]).is_empty());
    }

    #[test]
    fn columns_stay_aligned_past_a_long_room_name() {
        let mut long = worker("rmux:%1", vec![]);
        long.window_name = Some("RELEASE-1025-STREAMING".into());
        long.agent_kind = AgentKind::ClaudeCode;
        let text = render(&WorkerInventory {
            workers: vec![long, worker("rmux:%22", vec![WorkerFlag::LongIdle])],
            idle_threshold_secs: 3600,
            recorded_grants: 0,
        });
        let lines: Vec<&str> = text.lines().take(3).collect();
        let column = |line: &str| line.find("reviewer").unwrap();
        assert_eq!(column(lines[1]), column(lines[2]), "{text}");
        assert!(text.contains("claude_code"), "{text}");
    }

    /// A daemon that answers `collaboration_workers` and fails
    /// `collaboration_worker_spawns`, advertising `capabilities`.
    #[cfg(unix)]
    fn half_working_daemon(dir: &std::path::Path, capabilities: Vec<String>) -> Client {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
        let socket = dir.join("tendd.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let capabilities = capabilities.clone();
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut lines = BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let answer = match request["kind"].as_str().unwrap_or_default() {
                            "hello" => serde_json::json!({
                                "ok": true,
                                "capabilities": capabilities,
                                "protocol": tend::event::PROTOCOL_VERSION,
                            }),
                            "collaboration_workers" => serde_json::json!({
                                "ok": true,
                                "worker_inventory": {
                                    "workers": [],
                                    "idle_threshold_secs": 3600,
                                    "recorded_grants": 0,
                                },
                            }),
                            _ => serde_json::json!({"ok": false, "error": "coordinator busy"}),
                        };
                        let mut bytes = serde_json::to_vec(&answer).unwrap();
                        bytes.push(b'\n');
                        if writer.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Client::new(socket)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_launch_lookup_is_an_error_not_an_empty_list() {
        let list = || Args {
            action: None,
            idle_hours: 1,
            json: true,
        };
        let dir = tempfile::tempdir().unwrap();
        let client = half_working_daemon(
            dir.path(),
            vec![tend::collaboration::WORKER_SPAWN_RELEASE_CAPABILITY.into()],
        );
        let error = run(list(), &client).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("reading worker launch records"),
            "{error:#}"
        );
        // A daemon without launch coordination is not an error: it has none.
        let older = tempfile::tempdir().unwrap();
        let client = half_working_daemon(older.path(), Vec::new());
        run(list(), &client).await.unwrap();
    }

    #[test]
    fn prune_selection_is_exact_and_never_expands_eligibility() {
        use clap::Parser;
        use tend::collaboration::{WorkerDrainCandidate, WorkerDrainPlan, WorkerDrainTarget};
        #[derive(Parser)]
        struct TestCli {
            #[command(subcommand)]
            action: Action,
        }
        let Action::Prune {
            session_ids,
            execute,
            ..
        } = TestCli::try_parse_from([
            "workers",
            "prune",
            "--session-id",
            "one",
            "--session-id",
            "two",
        ])
        .unwrap()
        .action
        else {
            panic!("expected prune")
        };
        assert!(!execute);
        let candidate = |id: &str, eligible: bool| WorkerDrainCandidate {
            target: WorkerDrainTarget {
                session_id: id.into(),
                agent_kind: AgentKind::Codex,
                pane: "%1".into(),
                socket: None,
                room: RoomId {
                    host: "tmux".into(),
                    socket: None,
                    window_id: "@1".into(),
                },
            },
            state: AgentState::Idle,
            observed_idle_since: None,
            eligible,
            reason: if eligible {
                "eligible"
            } else {
                "active_child_work"
            }
            .into(),
        };
        let mut plan = WorkerDrainPlan {
            candidates: vec![
                candidate("one", true),
                candidate("two", false),
                candidate("one-new", true),
            ],
        };
        restrict_plan(&mut plan, &[]).unwrap();
        for missing in ["", "on", "gone"] {
            assert!(restrict_plan(&mut plan, &["one".into(), missing.into()]).is_err());
            assert_eq!(plan.candidates.len(), 3);
        }
        restrict_plan(&mut plan, &session_ids).unwrap();
        assert_eq!(plan.candidates.len(), 2);
        assert_eq!(plan.candidates[0].target.session_id, "one");
        assert!(!plan.candidates[1].eligible);
        plan.candidates.push(candidate("one", true));
        assert!(restrict_plan(&mut plan, &session_ids).is_err());
    }

    #[test]
    fn the_plan_separates_what_would_go_from_what_stays() {
        use tend::collaboration::{WorkerDrainCandidate, WorkerDrainPlan, WorkerDrainTarget};
        let now = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let candidate = |pane: &str, eligible: bool, reason: &str| WorkerDrainCandidate {
            target: WorkerDrainTarget {
                session_id: "s".into(),
                agent_kind: AgentKind::Codex,
                pane: pane.into(),
                socket: None,
                room: RoomId {
                    host: "rmux".into(),
                    socket: None,
                    window_id: "@1".into(),
                },
            },
            state: AgentState::Idle,
            observed_idle_since: eligible.then_some(now - time::Duration::hours(50)),
            eligible,
            reason: reason.into(),
        };
        let text = render_plan(
            &WorkerDrainPlan {
                candidates: vec![
                    candidate("rmux:%133", true, "eligible"),
                    candidate("rmux:%174", false, "open_requests_or_reply_wakes"),
                    candidate("rmux:%16", false, "primary"),
                    candidate("rmux:%17", false, "primary"),
                ],
            },
            now,
        );
        assert!(
            text.contains("Would retire (dry run):\n  rmux:%133  codex  idle 2d2h\n"),
            "{text}"
        );
        assert!(
            text.contains("Kept:\n  rmux:%174  codex  open_requests_or_reply_wakes\n"),
            "{text}"
        );
        assert!(!text.contains("%16"), "{text}");
        assert!(
            text.contains("(2 primary session(s) are never retired.)"),
            "{text}"
        );
        assert!(text.contains("Re-run with --execute"), "{text}");
        let none = render_plan(
            &WorkerDrainPlan {
                candidates: vec![candidate("rmux:%1", false, "busy")],
            },
            now,
        );
        assert!(
            none.starts_with(
                "1 candidate(s) checked: 0 eligible, 1 kept, 0 primary.\n\
                 No worker can be retired now."
            ),
            "{none}"
        );
        assert!(!none.contains("--execute"), "{none}");
        let mut errored = candidate("rmux:%9", true, "eligible");
        errored.state = AgentState::Error;
        errored.observed_idle_since = None;
        let text = render_plan(
            &WorkerDrainPlan {
                candidates: vec![errored],
            },
            now,
        );
        assert!(text.contains("  rmux:%9  codex  error\n"), "{text}");
    }

    fn drain_candidate(
        session: &str,
        eligible: bool,
        reason: &str,
        idle_hours: Option<i64>,
    ) -> tend::collaboration::WorkerDrainCandidate {
        let now = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        tend::collaboration::WorkerDrainCandidate {
            target: tend::collaboration::WorkerDrainTarget {
                session_id: session.into(),
                agent_kind: AgentKind::Codex,
                pane: format!("rmux:%{session}"),
                socket: None,
                room: RoomId {
                    host: "rmux".into(),
                    socket: None,
                    window_id: "@1".into(),
                },
            },
            state: if idle_hours.is_some() {
                AgentState::Idle
            } else {
                AgentState::Error
            },
            observed_idle_since: idle_hours.map(|h| now - time::Duration::hours(h)),
            eligible,
            reason: reason.into(),
        }
    }

    #[test]
    fn limit_keeps_the_longest_idle_and_never_widens_eligibility() {
        use clap::Parser;
        use tend::collaboration::WorkerDrainPlan;
        #[derive(Parser)]
        struct TestCli {
            #[command(subcommand)]
            action: Action,
        }
        let fresh = || WorkerDrainPlan {
            candidates: vec![
                drain_candidate("a", true, "eligible", Some(30)),
                drain_candidate("b", false, "open_requests_or_reply_wakes", Some(90)),
                drain_candidate("c", true, "eligible", None),
                drain_candidate("d", true, "eligible", Some(70)),
                drain_candidate("e", false, "primary", Some(99)),
            ],
        };
        let eligible = |plan: &WorkerDrainPlan| -> Vec<String> {
            plan.candidates
                .iter()
                .filter(|c| c.eligible)
                .map(|c| c.target.session_id.clone())
                .collect()
        };
        // No limit: the daemon's plan, untouched.
        let mut plan = fresh();
        limit_plan(&mut plan, None);
        assert_eq!(eligible(&plan), ["a", "c", "d"]);
        // Limit 2: the two longest idle; the errored one (no age) goes last.
        let mut plan = fresh();
        limit_plan(&mut plan, Some(2));
        assert_eq!(eligible(&plan), ["a", "d"]);
        assert_eq!(plan.candidates[2].reason, DEFERRED_BY_LIMIT);
        // Kept reasons from tendd are never rewritten.
        assert_eq!(plan.candidates[1].reason, "open_requests_or_reply_wakes");
        assert_eq!(plan.candidates[4].reason, "primary");
        // A limit above the eligible count changes nothing.
        let mut plan = fresh();
        limit_plan(&mut plan, Some(10));
        assert_eq!(eligible(&plan), ["a", "c", "d"]);
        // The CLI refuses a zero limit rather than retiring nothing silently.
        assert!(TestCli::try_parse_from(["workers", "prune", "--limit", "0"]).is_err());
        let Action::Prune { limit, execute, .. } = TestCli::try_parse_from(["workers", "prune"])
            .unwrap()
            .action
        else {
            panic!("expected prune")
        };
        assert_eq!(
            (limit, execute),
            (None, false),
            "defaults stay a full dry run"
        );
    }

    #[test]
    fn json_dry_run_adds_an_exact_bounded_selection_without_changing_the_plan() {
        use clap::Parser;
        use tend::collaboration::WorkerDrainPlan;
        #[derive(Parser)]
        struct TestCli {
            #[command(subcommand)]
            action: Action,
        }
        let mut plan = WorkerDrainPlan {
            candidates: vec![
                drain_candidate("a", true, "eligible", Some(30)),
                drain_candidate("b", false, "busy", Some(90)),
                drain_candidate("c", true, "eligible", None),
                drain_candidate("d", true, "eligible", Some(70)),
                drain_candidate("e", false, "primary", Some(99)),
                drain_candidate("f", true, "eligible", Some(50)),
            ],
        };
        limit_plan(&mut plan, Some(2));
        let before = serde_json::to_value(&plan).unwrap();
        let selection = prune_selection(&plan, 24, true, Some(2));
        assert_eq!(selection.session_ids, ["d", "f"], "longest idle first");
        assert_eq!(selection.deferred_session_ids, ["a", "c"], "errored last");
        assert_eq!(
            (
                selection.candidates,
                selection.eligible,
                selection.deferred_by_limit,
                selection.kept,
                selection.primary
            ),
            (6, 2, 2, 1, 1)
        );
        assert!(selection.dry_run);
        assert_eq!(
            selection.execute_argv.as_deref().unwrap(),
            [
                "tend",
                "workers",
                "prune",
                "--idle-hours",
                "24",
                "--error",
                "--session-id",
                "d",
                "--session-id",
                "f",
                "--execute"
            ]
        );
        assert_eq!(
            selection.execute_command.as_deref(),
            Some(
                "tend workers prune --idle-hours 24 --error \
                 --session-id d --session-id f --execute"
            )
        );
        // Additive: every existing key is still there, byte for byte.
        let output = serde_json::to_value(PlanOutput {
            plan: &plan,
            selection,
        })
        .unwrap();
        assert_eq!(output["candidates"], before["candidates"]);
        assert_eq!(output["selection"]["eligible"], 2);
        assert_eq!(output["selection"]["limit"], 2);

        // The printed argv re-parses into exactly the fenced selection, and
        // never with a limit or anything broader.
        let argv = prune_selection(&plan, 24, false, Some(2))
            .execute_argv
            .unwrap();
        assert!(!argv.contains(&"--error".to_string()));
        let Action::Prune {
            session_ids,
            limit,
            execute,
            error,
            idle_hours,
            ..
        } = TestCli::try_parse_from(&argv[1..]).unwrap().action
        else {
            panic!("expected prune")
        };
        assert_eq!(
            (session_ids, limit, execute, error, idle_hours),
            (
                vec!["d".to_string(), "f".to_string()],
                None,
                true,
                false,
                24
            )
        );
    }

    #[test]
    fn json_dry_run_selection_is_empty_and_inert_when_nothing_is_eligible() {
        use tend::collaboration::WorkerDrainPlan;
        let plan = WorkerDrainPlan {
            candidates: vec![
                drain_candidate("b", false, "busy", Some(1)),
                drain_candidate("p", false, "primary", Some(5)),
            ],
        };
        let selection = prune_selection(&plan, 48, false, None);
        assert!(selection.session_ids.is_empty());
        assert!(selection.execute_argv.is_none() && selection.execute_command.is_none());
        assert_eq!((selection.kept, selection.primary), (1, 1));
        let empty = prune_selection(&WorkerDrainPlan { candidates: vec![] }, 24, false, None);
        assert_eq!(empty.candidates, 0);
        assert!(empty.execute_command.is_none());
    }

    #[test]
    fn printed_prune_command_quotes_unusual_session_ids() {
        use tend::collaboration::WorkerDrainPlan;
        assert_eq!(shell_word("019a-b_c.d:e"), "019a-b_c.d:e");
        assert_eq!(shell_word("a b"), "'a b'");
        assert_eq!(shell_word("x';rm -rf ~;'"), "'x'\\'';rm -rf ~;'\\'''");
        assert_eq!(shell_word("$(id)"), "'$(id)'");
        assert_eq!(shell_word(""), "''");
        // zsh expands a leading `=word`; never pass it through bare.
        assert_eq!(shell_word("=ls"), "'=ls'");
        let plan = WorkerDrainPlan {
            candidates: vec![drain_candidate("odd id", true, "eligible", Some(30))],
        };
        let selection = prune_selection(&plan, 24, false, None);
        assert_eq!(selection.execute_argv.unwrap()[6], "odd id", "argv is raw");
        assert!(selection
            .execute_command
            .unwrap()
            .contains("--session-id 'odd id' --execute"));
    }

    #[test]
    fn an_unreplayable_session_id_withholds_the_execute_command() {
        use tend::collaboration::WorkerDrainPlan;
        for bad in [
            "-x",
            "--execute",
            "",
            "  ",
            "a\nb",
            "a\u{1b}[2Jb",
            "tab\there",
        ] {
            let plan = WorkerDrainPlan {
                candidates: vec![
                    drain_candidate("ok", true, "eligible", Some(40)),
                    drain_candidate(bad, true, "eligible", Some(30)),
                ],
            };
            let selection = prune_selection(&plan, 24, false, None);
            assert_eq!(
                selection.session_ids,
                ["ok", bad],
                "still reported: {bad:?}"
            );
            assert!(
                selection.execute_argv.is_none() && selection.execute_command.is_none(),
                "no command for {bad:?}"
            );
        }
        // An inner hyphen is an ordinary ID and still replays.
        let plan = WorkerDrainPlan {
            candidates: vec![drain_candidate("a-b", true, "eligible", Some(30))],
        };
        assert!(prune_selection(&plan, 24, false, None)
            .execute_argv
            .is_some());
    }

    #[test]
    fn a_large_plan_reports_candidates_apart_from_eligible_and_stays_bounded() {
        use tend::collaboration::WorkerDrainPlan;
        let now = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let mut candidates = Vec::new();
        for i in 0..3 {
            candidates.push(drain_candidate(
                &format!("e{i}"),
                true,
                "eligible",
                Some(48),
            ));
        }
        for i in 0..30 {
            candidates.push(drain_candidate(&format!("k{i}"), false, "busy", Some(1)));
        }
        for i in 0..4 {
            candidates.push(drain_candidate(
                &format!("o{i}"),
                false,
                "open_requests_or_reply_wakes",
                Some(30),
            ));
        }
        for i in 0..20 {
            candidates.push(drain_candidate(&format!("p{i}"), false, "primary", Some(5)));
        }
        let mut plan = WorkerDrainPlan { candidates };
        limit_plan(&mut plan, Some(1));
        let text = render_plan(&plan, now);
        let counts =
            "57 candidate(s) checked: 1 eligible, 34 kept, 2 deferred by --limit, 20 primary.\n";
        assert!(text.starts_with(counts), "{text}");
        assert!(
            text.contains("… and 16 more (`--json` lists every one)"),
            "{text}"
        );
        assert!(
            text.contains(
                "Kept by reason: busy 30, open_requests_or_reply_wakes 4, deferred_by_limit 2"
            ),
            "{text}"
        );
        assert!(text.lines().count() < 40, "bounded: {text}");
        assert!(text.contains("1 worker(s) eligible"), "{text}");
    }

    #[test]
    fn the_listing_tells_idle_apart_from_retirable() {
        let mut busy = worker("rmux:%2", vec![WorkerFlag::LongIdle]);
        busy.queued_requests = 2;
        let mut quiet = worker("rmux:%3", vec![WorkerFlag::LongIdle]);
        quiet.queued_requests = 0;
        let text = render(&WorkerInventory {
            workers: vec![busy, quiet],
            idle_threshold_secs: 86_400,
            recorded_grants: 0,
        });
        assert!(
            text.contains("1 of the 2 long-idle worker(s) hold no open request"),
            "{text}"
        );
        assert!(text.contains("`tend workers prune` (a dry run"), "{text}");
        let calm = render(&WorkerInventory {
            workers: vec![worker("rmux:%4", vec![])],
            idle_threshold_secs: 86_400,
            recorded_grants: 0,
        });
        assert!(!calm.contains("tend workers prune"), "{calm}");
    }

    #[test]
    fn prune_results_count_each_outcome_and_flag_the_unfinished() {
        let r = |outcome: &str| Pruned {
            pane: "rmux:%1".into(),
            agent: "codex".into(),
            outcome: outcome.into(),
            detail: String::new(),
        };
        let results = [
            r("exited"),
            r("refused"),
            r("skipped"),
            r("left_running"),
            r("uncertain"),
            r("failed"),
        ];
        let text = render_pruned(&results);
        assert!(
            text.contains(
                "1 exited, 2 refused or skipped (nothing typed), 1 failed to reserve, \
                 1 left running, 1 uncertain."
            ),
            "{text}"
        );
        assert!(!r("exited").unfinished() && !r("refused").unfinished());
        assert!(r("left_running").unfinished() && r("uncertain").unfinished());
        assert!(
            r("failed").unfinished(),
            "a failed reservation must not exit 0"
        );
        assert_eq!(render_pruned(&[]), "No worker was eligible.\n");
    }

    #[test]
    fn durations_read_in_days_hours_or_minutes() {
        assert_eq!(duration(2 * 86_400 + 3 * 3600), "2d3h");
        assert_eq!(duration(5 * 3600 + 59), "5h");
        assert_eq!(duration(600), "10m");
    }
}

/// One worker's result in `prune --execute`.
#[derive(Debug, Serialize, PartialEq, Eq)]
struct Pruned {
    pane: String,
    agent: String,
    outcome: String,
    detail: String,
}

impl Pruned {
    /// Left in a state someone should look at.
    fn unfinished(&self) -> bool {
        matches!(
            self.outcome.as_str(),
            "left_running" | "uncertain" | "failed"
        )
    }
}

/// Resolve every selection before acquiring the first worker. A reused pane
/// must never substitute for a session that vanished since the dry run.
fn restrict_plan(
    plan: &mut tend::collaboration::WorkerDrainPlan,
    session_ids: &[String],
) -> Result<()> {
    if session_ids.is_empty() {
        return Ok(());
    }
    let selected: std::collections::HashSet<_> = session_ids.iter().map(String::as_str).collect();
    let mut seen = std::collections::HashSet::new();
    for candidate in &plan.candidates {
        let id = candidate.target.session_id.as_str();
        if selected.contains(id) && !seen.insert(id) {
            anyhow::bail!("ambiguous session ID {id:?}; refresh the worker plan");
        }
    }
    for id in session_ids {
        if id.trim().is_empty() || !seen.contains(id.as_str()) {
            anyhow::bail!(
                "session ID {id:?} missing from the current plan; run `tend workers prune` again"
            );
        }
    }
    plan.candidates
        .retain(|c| selected.contains(c.target.session_id.as_str()));
    Ok(())
}

/// The reason a candidate tendd found eligible carries when `--limit` left it
/// for a later run.
const DEFERRED_BY_LIMIT: &str = "deferred_by_limit";

/// Keep at most `limit` eligible candidates, longest observed idle first
/// (errored ones, which have no idle age, after them; ties in daemon order).
/// The rest stay in the plan, marked not eligible with
/// [`DEFERRED_BY_LIMIT`]. Only narrows: never makes a candidate eligible.
fn limit_plan(plan: &mut tend::collaboration::WorkerDrainPlan, limit: Option<usize>) {
    let Some(limit) = limit else {
        return;
    };
    let mut eligible: Vec<usize> = plan
        .candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.eligible)
        .map(|(i, _)| i)
        .collect();
    // Stable sort: `None` (no idle age) after every `Some`, oldest first.
    eligible.sort_by_key(|&i| {
        let since = plan.candidates[i].observed_idle_since;
        (since.is_none(), since)
    });
    for &i in eligible.iter().skip(limit) {
        let candidate = &mut plan.candidates[i];
        candidate.eligible = false;
        candidate.reason = DEFERRED_BY_LIMIT.into();
    }
}

/// What `tend workers prune --json` prints without `--execute`: the daemon's
/// plan, unchanged, plus an additive `selection` an automation can act on
/// without re-deriving the counts. Nothing here runs anything.
#[derive(Serialize)]
struct PlanOutput<'a> {
    #[serde(flatten)]
    plan: &'a tend::collaboration::WorkerDrainPlan,
    selection: PruneSelection,
}

/// The exact, bounded selection a dry run would retire. `session_ids` is in
/// retirement order (longest idle first). `execute_argv` re-runs the same
/// policy fenced to exactly those IDs: tendd re-plans and rechecks each one,
/// a missing ID stops the whole run, and nothing outside the list is touched.
/// It is `null` when nothing is eligible, or when any selected ID could not
/// be replayed safely (blank, leading `-`, or a control character).
#[derive(Debug, Serialize)]
struct PruneSelection {
    dry_run: bool,
    idle_hours: u64,
    allow_error: bool,
    limit: Option<usize>,
    candidates: usize,
    eligible: usize,
    deferred_by_limit: usize,
    kept: usize,
    primary: usize,
    session_ids: Vec<String>,
    deferred_session_ids: Vec<String>,
    execute_argv: Option<Vec<String>>,
    execute_command: Option<String>,
}

/// Candidate indices in retirement order: longest observed idle first, then
/// the errored ones (no idle age), ties in daemon order.
fn retirement_order(
    plan: &tend::collaboration::WorkerDrainPlan,
    keep: impl Fn(&tend::collaboration::WorkerDrainCandidate) -> bool,
) -> Vec<&tend::collaboration::WorkerDrainCandidate> {
    let mut picked: Vec<_> = plan.candidates.iter().filter(|c| keep(c)).collect();
    picked.sort_by_key(|c| (c.observed_idle_since.is_none(), c.observed_idle_since));
    picked
}

/// One shell word: plain when it has only safe characters, else POSIX
/// single-quoted, so a printed command never splits or expands an ID.
pub(crate) fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/' | '%' | '@')
        });
    if plain {
        word.to_owned()
    } else {
        tend::work_control::shell_quote(word)
    }
}

/// Whether `--session-id ID` replays as exactly this ID: clap reads a leading
/// `-` as a flag, `restrict_plan` refuses a blank ID, and a control character
/// would garble the printed command. Any such ID withholds the whole command
/// rather than offer one that fails or selects something else.
fn replayable_id(id: &str) -> bool {
    !id.trim().is_empty() && !id.starts_with('-') && !id.chars().any(char::is_control)
}

fn prune_selection(
    plan: &tend::collaboration::WorkerDrainPlan,
    idle_hours: u64,
    allow_error: bool,
    limit: Option<usize>,
) -> PruneSelection {
    let session_ids: Vec<String> = retirement_order(plan, |c| c.eligible)
        .into_iter()
        .map(|c| c.target.session_id.clone())
        .collect();
    let deferred_session_ids: Vec<String> =
        retirement_order(plan, |c| !c.eligible && c.reason == DEFERRED_BY_LIMIT)
            .into_iter()
            .map(|c| c.target.session_id.clone())
            .collect();
    let primary = plan
        .candidates
        .iter()
        .filter(|c| !c.eligible && c.reason == "primary")
        .count();
    let kept = plan.candidates.len() - session_ids.len() - deferred_session_ids.len() - primary;
    let replayable = !session_ids.is_empty() && session_ids.iter().all(|id| replayable_id(id));
    let execute_argv = replayable.then(|| {
        let mut argv: Vec<String> = ["tend", "workers", "prune", "--idle-hours"]
            .map(String::from)
            .into();
        argv.push(idle_hours.to_string());
        if allow_error {
            argv.push("--error".into());
        }
        for id in &session_ids {
            argv.push("--session-id".into());
            argv.push(id.clone());
        }
        argv.push("--execute".into());
        argv
    });
    let execute_command = execute_argv.as_ref().map(|argv| {
        argv.iter()
            .map(|w| shell_word(w))
            .collect::<Vec<_>>()
            .join(" ")
    });
    PruneSelection {
        dry_run: true,
        idle_hours,
        allow_error,
        limit,
        candidates: plan.candidates.len(),
        eligible: session_ids.len(),
        deferred_by_limit: deferred_session_ids.len(),
        kept,
        primary,
        session_ids,
        deferred_session_ids,
        execute_argv,
        execute_command,
    }
}

async fn prune(
    client: &Client,
    idle_hours: u64,
    allow_error: bool,
    session_ids: &[String],
    limit: Option<usize>,
    execute: bool,
    json: bool,
) -> Result<()> {
    use tend::collaboration::{WorkerDrainAcquire, WorkerDrainPolicy, WorkerDrainTarget};
    let origin = crate::watch::watch_collaboration_origin(crate::mcp::own_tmux_pane());
    let policy = WorkerDrainPolicy {
        min_observed_idle_secs: idle_hours.saturating_mul(3600),
        allow_error,
    };
    // Only the daemon judges eligibility. Selection can narrow its plan.
    let mut plan = client
        .worker_drain_plan(&origin, &policy)
        .await
        .context("asking tendd which workers can be retired (an older daemon lacks it)")?;
    restrict_plan(&mut plan, session_ids)?;
    limit_plan(&mut plan, limit);
    let deferred = plan
        .candidates
        .iter()
        .filter(|c| c.reason == DEFERRED_BY_LIMIT)
        .count();
    if !execute {
        if json {
            let output = PlanOutput {
                plan: &plan,
                selection: prune_selection(&plan, idle_hours, allow_error, limit),
            };
            println!("{}", serde_json::to_string(&output)?);
        } else {
            print!("{}", render_plan(&plan, time::OffsetDateTime::now_utc()));
        }
        return Ok(());
    }
    let mut results = Vec::new();
    for candidate in plan.candidates.iter().filter(|c| c.eligible) {
        let target: &WorkerDrainTarget = &candidate.target;
        let agent = wire_name(target.agent_kind);
        let result = match client.worker_drain_acquire(&origin, target, &policy).await {
            Ok(WorkerDrainAcquire::Skipped { reason }) => Pruned {
                pane: target.pane.clone(),
                agent,
                outcome: "skipped".into(),
                detail: reason,
            },
            Ok(WorkerDrainAcquire::Acquired { token }) => {
                let operation = uuid::Uuid::new_v4().to_string();
                match client.worker_drain_stop(&origin, &token, &operation).await {
                    Ok(stop) => Pruned {
                        pane: target.pane.clone(),
                        agent,
                        outcome: wire_name(stop.outcome),
                        detail: stop.drain.detail,
                    },
                    // The stop may still be running in tendd: never call it
                    // done or abort it from here.
                    Err(error) => Pruned {
                        pane: target.pane.clone(),
                        agent,
                        outcome: "uncertain".into(),
                        detail: format!(
                            "lost contact during the stop ({error}); check `tend workers`"
                        ),
                    },
                }
            }
            Err(error) => Pruned {
                pane: target.pane.clone(),
                agent,
                // Not the daemon's decision to skip: the reservation failed.
                outcome: "failed".into(),
                detail: format!("could not reserve: {error}"),
            },
        };
        results.push(result);
    }
    if json {
        println!("{}", serde_json::to_string(&results)?);
    } else {
        print!("{}", render_pruned(&results));
        if deferred > 0 {
            println!(
                "{deferred} more eligible worker(s) left for a later run by --limit; \
                 run `tend workers prune` again to see them."
            );
        }
    }
    if results.iter().any(Pruned::unfinished) {
        // Unfinished, not failed: the same exit as other partial results.
        std::process::exit(2);
    }
    Ok(())
}

/// Rows per section of the human-readable plan; `--json` lists all.
const MAX_PLAN_ROWS: usize = 20;

fn more_rows(out: &mut String, total: usize) {
    if total > MAX_PLAN_ROWS {
        let _ = writeln!(
            out,
            "  … and {} more (`--json` lists every one)",
            total - MAX_PLAN_ROWS
        );
    }
}

fn render_plan(plan: &tend::collaboration::WorkerDrainPlan, now: time::OffsetDateTime) -> String {
    let mut out = String::new();
    let eligible: Vec<_> = plan.candidates.iter().filter(|c| c.eligible).collect();
    // Primaries are never retired; listing each one only buries the rest.
    let primaries = plan
        .candidates
        .iter()
        .filter(|c| !c.eligible && c.reason == "primary")
        .count();
    let kept: Vec<_> = plan
        .candidates
        .iter()
        .filter(|c| !c.eligible && c.reason != "primary")
        .collect();
    let deferred = kept
        .iter()
        .filter(|c| c.reason == DEFERRED_BY_LIMIT)
        .count();
    // Candidates are every worker tendd looked at, not what it would retire:
    // name both numbers so a large candidate count is not read as backlog.
    let _ = writeln!(
        out,
        "{} candidate(s) checked: {} eligible, {} kept{}, {} primary.",
        plan.candidates.len(),
        eligible.len(),
        kept.len() - deferred,
        if deferred > 0 {
            format!(", {deferred} deferred by --limit")
        } else {
            String::new()
        },
        primaries,
    );
    if eligible.is_empty() {
        out.push_str("No worker can be retired now.\n");
    } else {
        out.push_str("Would retire (dry run):\n");
        for c in eligible.iter().take(MAX_PLAN_ROWS) {
            // Only an idle worker has an idle age; an errored one says so.
            let idle = c.observed_idle_since.map_or_else(
                || wire_name(c.state),
                |since| {
                    let secs = u64::try_from((now - since).whole_seconds()).unwrap_or(0);
                    format!("idle {}", duration(secs))
                },
            );
            let _ = writeln!(
                out,
                "  {}  {}  {}",
                c.target.pane,
                wire_name(c.target.agent_kind),
                idle
            );
            let _ = writeln!(
                out,
                "    session ID: {}",
                c.target.session_id.escape_default()
            );
        }
        more_rows(&mut out, eligible.len());
    }
    if !kept.is_empty() {
        out.push_str("Kept:\n");
        for c in kept.iter().take(MAX_PLAN_ROWS) {
            let _ = writeln!(
                out,
                "  {}  {}  {}",
                c.target.pane,
                wire_name(c.target.agent_kind),
                c.reason
            );
        }
        more_rows(&mut out, kept.len());
        // Per reason, so a long list still says why at a glance.
        let mut reasons: Vec<(&str, usize)> = Vec::new();
        for c in &kept {
            match reasons.iter_mut().find(|(r, _)| *r == c.reason) {
                Some((_, n)) => *n += 1,
                None => reasons.push((c.reason.as_str(), 1)),
            }
        }
        if kept.len() > MAX_PLAN_ROWS || reasons.len() > 1 {
            reasons.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            let summary: Vec<String> = reasons.iter().map(|(r, n)| format!("{r} {n}")).collect();
            let _ = writeln!(out, "Kept by reason: {}", summary.join(", "));
        }
    }
    if primaries > 0 {
        let _ = writeln!(out, "({primaries} primary session(s) are never retired.)");
    }
    if !eligible.is_empty() {
        let _ = writeln!(
            out,
            "\n{} worker(s) eligible. Re-run with --execute to quit eligible workers. \
             Add --session-id ID for each worker to limit the run. Each gets \
             its own quit command once, only at an empty prompt, and its pane is kept.",
            eligible.len()
        );
    }
    out
}

fn render_pruned(results: &[Pruned]) -> String {
    if results.is_empty() {
        return "No worker was eligible.\n".into();
    }
    let mut out = String::new();
    for r in results {
        let _ = writeln!(out, "{}  {}  {}  {}", r.pane, r.agent, r.outcome, r.detail);
    }
    let count = |o: &str| results.iter().filter(|r| r.outcome == o).count();
    let _ = writeln!(
        out,
        "\n{} exited, {} refused or skipped (nothing typed), {} failed to reserve, \
         {} left running, {} uncertain.",
        count("exited"),
        count("refused") + count("skipped"),
        count("failed"),
        count("left_running"),
        count("uncertain"),
    );
    out
}
