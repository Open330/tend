//! The board's rules, case by case, against Tend for Mac's `FleetBoard`
//! (apps/tend-macos/Tests/FleetHomeTests.swift covers the same ground).

use super::*;
use serde_json::json;

fn now() -> OffsetDateTime {
    OffsetDateTime::parse("2026-11-16T09:00:00Z", &Rfc3339).unwrap()
}

fn at(minutes_ago: i64) -> String {
    (now() - Duration::minutes(minutes_ago))
        .format(&Rfc3339)
        .unwrap()
}

fn agent(session: &str, pane: &str, state: &str, prompt: &str, minutes_ago: i64) -> Value {
    json!({
        "agent_session_id": session, "kind": "claude_code", "pane": pane, "tmux_socket": "s",
        "state": state, "last_prompt": prompt, "state_entered_at": at(minutes_ago),
    })
}

fn pane(id: &str, path: &str) -> Value {
    json!({"pane_id": id, "socket": "s", "window_id": "@1", "current_path": path})
}

fn host(alias: &str, local: bool, agents: Vec<Value>, panes: Vec<Value>) -> BoardHost {
    BoardHost {
        alias: alias.into(),
        node_id: None,
        local,
        state: "online".into(),
        error: None,
        mode: None,
        tend_version: None,
        agents,
        panes,
        projects: ProjectObservation::default(),
    }
}

fn board(input: BoardInput) -> Value {
    build(&BoardInput {
        now: Some(now()),
        ..input
    })
}

fn items(board: &Value, lane: &str) -> Vec<Value> {
    board["lanes"][lane]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap().clone())
        .collect()
}

#[test]
fn remote_provider_approval_is_classified_without_a_local_action_card() {
    let b = board(BoardInput {
        hosts: vec![host(
            "mini",
            false,
            vec![agent("a", "%1", "waiting_choice", "check status", 10)],
            vec![pane("%1", "/w/tend")],
        )],
        decisions: vec![json!({
            "alias": "mini",
            "local": false,
            "queue": {"items": [{
                "kind": "agent_waiting", "session_id": "a", "state": "waiting_choice",
                "provider_approvals": [{"id": "approval"}]
            }]}
        })],
        ..Default::default()
    });
    let turn = items(&b, "needs_you");
    assert_eq!(turn[0]["id"], "agent:mini:a");
    assert_eq!(turn[0]["has_provider_approval"], true);
    assert_eq!(turn[0]["provider_approvals"], json!([]));
}

#[test]
fn solo_agents_take_the_lane_of_their_state() {
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![
                agent("w", "%1", "working", "port the board", 2),
                agent("q", "%2", "waiting_input", "pick a font", 5),
                json!({"agent_session_id": "d", "kind": "codex", "pane": "%3", "tmux_socket": "s", "state": "idle",
                       "last_prompt": "fix toast", "last_response": "Done: toast fixed\nmore", "state_entered_at": at(10)}),
                agent("x", "%4", "stopped", "gone", 1),
            ],
            vec![
                pane("%1", "/w/tend"),
                pane("%2", "/w/site"),
                pane("%3", "/w/tend"),
            ],
        )],
        ..Default::default()
    });
    let running = items(&b, "running");
    assert_eq!(running.len(), 1);
    assert_eq!(running[0]["title"], "port the board");
    assert_eq!(running[0]["repo"], "tend");
    assert_eq!(running[0]["id"], "agent:mba:w");
    let turn = items(&b, "needs_you");
    assert_eq!(turn[0]["id"], "agent:mba:q");
    assert_eq!(turn[0]["stages"][0]["state"], "needs_you");
    let finished = items(&b, "finished");
    assert_eq!(finished[0]["headline"], "Done: toast fixed");
    assert_eq!(finished[0]["stages"][0]["name"], "codex");
    assert_eq!(b["agent_count"], 3, "a stopped agent is not on the board");
}

#[test]
fn a_working_row_tend_no_longer_vouches_for_is_unknown_not_working() {
    let mut silent = agent("u", "%1", "working", "resume", 300);
    silent["working_unverified_since"] = json!(at(5));
    // A mark from an earlier stretch of Working is not read.
    let mut stale_mark = agent("w", "%2", "working", "port the board", 2);
    stale_mark["working_unverified_since"] = json!(at(60));
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![silent, stale_mark],
            vec![pane("%1", "/w/tend"), pane("%2", "/w/site")],
        )],
        ..Default::default()
    });
    let running = items(&b, "running");
    let unit = |id: &str| running.iter().find(|u| u["id"] == id).cloned().unwrap();
    let unknown = unit("agent:mba:u");
    assert_eq!(unknown["stages"][0]["state"], "waiting", "not running");
    assert_eq!(unknown["focus"]["status"]["status"], "unknown");
    assert_eq!(unit("agent:mba:w")["stages"][0]["state"], "running");
}

#[test]
fn managed_units_without_workspaces_group_by_checkout_identity() {
    let local = host("mba", true, Vec::new(), Vec::new());
    let input = BoardInput {
        hosts: vec![local],
        ..Default::default()
    };
    let make = |work: &str, cwd: &str| {
        let run = json!({ "cwd": cwd });
        managed_unit(
            &Group {
                workspace: String::new(),
                work: work.into(),
                run: Some(&run),
                participants: Vec::new(),
            },
            &[],
            &input,
        )
    };
    let left = make("one", "/left/app");
    let right = make("two", "/right/app");
    let same = make("three", "/left/app");
    assert_eq!(left.project(), Some("app"));
    assert_eq!(right.project(), Some("app"));
    assert_eq!(left.project_id(), same.project_id());
    assert_ne!(left.project_id(), right.project_id());
    assert!(left.project_id().unwrap().starts_with("checkout:"));
}

#[test]
fn a_pipeline_run_groups_its_agents_into_one_unit_with_stages() {
    let mut impl_pane = pane("%1", "/w/tend");
    impl_pane["workspace_id"] = json!("tend");
    impl_pane["work_id"] = json!("fix-login");
    impl_pane["agent_alias"] = json!("impl");
    impl_pane["session"] = json!("tend");
    impl_pane["window_index"] = json!("1");
    impl_pane["pane_index"] = json!("0");
    let mut review_pane = pane("%2", "/w/tend");
    review_pane["workspace_id"] = json!("tend");
    review_pane["work_id"] = json!("fix-login");
    review_pane["agent_alias"] = json!("review");
    let run = json!({
        "identity": {"workspace_id": "tend", "work_id": "fix-login"},
        "pipeline": "impl-review", "cwd": "/w/tend", "generation": 3, "window_id": "@1",
        "desired": [
            {"alias": "impl", "program": "claude", "role": "Implement"},
            {"alias": "review", "program": "codex", "role": "Review"},
        ],
        "aliases": {"impl": {"alias": "impl", "status": "done", "generation": 3},
                    "review": {"alias": "review", "status": "running", "generation": 3}},
    });
    let mut reviewer = agent("r", "%2", "working", "review the diff", 1);
    reviewer["kind"] = json!("codex");
    reviewer["recap"] = json!("Reading the retry path");
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![agent("i", "%1", "idle", "implement", 20), reviewer],
            vec![impl_pane, review_pane],
        )],
        runs: vec![run],
        backlog: vec![json!({
            "identity": {"workspace_id": "tend", "work_id": "fix-login"},
            "plan": {"checkout": {"path": "/w/tend", "branch": "fix-login"}}
        })],
        ..Default::default()
    });
    let running = items(&b, "running");
    assert_eq!(running.len(), 1, "one unit for the Work, not one per agent");
    let unit = &running[0];
    assert_eq!(unit["id"], "work:tend/fix-login");
    assert_eq!(unit["title"], "fix-login");
    assert_eq!(unit["project"], "tend");
    assert_eq!(unit["runs"][0]["generation"], 3);
    assert_eq!(unit["runs"][0]["host"], "mba");
    assert_eq!(unit["runs"][0]["checkout"], "/w/tend");
    assert_eq!(unit["runs"][0]["branch"], "fix-login");
    assert_eq!(unit["runs"][0]["terminals"], json!(["tend:1.0"]));
    assert_eq!(unit["runs"].as_array().unwrap().len(), 1);
    assert_eq!(unit["stages"].as_array().unwrap().len(), 2);
    assert_eq!(unit["stages"][0]["name"], "Implement");
    assert_eq!(unit["stages"][0]["state"], "done");
    assert_eq!(unit["stages"][1]["state"], "running");
    assert_eq!(
        unit["headline"], "Reading the retry path",
        "the working agent's line"
    );
    assert_eq!(unit["agents"].as_array().unwrap().len(), 2);
    assert!(unit["revision"].as_str().unwrap().contains("gen:3"));
}

#[test]
fn a_helper_folds_into_the_unit_it_helps_and_an_orphan_stays_marked() {
    let claimed = |from: &str| {
        format!(
            "[tend] Claimed; review this.\n--- peer request ---\n{}\n--- end peer request ---",
            json!({"from": {"agent_session_id": from, "label": "claude@%1"}})
        )
    };
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![
                agent("parent", "%1", "idle", "ship the fix", 30),
                agent("helper", "%2", "working", &claimed("parent"), 1),
                agent("orphan", "%3", "working", &claimed("gone"), 2),
                agent(
                    "probable",
                    "%4",
                    "working",
                    "tend msg accept req_0123abcd_1f from %1",
                    3,
                ),
                json!({"agent_session_id": "empty", "kind": "claude_code", "pane": "%5", "state": "idle", "state_entered_at": at(1)}),
            ],
            vec![],
        )],
        ..Default::default()
    });
    let running = items(&b, "running");
    let parent = running
        .iter()
        .find(|u| u["id"] == "agent:mba:parent")
        .expect("a finished parent with a working helper is in progress");
    assert_eq!(parent["helpers"].as_array().unwrap().len(), 1);
    assert_eq!(parent["headline"]["key"], "waiting_on");
    assert!(
        !running.iter().any(|u| u["id"] == "agent:mba:helper"),
        "the helper is folded"
    );
    let orphan = running
        .iter()
        .find(|u| u["id"] == "agent:mba:orphan")
        .unwrap();
    assert_eq!(orphan["orphan_helper"], true);
    let probable = running
        .iter()
        .find(|u| u["id"] == "agent:mba:probable")
        .unwrap();
    assert_eq!(probable["probable_helper"], true);
    let empty = items(&b, "finished")
        .into_iter()
        .find(|u| u["id"] == "agent:mba:empty")
        .unwrap();
    assert_eq!(empty["empty_session"], true);
}

/// Its answer is there to read, so it stays in Finished; only its status
/// says that it goes on by itself.
#[test]
fn an_agent_with_background_work_is_finished_but_says_it_is_in_background() {
    let agent = |session: &str, extra: Value| {
        let mut agent = json!({"agent_session_id": session, "kind": "claude_code", "pane": session,
            "state": "idle", "last_prompt": "build it", "last_response": "Started the build.",
            "state_entered_at": at(3)});
        agent
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        agent
    };
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![
                agent("%1", json!({"background": {"shells": 1}})),
                agent("%2", json!({"background": {"shells": 0}})),
                agent(
                    "%3",
                    json!({"background": {"shells": 1}, "awaiting_reply": {"question": "Ship it?"}}),
                ),
            ],
            vec![],
        )],
        ..Default::default()
    });
    let status = |lane: &str, id: &str| {
        items(&b, lane)
            .into_iter()
            .find(|unit| unit["id"] == id)
            .map(|unit| unit["agents"][0]["status"]["status"].clone())
    };
    assert_eq!(
        status("finished", "agent:mba:%1"),
        Some(json!("background"))
    );
    assert_eq!(status("finished", "agent:mba:%2"), Some(json!("idle")));
    assert_eq!(status("needs_you", "agent:mba:%3"), Some(json!("asked")));
}

#[test]
fn a_covered_usage_cap_keeps_working_and_an_uncovered_one_needs_you() {
    let capped = |session: &str, kind: &str| {
        json!({"agent_session_id": session, "kind": kind, "pane": session, "state": "idle",
               "last_prompt": "long job", "rate_limit_scope": "five_hour",
               "rate_limited_until": (now() + Duration::hours(1)).format(&Rfc3339).unwrap(),
               "state_entered_at": at(3)})
    };
    let automation = json!({"enabled": true, "rules": [
        {"name": "resume-after-limit", "on": "rate_limited", "enabled": true, "action": "send_prompt", "agent": ["claude_code"]},
    ]});
    let b = board(BoardInput {
        hosts: vec![
            host(
                "mba",
                true,
                vec![capped("%1", "claude_code"), capped("%2", "codex")],
                vec![],
            ),
            host("mini", false, vec![capped("%9", "claude_code")], vec![]),
        ],
        automation: Some(automation.clone()),
        ..Default::default()
    });
    let running = items(&b, "running");
    assert_eq!(running.len(), 1);
    assert_eq!(
        running[0]["handled_limit"], true,
        "the rule resumes the local claude"
    );
    let turn: Vec<String> = items(&b, "needs_you")
        .iter()
        .map(|u| u["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        turn.contains(&"agent:mba:%2".to_owned()),
        "no rule covers codex"
    );
    assert!(
        turn.contains(&"agent:mini:%9".to_owned()),
        "another host's cap is never covered here"
    );
    // Paused automation covers nothing.
    let mut paused = automation;
    paused["paused_until"] = json!((now() + Duration::minutes(5)).format(&Rfc3339).unwrap());
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![capped("%1", "claude_code")], vec![])],
        automation: Some(paused),
        ..Default::default()
    });
    assert_eq!(items(&b, "needs_you").len(), 1);
}

#[test]
fn your_turn_interleaves_decisions_longest_wait_first_and_tends_own_last() {
    let decisions = vec![json!({
        "alias": "mba", "local": true, "control": true, "decides_reviews": true,
        "queue": {"items": [
            {"kind": "human_request", "request_id": "sys", "body": "recover", "system": true, "created_at": at(90)},
            {"kind": "human_request", "request_id": "new", "body": "newer", "created_at": at(1), "from_session_id": "q"},
            {"kind": "review", "id": "rv", "summary": "result", "requested_at": at(40)},
            {"kind": "agent_waiting", "session_id": "q", "state": "waiting_input", "since": at(5)},
        ]},
    })];
    let mut asker = agent("q", "%2", "waiting_input", "pick", 5);
    asker["cwd"] = json!("/w/site");
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![asker], vec![])],
        decisions,
        ..Default::default()
    });
    let order: Vec<String> = items(&b, "needs_you")
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        order.len(),
        4,
        "the waiting agent is a unit, listed once: {order:?}"
    );
    assert_eq!(order.last().unwrap(), "human:mba:sys");
    let groups = b["lanes"]["needs_you"]["groups"].as_array().unwrap();
    assert_eq!(groups.last().unwrap()["system"], true);
    let site = groups.iter().find(|g| g["project"] == "site").unwrap();
    assert_eq!(
        site["items"].as_array().unwrap().len(),
        2,
        "the question takes its asker's project"
    );
    assert_eq!(b["lanes"]["needs_you"]["count"], 4);
}

#[test]
fn one_review_id_on_two_hosts_is_two_items() {
    let section = |alias: &str, local: bool| {
        json!({
            "alias": alias, "local": local, "control": true, "decides_reviews": true,
            "queue": {"items": [{"kind": "review", "id": "rv_same", "summary": alias, "requested_at": at(10)}]},
        })
    };
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![], vec![])],
        decisions: vec![
            section("mba", true),
            section("mini", false),
            section("pc", false),
        ],
        ..Default::default()
    });
    let mut ids: Vec<String> = items(&b, "needs_you")
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    // This host's keeps the Mac's key; another host's names that host.
    assert_eq!(
        ids,
        ["review:mini:rv_same", "review:pc:rv_same", "review:rv_same"]
    );
}

#[test]
fn reviewed_marks_use_the_macs_key() {
    // FleetReview.reviewKey: "home:" + hex(SHA-256("<id>\n<revision>")).
    assert_eq!(
        review_key("agent:mba:d", "r"),
        format!("home:{}", hex_of(&Sha256::digest(b"agent:mba:d\nr")))
    );
    let finished = json!({"agent_session_id": "d", "kind": "claude_code", "pane": "%3", "state": "idle",
                           "last_prompt": "fix toast", "last_response": "done", "state_entered_at": at(10)});
    let first = board(BoardInput {
        hosts: vec![host("mba", true, vec![finished.clone()], vec![])],
        ..Default::default()
    });
    let key = items(&first, "finished")[0]["review_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let reviewed = board(BoardInput {
        hosts: vec![host("mba", true, vec![finished], vec![])],
        reviewed: Some(HashSet::from([key])),
        ..Default::default()
    });
    assert_eq!(items(&reviewed, "finished")[0]["reviewed"], true);
    assert_eq!(items(&reviewed, "finished")[0]["requested_by_person"], true);
}

#[test]
fn a_draft_names_the_finished_keys_and_finishes_into_the_built_board() {
    // `/api/home` looks the marks up from the draft, then finishes that
    // same draft: one grouping pass, and the board `build` would give.
    let finished = json!({"agent_session_id": "d", "kind": "claude_code", "pane": "%3", "state": "idle",
                           "last_prompt": "fix toast", "last_response": "done", "state_entered_at": at(10)});
    let running = json!({"agent_session_id": "e", "kind": "codex", "pane": "%4", "state": "running",
                          "last_prompt": "port it", "state_entered_at": at(5)});
    let mut input = BoardInput {
        hosts: vec![host("mba", true, vec![finished, running], vec![])],
        now: Some(now()),
        ..Default::default()
    };
    let keys = draft(&input).finished_keys();
    assert_eq!(keys, finished_keys(&build(&input)));
    assert_eq!(keys.len(), 1);
    let reviewed = HashSet::from([keys[0].clone()]);
    let mut finished_once = draft(&input).finish(Some(&reviewed));
    strip_revision_sources(&mut finished_once);
    input.reviewed = Some(reviewed);
    assert_eq!(finished_once, build(&input));
    assert_eq!(items(&finished_once, "finished")[0]["reviewed"], true);
    input.reviewed = None;
    let mut unmarked = draft(&input).finish(None);
    strip_revision_sources(&mut unmarked);
    assert_eq!(unmarked, build(&input));
}

fn hex_of(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[test]
fn prompt_titles_read_tends_notices_as_what_they_are() {
    assert_eq!(
        prompt_title("<task-notification><summary>Build finished</summary></task-notification>"),
        Some(Text::plain("⟳ Build finished"))
    );
    assert_eq!(
        prompt_title("<task-notification>x"),
        Some(Text::key("background_task"))
    );
    assert_eq!(
        prompt_title("[tend:reply] Completed reply from codex@%13 (abc) is ready. Read it"),
        Some(Text::with(
            "reply_ready",
            vec![("who", Text::plain("codex@%13"))]
        ))
    );
    assert_eq!(
        prompt_title("[tend:review] Review from codex@%39. Read one"),
        Some(Text::plain("Review from codex@%39"))
    );
    assert_eq!(prompt_title("  plain\nsecond"), Some(Text::plain("plain")));
}

#[test]
fn the_backlog_lists_queued_work_that_is_not_running() {
    let b = board(BoardInput {
        backlog: vec![
            json!({"identity": {"workspace_id": "tend", "work_id": "next"}, "metadata": {"stage": "queued", "goal": "Do next"},
                   "plan": {"cwd": "/w/tend", "priority": 2}}),
            json!({"identity": {"workspace_id": "tend", "work_id": "done"}, "metadata": {"stage": "done"}, "plan": {}}),
        ],
        ..Default::default()
    });
    let backlog = b["backlog"].as_array().unwrap();
    assert_eq!(backlog.len(), 1);
    assert_eq!(backlog[0]["title"], "next");
    assert_eq!(backlog[0]["line"], "Do next");
    assert_eq!(backlog[0]["project"], "tend");
}

#[test]
fn first_line_caps_at_160_characters() {
    let long = "x".repeat(200);
    let line = first_line(&long).unwrap();
    assert_eq!(line.chars().count(), 160);
    assert!(line.ends_with('…'));
    assert_eq!(first_line("\n  \n hello \n"), Some("hello".into()));
}

#[test]
fn a_unicode_prompt_title_never_panics() {
    assert_eq!(
        prompt_title("[tend:req_abcd] İreply from é"),
        Some(Text::with("reply_ready", vec![("who", Text::plain("é"))]))
    );
    assert_eq!(
        prompt_title("[tend:x] Ünïcode only."),
        Some(Text::plain("Ünïcode only"))
    );
    assert_eq!(
        prompt_title("[tend:x] REPLY FROM codex@%2 is ready"),
        Some(Text::with(
            "reply_ready",
            vec![("who", Text::plain("codex@%2"))]
        ))
    );
}

fn run(desired: Value, aliases: Value) -> Value {
    json!({
        "identity": {"workspace_id": "tend", "work_id": "w"}, "pipeline": "p", "cwd": "/w/tend", "generation": 1,
        "desired": desired, "aliases": aliases,
    })
}

fn stamped(id: &str, alias: &str) -> Value {
    let mut p = pane(id, "/w/tend");
    p["workspace_id"] = json!("tend");
    p["work_id"] = json!("w");
    p["agent_alias"] = json!(alias);
    p
}

#[test]
fn a_blocked_stage_with_nobody_on_it_has_no_focus() {
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![agent("i", "%1", "working", "impl", 1)],
            vec![stamped("%1", "impl")],
        )],
        runs: vec![run(
            json!([{"alias": "impl", "program": "claude"}, {"alias": "review", "program": "codex"}]),
            json!({"impl": {"alias": "impl", "status": "running"}, "review": {"alias": "review", "status": "blocked", "error": "review crashed"}}),
        )],
        ..Default::default()
    });
    let unit = &items(&b, "needs_you")[0];
    assert_eq!(unit["headline"], "review crashed");
    assert!(unit["focus"].is_null(), "not impl's pane: {unit}");
    // The planned Codex stage's mark shows, though no Codex agent runs yet.
    assert_eq!(unit["agent_kinds"], json!(["claude_code", "codex"]));
}

/// A Work unit whose agent waits on a question cut from an external wake
/// prompt and whose other stage failed with nobody on it: the failure needs
/// the person whatever the agent asks, so a device's Home keeps the unit,
/// headed by the failed stage, without the external question, and the
/// operator's board does not mark it external.
#[test]
fn a_failed_stage_keeps_a_work_unit_on_a_device_beside_an_external_ask() {
    let wake = format!(
        "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nShould I merge it now?",
        crate::collaboration::EXTERNAL_NOTICE_MARK
    );
    let mut asker = agent("i", "%1", "idle", "impl", 1);
    asker["last_response"] = json!(wake);
    asker["awaiting_reply"] = json!({"question": "Should I merge it now?"});
    let input = BoardInput {
        hosts: vec![host("mba", true, vec![asker], vec![stamped("%1", "impl")])],
        runs: vec![run(
            json!([{"alias": "impl", "program": "claude"}, {"alias": "review", "program": "codex"}]),
            json!({"impl": {"alias": "impl", "status": "running"}, "review": {"alias": "review", "status": "failed", "error": "review crashed"}}),
        )],
        now: Some(now()),
        ..Default::default()
    };
    let owner = draft(&input).finish(None);
    // The device's words as a dashboard reads them.
    let mut shown_input = input.clone();
    hide_external_wakes(&mut shown_input);
    let (_, device) = draft(&input).finish_for_device(None, &shown_input);
    let own = &items(&owner, "needs_you")[0];
    assert!(own.get("external").is_none(), "{own}");
    assert!(own.to_string().contains("Should I merge"), "{own}");
    let shown = items(&device, "needs_you");
    assert_eq!(shown.len(), 1, "{device}");
    assert_eq!(shown[0]["headline"], "review crashed", "{}", shown[0]);
    // Nobody is on the failed stage: no session, never the asker's.
    assert!(shown[0]["focus"].is_null(), "{}", shown[0]);
    assert_eq!(own["focus"]["session_id"], "i", "{own}");
    assert!(!device.to_string().contains("Should I merge"), "{device}");
    assert_eq!(device["counts"]["your_turn"], 1);
}

/// A stage that failed and whose agent is gone still says since when: the
/// moment the run recorded the failure.
#[test]
fn a_failed_stage_with_nobody_on_it_waits_since_it_failed() {
    let input = BoardInput {
        hosts: vec![host("mba", true, Vec::new(), Vec::new())],
        runs: vec![run(
            json!([{"alias": "impl", "program": "claude"}]),
            json!({"impl": {"alias": "impl", "status": "failed", "error": "stopped", "updated_at": "2026-11-15T08:00:00Z"}}),
        )],
        now: Some(now()),
        ..Default::default()
    };
    let board = draft(&input).finish(None);
    let card = &items(&board, "needs_you")[0];
    assert!(card["focus"].is_null(), "{card}");
    assert_eq!(
        parse_time(card["since"].as_str()),
        parse_time(Some("2026-11-15T08:00:00Z")),
        "{card}"
    );
}

/// The failed stage that heads a mixed Work unit on a device fails anew
/// with another error: the unit's keyed revision changes on both boards,
/// so a Later mark never hides the new failure.
#[cfg(feature = "dashboard")]
#[test]
fn a_new_stage_failure_changes_a_mixed_units_revision_on_both_boards() {
    let wake = format!(
        "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nShould I merge it now?",
        crate::collaboration::EXTERNAL_NOTICE_MARK
    );
    let keyed = |error: &str| {
        let mut asker = agent("i", "%1", "idle", "impl", 1);
        asker["last_response"] = json!(wake);
        asker["awaiting_reply"] = json!({"question": "Should I merge it now?"});
        let input = BoardInput {
            hosts: vec![host("mba", true, vec![asker], vec![stamped("%1", "impl")])],
            runs: vec![run(
                json!([{"alias": "impl", "program": "claude"}, {"alias": "review", "program": "codex"}]),
                json!({"impl": {"alias": "impl", "status": "running"}, "review": {"alias": "review", "status": "failed", "error": error}}),
            )],
            now: Some(now()),
            ..Default::default()
        };
        let draft = draft(&input);
        let parts = draft.external_parts();
        let (mut owner, mut device) = draft.finish_for_device(None, &input);
        let keys = unit_keys(&owner, Some(&device), &parts, &[7; 32]);
        attach_unit_keys(&mut owner, &keys, false);
        attach_unit_keys(&mut device, &keys, true);
        let revision =
            |board: &Value| items(board, "needs_you")[0]["card_keys"]["revision"].clone();
        (revision(&owner), revision(&device))
    };
    let (owner, device) = keyed("review crashed");
    let (owner_after, device_after) = keyed("review timed out");
    assert_ne!(owner, owner_after);
    assert_ne!(device, device_after);
}

/// The first Your turn unit's revisions as unit keys give them: the
/// operator's, the device's (the same one when the unit has no external
/// part) and whether it has one.
#[cfg(feature = "dashboard")]
fn unit_revisions(input: &BoardInput) -> (Value, Value, bool, Value) {
    // The device's words as a dashboard reads them: no external wake
    // prompt and no field naming an external row.
    let mut shown = input.clone();
    for host in &mut shown.hosts {
        for agent in &mut host.agents {
            crate::collaboration::omit_external_wake(agent);
            crate::collaboration::omit_external_mentions(agent);
        }
    }
    hide_external_wakes(&mut shown);
    let draft = draft(input);
    let parts = draft.external_parts();
    let (owner, device) = draft.finish_for_device(None, &shown);
    let keys = unit_keys(&owner, Some(&device), &parts, &[7; 32]);
    let unit = items(&owner, "needs_you")[0].clone();
    let keys = &keys[unit["id"].as_str().unwrap()];
    let device = keys.get("device_revision").unwrap_or(&keys["revision"]);
    (
        keys["revision"].clone(),
        device.clone(),
        keys["external_part"] == true,
        unit,
    )
}

/// An external wake prompt whose first line names `dispatch` and whose
/// question is `question`.
#[cfg(feature = "dashboard")]
fn wake_text(dispatch: &str, question: &str) -> String {
    format!(
        "[tend:{dispatch}] @muse{}an update on your assignment.\n\n{question}",
        crate::collaboration::EXTERNAL_NOTICE_MARK
    )
}

/// Text a device never reads changes and nothing else does: an agent
/// waiting on a choice whose notification was cut from an external wake
/// prompt, and a Work unit's blocked stage whose error was. The device's
/// revision (what its marks and the snooze event compare) stays the same;
/// the operator's changes.
#[cfg(feature = "dashboard")]
#[test]
fn hidden_text_never_moves_a_devices_revision() {
    let choosing = |dispatch: &str| {
        let mut asker = agent("c", "%1", "waiting_choice", "pick one", 1);
        asker["last_notification"] = json!(wake_text(dispatch, "Which option?"));
        BoardInput {
            hosts: vec![host("mba", true, vec![asker], vec![])],
            now: Some(now()),
            ..Default::default()
        }
    };
    let blocked = |dispatch: &str| BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![agent("i", "%1", "working", "impl", 1)],
            vec![stamped("%1", "impl")],
        )],
        runs: vec![run(
            json!([{"alias": "impl", "program": "claude"}, {"alias": "review", "program": "codex"}]),
            json!({"impl": {"alias": "impl", "status": "running"}, "review": {"alias": "review", "status": "blocked", "error": wake_text(dispatch, "Retry it?")}}),
        )],
        now: Some(now()),
        ..Default::default()
    };
    for (name, input) in [
        ("choice", &choosing as &dyn Fn(&str) -> BoardInput),
        ("blocked", &blocked),
    ] {
        let (owner, device, external, card) = unit_revisions(&input("dispatch-secret-1"));
        assert!(external, "{name}: {card}");
        let (owner_after, device_after, _, card_after) =
            unit_revisions(&input("dispatch-secret-2"));

        assert_ne!(card["headline"], card_after["headline"], "{name}");
        assert_eq!(device, device_after, "{name}");
        assert_ne!(owner, owner_after, "{name}");
    }
}

/// Only a title derived from an external wake prompt changes: the
/// operator's revision changes (its board shows the title), a device's
/// does not.
#[cfg(feature = "dashboard")]
#[test]
fn an_external_title_moves_the_operators_revision_only() {
    let input = |who: &str| {
        let prompt = wake_text("dispatch-secret-1", "Ship it?").replace("@muse", who);
        let asker = agent("t", "%1", "waiting_input", &prompt, 1);
        BoardInput {
            hosts: vec![host("mba", true, vec![asker], vec![])],
            now: Some(now()),
            ..Default::default()
        }
    };
    let (owner, device, external, card) = unit_revisions(&input("@muse"));
    assert!(external, "{card}");
    let (owner_after, device_after, _, card_after) = unit_revisions(&input("@kite"));
    assert_ne!(card["title"], card_after["title"]);
    assert_eq!(card["headline"], card_after["headline"]);
    assert_eq!(device, device_after);
    assert_ne!(owner, owner_after);
}

/// An agent waiting on a choice an external wake prompt asked repeats
/// that wake later (a new prompt time, the choice waiting anew): a device's
/// revision (what its marks and the snooze event compare) is unchanged,
/// and the device's copy shows no moment of it; the operator's revision
/// changes.
#[cfg(feature = "dashboard")]
#[test]
fn a_repeated_external_wake_never_moves_a_devices_revision() {
    let input = |prompted: i64| {
        let wake = wake_text("dispatch-secret-1", "Which option?");
        // Its waiting choice began anew with it.
        let mut asker = agent("c", "%1", "waiting_choice", &wake, prompted);
        asker["last_notification"] = json!(wake);
        asker["started_at"] = json!(at(60));
        asker["last_prompt_at"] = json!(at(prompted));
        BoardInput {
            hosts: vec![host("mba", true, vec![asker], vec![])],
            now: Some(now()),
            ..Default::default()
        }
    };
    let (owner, device, external, card) = unit_revisions(&input(40));
    assert!(external, "{card}");
    let (owner_after, device_after, _, card_after) = unit_revisions(&input(5));
    assert_ne!(card["last_turn"], card_after["last_turn"]);
    assert_eq!(device, device_after);
    assert_ne!(owner, owner_after);
}

/// The title a device reads changes (an external AI title is never shown
/// there, so its title comes from the ordinary prompt) and nothing else
/// does: the device's revision changes.
#[cfg(feature = "dashboard")]
#[test]
fn a_devices_own_title_moves_its_revision() {
    let input = |prompt: &str| {
        let mut asker = agent("t", "%1", "waiting_input", prompt, 1);
        asker["ai_title"] = json!(wake_text("dispatch-secret-1", "Ship it?"));
        BoardInput {
            hosts: vec![host("mba", true, vec![asker], vec![])],
            now: Some(now()),
            ..Default::default()
        }
    };
    let (_, device, external, card) = unit_revisions(&input("fix the toast"));
    assert!(external, "{card}");
    let (_, device_after, _, card_after) = unit_revisions(&input("fix the menu"));
    assert_eq!(card["title"], card_after["title"], "the operator's title");
    assert_ne!(device, device_after);
}

/// A blocked stage's error names an external row's id (a standalone id
/// that no external-wake classification catches): a device would receive
/// it redacted, so the unit has an external part (a device's mark never
/// hides it from the operator), and a change to only the id changes
/// nothing a device compares.
#[cfg(feature = "dashboard")]
#[test]
fn a_blocked_line_naming_an_external_row_is_the_operators_part() {
    let input = |id: &str| BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![agent("i", "%1", "working", "impl", 1)],
            vec![stamped("%1", "impl")],
        )],
        runs: vec![run(
            json!([{"alias": "impl", "program": "claude"}, {"alias": "review", "program": "codex"}]),
            json!({"impl": {"alias": "impl", "status": "running"}, "review": {"alias": "review", "status": "blocked", "error": format!("Waiting for {id}")}}),
        )],
        now: Some(now()),
        ..Default::default()
    };
    let (owner, device, external, card) = unit_revisions(&input("xreq_0123456789abcdef_9_x"));
    assert!(external, "{card}");
    assert_ne!(owner, device);
    let (owner_after, device_after, _, _) = unit_revisions(&input("xreq_fedcba9876543210_4_x"));
    assert_eq!(device, device_after);
    assert_ne!(owner, owner_after);
}

/// A folded helper's row names an external row's id in a field of its
/// own (its pending command), and it waits on an ordinary notification:
/// the unit has an external part, and a new ordinary question from the
/// helper changes the device's revision (the device reads it), its other
/// fields keeping their own material.
#[cfg(feature = "dashboard")]
#[test]
fn a_helpers_ordinary_question_moves_a_devices_revision() {
    let input = |question: &str| {
        let mut lead = agent("l", "%1", "waiting_input", "build it", 2);
        lead["last_notification"] = json!("Pick a branch?");
        let request = json!({"from": {"agent_session_id": "l"}});
        let mut helper = agent(
            "h",
            "%2",
            "waiting_input",
            &format!("[tend] Claimed; review.\n--- peer request ---\n{request}\n--- end peer request ---"),
            1,
        );
        helper["pending_command"] = json!("tend msg wait xreq_0123456789abcdef_9_x");
        helper["last_notification"] = json!(question);
        BoardInput {
            hosts: vec![host("mba", true, vec![lead, helper], vec![])],
            now: Some(now()),
            ..Default::default()
        }
    };
    let (_, device, external, card) = unit_revisions(&input("Allow the edit?"));
    assert!(external, "{card}");
    assert_eq!(card["helpers"][0]["session_id"], "h", "{card}");
    let (_, device_after, _, card_after) = unit_revisions(&input("Allow the delete?"));
    assert_eq!(card["headline"], card_after["headline"]);
    assert_ne!(device, device_after);
}

#[test]
fn task_questions_and_reviews_use_the_project_instead_of_the_checkout_name() {
    let mut asker = agent("q", "%2", "waiting_input", "pick", 5);
    asker["cwd"] = json!("/worktrees/site-fix");
    let mut terminal = pane("%2", "/worktrees/site-fix");
    terminal["workspace_id"] = json!("website");
    terminal["work_id"] = json!("fix");
    let input = BoardInput {
        hosts: vec![host("mba", true, vec![asker], vec![terminal])],
        decisions: vec![json!({"alias": "mba", "local": true, "queue": {"items": [
            {"kind": "human_request", "request_id": "question", "body": "pick", "from_session_id": "q"},
            {"kind": "review", "id": "result", "target": {"kind": "work", "workspace": "website", "work": "fix"}},
        ]}})],
        ..Default::default()
    };
    let b = board(input);
    assert_eq!(b["projects"], json!(["website"]));
    let groups = b["lanes"]["needs_you"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["project"], "website");
    assert_eq!(groups[0]["items"].as_array().unwrap().len(), 3);
}

#[test]
fn a_reviews_target_session_names_its_project() {
    let mut asker = agent("s1", "%2", "idle", "fix", 5);
    asker["cwd"] = json!("/w/site");
    let decisions = vec![json!({"alias": "mba", "local": true, "queue": {"items": [
        {"kind": "review", "id": "rv", "summary": "r", "requested_at": at(4), "target": {"kind": "session", "session_id": "s1"}},
    ]}})];
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![asker], vec![])],
        decisions,
        ..Default::default()
    });
    let review = items(&b, "needs_you")
        .into_iter()
        .find(|i| i["type"] == "decision")
        .unwrap();
    assert_eq!(review["repo"], "site");
}

#[test]
fn a_label_only_helper_with_no_resolved_pane_stays_an_orphan() {
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![
                agent("a", "%1", "working", "parent work", 2),
                agent(
                    "b",
                    "%2",
                    "working",
                    "[tend:req_abcd_1] Review from codex@%1.",
                    1,
                ),
            ],
            vec![],
        )],
        ..Default::default()
    });
    let running = items(&b, "running");
    assert_eq!(running.len(), 2, "no pane scan, no folding by label");
    assert!(running.iter().any(|u| u["orphan_helper"] == true));
}

#[test]
fn decision_sources_that_could_not_be_read_are_reported() {
    let decisions = vec![
        json!({"alias": "mba", "local": true, "unavailable": ["review database failed"], "queue": {"items": [], "truncated": true}}),
    ];
    let b = board(BoardInput {
        decisions,
        ..Default::default()
    });
    assert_eq!(
        b["decision_hosts"][0]["unavailable"][0],
        "review database failed"
    );
    assert_eq!(b["decision_hosts"][0]["truncated"], true);
}

#[test]
fn unanswerable_questions_stay_listed_but_leave_your_turns_count() {
    let decisions = vec![json!({
        "alias": "mba", "local": true, "control": true, "decides_reviews": true,
        "subject_check": true, "close_unanswerable": false,
        "queue": {"items": [
            {"kind": "human_request", "request_id": "live", "body": "merge?", "created_at": at(30), "from_session_id": "a"},
            {"kind": "human_request", "request_id": "gone", "body": "deploy?", "created_at": at(3000), "from_session_id": "b",
             "unanswerable": {"cause": "pane_gone", "episode": "ep1", "since": at(1600), "pane": "%9"}},
        ], "truncated": true, "unanswerable_count": 3},
    })];
    let b = board(BoardInput {
        decisions,
        ..Default::default()
    });
    let listed = items(&b, "needs_you");
    assert_eq!(listed.len(), 2, "older clients still see both: {listed:?}");
    assert_eq!(b["lanes"]["needs_you"]["count"], 1);
    let host = &b["decision_hosts"][0];
    assert_eq!(host["subject_check"], true);
    assert_eq!(host["close_unanswerable"], false);
    assert_eq!(host["unanswerable_count"], 3);
}

#[test]
fn a_long_helper_chain_resolves_to_its_root() {
    let claimed = |from: &str| {
        format!(
            "[tend] Claimed; x\n--- peer request ---\n{}\n--- end peer request ---",
            json!({"from": {"agent_session_id": from}})
        )
    };
    let mut agents = vec![agent("s0", "%0", "idle", "root work", 100)];
    for i in 1..200 {
        agents.push(agent(
            &format!("s{i}"),
            &format!("%{i}"),
            "idle",
            &claimed(&format!("s{}", i - 1)),
            100 - i / 2,
        ));
    }
    let b = board(BoardInput {
        hosts: vec![host("mba", true, agents, vec![])],
        ..Default::default()
    });
    let finished = items(&b, "finished");
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0]["helpers"].as_array().unwrap().len(), 199);
}

#[test]
fn a_long_result_is_cut_on_a_character_with_an_ellipsis() {
    assert_eq!(cap_chars("short", 10), ("short".to_owned(), false));
    let (cut, was_cut) = cap_chars("가나다라마바", 3);
    assert!(was_cut);
    assert_eq!(cut, "가나다\u{2026}");
}

#[test]
fn the_asked_digest_reads_markdown_as_the_mac_does() {
    assert_eq!(
        digest("# Fix it\n\n- one\n---\n`two`", 600).as_deref(),
        Some("Fix it one two`")
    );
    assert_eq!(digest("  \n---\n", 600), None);
    let long = format!("{}. {}", "a".repeat(40), "b ".repeat(40));
    assert_eq!(
        digest(&long, 50).as_deref(),
        Some(format!("{}.", "a".repeat(40)).as_str())
    );
    assert_eq!(digest("word word word", 9).as_deref(), Some("word\u{2026}"));
}

/// apps/shared/Design/COUNTS.md: one meaning per number, the same on
/// every client.
#[test]
fn counts_have_one_meaning_each() {
    let finished = |session: &str| {
        json!({"agent_session_id": session, "kind": "claude_code", "pane": "%3", "state": "idle",
               "last_prompt": "fix toast", "last_response": "done", "state_entered_at": at(10)})
    };
    let decisions = vec![
        json!({
            "alias": "mba", "local": true, "control": true, "decides_reviews": true,
            "subject_check": true,
            "queue": {"items": [
                {"kind": "human_request", "request_id": "live", "body": "merge?", "created_at": at(30), "from_session_id": "a"},
                {"kind": "human_request", "request_id": "gone", "body": "deploy?", "created_at": at(3000), "from_session_id": "b",
                 "unanswerable": {"cause": "pane_gone", "episode": "ep1", "since": at(1600), "pane": "%9"}},
            ], "truncated": true, "unanswerable_count": 3},
        }),
        // Another host that does not take review decisions from here.
        json!({
            "alias": "mini", "local": false, "control": true, "decides_reviews": false,
            "queue": {"items": [
                {"kind": "review", "id": "rv", "summary": "ship?", "requested_at": at(20), "target": {"kind": "session", "session_id": "x"}},
            ]},
        }),
    ];
    let hosts = vec![host(
        "mba",
        true,
        vec![
            agent("w", "%1", "working", "port", 5),
            finished("d1"),
            finished("d2"),
        ],
        vec![],
    )];
    let first = board(BoardInput {
        hosts: hosts.clone(),
        decisions: decisions.clone(),
        ..Default::default()
    });
    let key = items(&first, "finished")[0]["review_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let b = board(BoardInput {
        hosts,
        decisions,
        reviewed: Some(HashSet::from([key])),
        ..Default::default()
    });
    let counts = &b["counts"];
    // Your turn: the live question and the other host's review, not the
    // question nobody can answer. The badge says this number.
    assert_eq!(counts["your_turn"], 2, "{counts}");
    assert_eq!(counts["your_turn"], b["lanes"]["needs_you"]["count"]);
    // The other host's review is listed but not decidable from here.
    assert_eq!(counts["actionable"], 1);
    // One listed, three by the host's exact count.
    assert_eq!(counts["cant_answer"], 3);
    assert_eq!(counts["in_progress"], 1);
    // Two finished, one set aside with Looks Good.
    assert_eq!(counts["finished"], 1);
    assert_eq!(counts["reviewed"], 1);
    // mba's queue was cut: the numbers are not all there is.
    assert_eq!(counts["coverage"], "partial");
}

#[test]
fn counts_are_complete_when_every_queue_was_read_whole() {
    let whole = |alias: &str| {
        json!({
            "alias": alias, "local": alias == "mba", "control": true,
            "covers": ["questions", "waiting agents", "review items"],
            "queue": {"items": [], "truncated": false}, "unavailable": [],
        })
    };
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![], vec![])],
        decisions: vec![whole("mba")],
        ..Default::default()
    });
    assert_eq!(b["counts"]["coverage"], "complete");
    assert_eq!(b["counts"]["your_turn"], 0);
    // A host with no section at all: not an empty Your turn.
    let missing = board(BoardInput {
        hosts: vec![
            host("mba", true, vec![], vec![]),
            host("mini", false, vec![], vec![]),
        ],
        decisions: vec![whole("mba")],
        ..Default::default()
    });
    assert_eq!(missing["counts"]["coverage"], "partial");
    // A section that does not cover review items, with no reason given.
    let mut narrow = whole("mba");
    narrow["covers"] = json!(["questions", "waiting agents"]);
    let narrow = board(BoardInput {
        decisions: vec![narrow],
        ..Default::default()
    });
    assert_eq!(narrow["counts"]["coverage"], "partial");
    // A section with no queue.
    let mut empty = whole("mba");
    empty.as_object_mut().unwrap().remove("queue");
    let empty = board(BoardInput {
        decisions: vec![empty],
        ..Default::default()
    });
    assert_eq!(empty["counts"]["coverage"], "partial");
    let unread = board(BoardInput {
        decisions: vec![json!({
            "alias": "mini", "local": false, "covers": [],
            "unavailable": ["host is offline"],
        })],
        ..Default::default()
    });
    assert_eq!(unread["counts"]["coverage"], "partial");
}

#[test]
fn a_unit_in_your_turn_counts_for_the_badge_but_is_not_decidable_here() {
    let waiting = json!({"agent_session_id": "q", "kind": "claude_code", "pane": "%2",
                         "state": "waiting_choice", "last_prompt": "pick a font",
                         "last_notification": "Which font?", "state_entered_at": at(4)});
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![waiting], vec![])],
        ..Default::default()
    });
    assert_eq!(items(&b, "needs_you").len(), 1);
    assert_eq!(b["counts"]["your_turn"], 1);
    assert_eq!(
        b["counts"]["actionable"], 0,
        "answered in its pane, not from a card here"
    );
}

#[test]
fn cant_answer_takes_each_hosts_larger_of_listed_and_exact() {
    let gone = |id: &str| {
        json!({"kind": "human_request", "request_id": id, "body": "?", "created_at": at(3000), "from_session_id": id,
               "unanswerable": {"cause": "ended", "episode": format!("ep_{id}"), "since": at(1600)}})
    };
    let section = |alias: &str, listed: Vec<Value>, exact: Option<u64>| {
        let mut queue = json!({"items": listed});
        if let Some(n) = exact {
            queue["unanswerable_count"] = json!(n);
        }
        json!({"alias": alias, "local": alias == "a", "control": true, "subject_check": true, "queue": queue})
    };
    let b = board(BoardInput {
        decisions: vec![
            // Lists two, counts one: two.
            section("a", vec![gone("a1"), gone("a2")], Some(1)),
            // Lists one, counts four: four.
            section("b", vec![gone("b1")], Some(4)),
            // Lists one, no count: one.
            section("c", vec![gone("c1")], None),
        ],
        ..Default::default()
    });
    assert_eq!(b["counts"]["cant_answer"], 7);
}

/// Finished's age is the last turn, not `state_entered_at` (which hooks
/// reset on agents idle for days), and its header counts only the main
/// list: the "N older" and "N idle over a week" rows count their own.
#[test]
fn finished_folds_by_the_last_turn_and_its_header_counts_what_it_shows() {
    let idle = |session: &str, pane: &str, turn_minutes_ago: i64| {
        json!({"agent_session_id": session, "kind": "claude_code", "pane": pane, "state": "idle",
               "last_prompt": "fix toast", "last_response": "done",
               // Reset a minute ago by an unrelated hook.
               "state_entered_at": at(1),
               "last_prompt_at": at(turn_minutes_ago + 5),
               "last_response_at": at(turn_minutes_ago),
               "started_at": at(turn_minutes_ago + 60)})
    };
    let day = 24 * 60;
    let hosts = vec![host(
        "mba",
        true,
        vec![
            idle("fresh", "%1", 30),
            idle("days", "%2", 3 * day),
            idle("weeks", "%3", 20 * day),
            idle("weeks2", "%4", 8 * day),
            // Never prompted: its start is its last turn.
            json!({"agent_session_id": "new", "kind": "claude_code", "pane": "%5", "state": "idle",
                   "last_prompt": "look at x", "state_entered_at": at(1), "started_at": at(2 * day)}),
        ],
        vec![],
    )];
    let b = board(BoardInput {
        hosts,
        ..Default::default()
    });
    let finished = items(&b, "finished");
    let group = |session: &str| {
        finished
            .iter()
            .find(|u| u["focus"]["session_id"] == session)
            .map(|u| (u["age_group"].clone(), u["recent"].clone()))
            .unwrap()
    };
    assert_eq!(group("fresh"), (json!("recent"), json!(true)));
    assert_eq!(group("days"), (json!("older"), json!(false)));
    assert_eq!(group("new"), (json!("older"), json!(false)));
    assert_eq!(group("weeks"), (json!("stale"), json!(false)));
    let counts = &b["counts"];
    assert_eq!(counts["finished"], 5, "{counts}");
    assert_eq!(counts["finished_shown"], 1);
    assert_eq!(counts["finished_older"], 2);
    assert_eq!(counts["finished_stale"], 2);
    // One "Earlier" row holds both: everything idle over a day.
    assert_eq!(counts["finished_earlier"], 4);
}

#[test]
fn finished_shows_and_orders_by_the_last_turn_not_a_hook_refresh() {
    // "older" turned 3h ago but a hook re-entered its state a minute ago;
    // "newer" turned 30m ago and has not been touched since.
    let idle = |session: &str, pane: &str, turn: i64, entered: i64| {
        json!({"agent_session_id": session, "kind": "claude_code", "pane": pane, "state": "idle",
               "last_prompt": "fix toast", "last_response": "done",
               "state_entered_at": at(entered),
               "last_prompt_at": at(turn + 5), "last_response_at": at(turn)})
    };
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![idle("older", "%1", 180, 1), idle("newer", "%2", 30, 30)],
            vec![],
        )],
        ..Default::default()
    });
    let finished = items(&b, "finished");
    let order: Vec<_> = finished
        .iter()
        .map(|u| u["focus"]["session_id"].clone())
        .collect();
    assert_eq!(order, [json!("newer"), json!("older")]);
    assert_eq!(finished[0]["shown_time"], json!(at(30)));
    assert_eq!(finished[1]["shown_time"], json!(at(180)));
    assert_eq!(finished[1]["last_change"], json!(at(1)));
}

#[test]
fn finished_without_a_last_turn_falls_back_to_its_last_change() {
    // No prompt, response or start time: nothing says when it last turned,
    // so its state entry stands in, as on the Mac, for label, order and age.
    let bare = |session: &str, pane: &str, entered: i64| {
        json!({"agent_session_id": session, "kind": "claude_code", "pane": pane, "state": "idle",
               "last_prompt": "fix toast", "state_entered_at": at(entered)})
    };
    let day = 24 * 60;
    let b = board(BoardInput {
        hosts: vec![host(
            "mba",
            true,
            vec![bare("days", "%1", 3 * day), bare("fresh", "%2", 10)],
            vec![],
        )],
        ..Default::default()
    });
    let finished = items(&b, "finished");
    let row = |u: &Value| {
        (
            u["focus"]["session_id"].clone(),
            u["last_turn"].clone(),
            u["shown_time"].clone(),
            u["age_group"].clone(),
        )
    };
    assert_eq!(
        finished.iter().map(row).collect::<Vec<_>>(),
        [
            (json!("fresh"), Value::Null, json!(at(10)), json!("recent")),
            (
                json!("days"),
                Value::Null,
                json!(at(3 * day)),
                json!("older")
            ),
        ]
    );
    assert_eq!(b["counts"]["finished_older"], 1);
}

#[test]
fn an_fyi_is_listed_apart_and_never_counted_as_your_turn() {
    let decisions = vec![json!({
        "alias": "mba", "local": true, "control": true, "decides_reviews": true,
        "covers": ["questions", "waiting agents", "review items"],
        "queue": {"items": [
            {"kind": "human_request", "request_id": "ask", "action": "information",
             "body": "Which signing key?", "created_at": at(30), "from_session_id": "a",
             "attention": "decide"},
            {"kind": "human_request", "request_id": "note", "action": "information",
             "body": "Deployed 1.2 to staging.", "created_at": at(20), "from_session_id": "a",
             "attention": "fyi"},
            // An older tendd sends no attention: a decision.
            {"kind": "human_request", "request_id": "old", "action": "information",
             "body": "Done.", "created_at": at(10), "from_session_id": "a"},
        ], "truncated": false},
        "unavailable": [],
    })];
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![], vec![])],
        decisions,
        ..Default::default()
    });
    let counts = &b["counts"];
    assert_eq!(counts["your_turn"], 2, "{counts}");
    assert_eq!(counts["your_turn"], b["lanes"]["needs_you"]["count"]);
    assert_eq!(counts["fyi"], 1);
    assert_eq!(b["lanes"]["fyi"]["count"], 1);
    let turn: Vec<String> = items(&b, "needs_you")
        .iter()
        .map(|i| i["entry"]["request_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(turn, ["ask", "old"]);
    let fyi = items(&b, "fyi");
    assert_eq!(fyi[0]["entry"]["request_id"], "note");
    assert_eq!(fyi[0]["attention"], "fyi");
    assert_eq!(items(&b, "needs_you")[0]["attention"], "decide");
    // The FYI changes nothing about how much was read.
    assert_eq!(counts["coverage"], "complete");
}

/// A "did not start" item's answers operate its own host: decidable there,
/// a handoff on every other host's board (`start_failed_card_v1`).
#[test]
fn a_start_that_did_not_start_is_decided_on_its_own_host() {
    let start = |id: &str| {
        json!({"kind": "human_request", "request_id": id, "body": "did not start", "created_at": at(30),
               "from_session_id": crate::collaboration::start_failed::START_FAILED_SESSION})
    };
    let decisions = vec![
        json!({"alias": "mba", "local": true, "control": true, "decides_reviews": true,
               "queue": {"items": [start("here")]}}),
        json!({"alias": "mini", "local": false, "control": true, "decides_reviews": true,
               "queue": {"items": [start("there"),
                   {"kind": "human_request", "request_id": "ask", "body": "which?", "created_at": at(20), "from_session_id": "a"}]}}),
    ];
    let b = board(BoardInput {
        hosts: vec![host("mba", true, vec![], vec![])],
        decisions,
        ..Default::default()
    });
    // All three are the person's turn; the other host's start item is not
    // decidable from here, its ordinary question is.
    assert_eq!(b["counts"]["your_turn"], 3, "{}", b["counts"]);
    assert_eq!(b["counts"]["actionable"], 2, "{}", b["counts"]);
}

#[test]
fn folds_only_a_unique_question_from_the_exact_pane_episode() {
    let mut asker = agent("source", "%2", "idle", "inspect", 8);
    asker["awaiting_reply"] = json!({"question":"Approve?","since":at(3)});
    let wait = json!({"kind":"agent_waiting","session_id":"source","pane":"%2","tmux_socket":"s","state":"idle","since":at(3)});
    let ask = json!({"kind":"human_request","request_id":"Q","from_session_id":"source","from_pane":"%2","from_socket":"s","source_wait_since":at(3),"created_at":at(2)});
    let build = |questions: Vec<Value>| {
        let rows: Vec<_> = questions.into_iter().chain([wait.clone()]).collect();
        items(
            &board(BoardInput {
                hosts: vec![host("local", true, vec![asker.clone()], vec![])],
                decisions: vec![json!({"alias":"local","local":true,"queue":{"items":rows}})],
                ..Default::default()
            }),
            "needs_you",
        )
    };
    let folded = build(vec![ask.clone()]);
    assert_eq!(folded.len(), 1);
    assert_eq!(folded[0]["folded_wait"], wait);
    for (key, value) in [
        ("from_socket", json!("other")),
        ("from_pane", json!("%3")),
        ("from_session_id", json!("reused")),
        ("source_wait_since", json!(at(4))),
        ("source_wait_since", Value::Null),
    ] {
        let mut different = ask.clone();
        different[key] = value;
        assert_eq!(build(vec![different]).len(), 2, "{key}");
    }
    let mut independent = ask.clone();
    independent["request_id"] = json!("Q2");
    assert_eq!(build(vec![ask, independent]).len(), 3);
}

/// The owner's board titles a finished agent from its last prompt as it
/// always has, tend's external wake prompt included; a paired device's
/// board is built from agent rows without such a prompt
/// ([`crate::collaboration::omit_external_wake`],
/// `dashboard::home::device_raw_board`), so its title and review detail
/// never come from one. An ordinary prompt titles both.
#[test]
fn titles_and_review_details_never_come_from_an_external_wake() {
    let wake = "[tend] 2 external assignments have a new question from @muse (dispatch-secret-1).";
    for (prompt, external) in [(wake, true), ("port the parser", false)] {
        for device in [false, true] {
            let mut row = agent("a", "%1", "idle", prompt, 30);
            if device {
                crate::collaboration::omit_external_wake(&mut row);
            }
            let b = board(BoardInput {
                hosts: vec![host("here", true, vec![row], vec![pane("%1", "/repo")])],
                ..BoardInput::default()
            });
            let text = b["lanes"].to_string();
            let shown = !external || !device;
            assert_eq!(text.contains(prompt), shown, "device {device}: {text}");
        }
    }
}

/// A typed handover names its pane whatever the request id's shape:
/// ordinary (`req_…`, `dispatch-…`) or an external participant's
/// (`xreq_…_x`, `xdispatch-…-x`).
#[test]
fn a_typed_handover_of_either_id_shape_names_its_pane() {
    for line in [
        "tend msg accept req_0123abcd_1f from %1",
        "tend msg accept xreq_0123abcd_1f_x from %1",
        "tend_inbox(request_id=\"xreq_0123abcd_1f_x\") for %1",
        "tend_inbox(request_id=\"dispatch-b405b317-9b23-40c9-8b7d-f129aadf6974\") for %1",
        "tend msg accept xdispatch-b405b317-9b23-40c9-8b7d-f129aadf6974-x from %1",
    ] {
        assert_eq!(
            super::regex_lite_handover(line).as_deref(),
            Some("1"),
            "{line}"
        );
    }
    assert_eq!(
        super::regex_lite_handover("tend msg accept yreq_0123abcd_1f from %1"),
        None
    );
    assert_eq!(
        super::regex_lite_handover("tend msg accept dispatch-b405 from %1"),
        None
    );
}

/// A derived line keeps the classification of the whole text it was taken
/// from: a full-format wake's first line reads as ordinary text alone.
#[test]
fn a_derived_first_line_carries_its_sources_wake_classification() {
    let wake = format!(
        "[tend] Update on your delegated work\n@muse{}1 new update(s) on your assignment.",
        crate::collaboration::EXTERNAL_NOTICE_MARK
    );
    let derived = Derived::first_line(&wake).unwrap();
    assert_eq!(derived.text, "[tend] Update on your delegated work");
    assert!(derived.external_wake);
    assert!(!crate::collaboration::external_wake_prompt(&derived.text));
    let plain = Derived::first_line("port the parser\nthen the tests").unwrap();
    assert_eq!(plain.text, "port the parser");
    assert!(!plain.external_wake);
    // A wake below an ordinary first line is the source's too.
    let below = Derived::first_line(&format!("checked the build\n{wake}")).unwrap();
    assert_eq!(below.text, "checked the build");
    assert!(below.external_wake);
}

/// The owner's board marks a unit whose line came from a wake
/// (`external_text`, what Looks Good records with its summary); an ordinary
/// unit has no such field. A device's board inputs lose a waiting question
/// cut from a wake response along with that response.
#[test]
fn a_unit_from_a_wake_is_marked_and_a_device_loses_a_question_cut_from_one() {
    let wake = format!(
        "[tend] Update on your delegated work\n@muse{}1 new update(s) on your assignment.",
        crate::collaboration::EXTERNAL_NOTICE_MARK
    );
    let b = board(BoardInput {
        hosts: vec![host(
            "mini",
            true,
            vec![
                agent("w", "%1", "idle", &wake, 5),
                agent("p", "%2", "idle", "port the parser", 5),
            ],
            vec![pane("%1", "/w/a"), pane("%2", "/w/b")],
        )],
        ..Default::default()
    });
    let all: Vec<Value> = ["needs_you", "running", "finished"]
        .iter()
        .flat_map(|lane| items(&b, lane))
        .collect();
    let unit = |session: &str| {
        all.iter()
            .find(|u| u["source"]["session_id"] == session)
            .unwrap_or_else(|| panic!("{session} in {b}"))
            .clone()
    };
    assert_eq!(unit("w")["external_text"], true, "{b}");
    assert!(unit("p").get("external_text").is_none(), "{b}");

    let mut input = BoardInput {
        hosts: vec![host(
            "mini",
            true,
            vec![json!({
                "agent_session_id": "r", "state": "idle", "last_response": wake,
                "awaiting_reply": {"question": "Should I go on?", "since": at(1)},
            })],
            vec![],
        )],
        ..Default::default()
    };
    hide_external_wakes(&mut input);
    let row = &input.hosts[0].agents[0];
    assert!(row.get("last_response").is_none(), "{row}");
    assert!(row.get("awaiting_reply").is_none(), "{row}");

    // A wake below a status line, in the prompt a title is taken from, or
    // in the response a waiting question was cut from: still the unit's.
    let embedded = format!("checked the build\n{wake}");
    let mut asked = agent_with_question("q", &embedded);
    asked["state"] = json!("idle");
    let b = board(BoardInput {
        hosts: vec![host(
            "mini",
            true,
            vec![agent("t", "%1", "idle", &embedded, 5), asked],
            vec![pane("%1", "/w/a")],
        )],
        ..Default::default()
    });
    let all: Vec<Value> = ["needs_you", "running", "finished"]
        .iter()
        .flat_map(|lane| items(&b, lane))
        .collect();
    for session in ["t", "q"] {
        let unit = all
            .iter()
            .find(|u| u["source"]["session_id"] == session)
            .unwrap_or_else(|| panic!("{session} in {b}"));
        assert_eq!(unit["external_text"], true, "{session}: {b}");
    }
}

fn agent_with_question(session: &str, response: &str) -> Value {
    json!({
        "agent_session_id": session, "state": "idle", "last_response": response,
        "awaiting_reply": {"question": "Should I go on?", "since": at(1)},
    })
}

/// A finished Work unit with an ordinary agent and one an external
/// participant woke: only the woken agent's moment changes. A device's
/// Looks Good key stays the same (it is of what the device's copy renders,
/// keyed like its revision), while the unit's own key, which the record
/// carries, changes.
#[cfg(feature = "dashboard")]
#[test]
fn an_external_agents_moment_leaves_a_devices_review_key_alone() {
    let keyed = |minutes_ago: i64| {
        let mut ordinary = agent("i", "%1", "idle", "fix toast", 30);
        ordinary["last_response"] = json!("done");
        let mut woken = agent("x", "%2", "idle", "review", minutes_ago);
        woken["last_prompt"] = json!(wake_text("dispatch-secret-1", "Merged?"));
        let input = BoardInput {
            hosts: vec![host(
                "mba",
                true,
                vec![ordinary, woken],
                vec![stamped("%1", "impl"), stamped("%2", "review")],
            )],
            now: Some(now()),
            ..Default::default()
        };
        let mut shown = input.clone();
        for host in &mut shown.hosts {
            for agent in &mut host.agents {
                device_row(agent);
            }
        }
        let draft = draft(&input);
        let parts = draft.external_parts();
        let (mut owner, mut device) = draft.finish_for_device(None, &shown);
        let keys = unit_keys(&owner, Some(&device), &parts, &[7; 32]);
        attach_unit_keys(&mut owner, &keys, false);
        attach_unit_keys(&mut device, &keys, true);
        let key = |board: &Value| {
            let finished = items(board, "finished");
            assert_eq!(finished.len(), 1, "{board}");
            finished[0]["review_key"].clone()
        };
        (key(&owner), key(&device))
    };
    let (owner, device) = keyed(10);
    let (owner_after, device_after) = keyed(5);
    assert_ne!(owner, owner_after);
    assert_eq!(device, device_after);
    assert_ne!(owner, device);
}

/// Two Work units in two projects, in each lane: unit `a` (project `site`)
/// has an ordinary agent and one an external participant woke, unit `b`
/// (project `tend`) an ordinary agent. Only the woken agent's moment
/// changes, before and after `b`'s: the operator's order follows it (as on
/// main), a device's cards and project groups keep one order, by the
/// moments its copy shows.
#[cfg(feature = "dashboard")]
#[test]
fn an_external_agents_moment_never_orders_a_devices_cards() {
    let lanes = |state: &str, ordinary_ago: i64, minutes_ago: i64| {
        // A waiting unit's focus is its waiting agent: the woken one, `a`'s
        // ordinary agent idle beside it.
        let quiet = if state == "waiting_input" {
            "idle"
        } else {
            state
        };
        let mut ordinary = agent("i", "%1", quiet, "fix toast", ordinary_ago);
        ordinary["last_response"] = json!("done");
        let mut woken = agent("x", "%2", state, "review", minutes_ago);
        woken["last_prompt"] = json!(wake_text("dispatch-secret-1", "Merged?"));
        let mut other = agent("j", "%3", state, "ship", 20);
        other["last_response"] = json!("done");
        let site = |pane: &str, alias: &str| {
            let mut p = stamped(pane, alias);
            p["workspace_id"] = json!("site");
            p["work_id"] = json!("a");
            p["current_path"] = json!("/w/site");
            p
        };
        let mut tend = stamped("%3", "impl");
        tend["work_id"] = json!("b");
        let input = BoardInput {
            hosts: vec![host(
                "mba",
                true,
                vec![ordinary, woken, other],
                vec![site("%1", "impl"), site("%2", "review"), tend],
            )],
            now: Some(now()),
            ..Default::default()
        };
        let mut shown = input.clone();
        for host in &mut shown.hosts {
            for agent in &mut host.agents {
                device_row(agent);
            }
        }
        let (owner, device) = draft(&input).finish_for_device(None, &shown);
        let order = |board: &Value| {
            let mut out = Vec::new();
            for lane in ["needs_you", "running", "finished"] {
                for group in board["lanes"][lane]["groups"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let ids: Vec<String> = group["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|item| item["id"].as_str().unwrap_or("").to_owned())
                        .collect();
                    if !ids.is_empty() {
                        out.push(format!("{lane}:{}:{}", group["project_id"], ids.join(",")));
                    }
                }
            }
            out
        };
        (order(&owner), order(&device))
    };
    // `b`'s agent moved 20 minutes ago; `a`'s ordinary one after it while
    // the oldest wait comes first, before it while the latest comes first.
    for (state, ordinary_ago) in [("waiting_input", 10), ("idle", 25), ("working", 25)] {
        let (owner_early, device_early) = lanes(state, ordinary_ago, 40);
        let (owner_late, device_late) = lanes(state, ordinary_ago, 5);
        assert_eq!(device_early, device_late, "{state}");
        assert_eq!(device_early.len(), 2, "{state}: {device_early:?}");
        assert_ne!(owner_early, owner_late, "{state}: {owner_early:?}");
    }
}

/// A finished Work unit: an ordinary agent finished two days ago, and one
/// an external participant woke, three days ago or today. The operator's
/// card turns recent on today's wake; a device's card keeps its age group,
/// stays not recent, and the device's Finished counts stay the same.
#[cfg(feature = "dashboard")]
#[test]
fn an_external_wake_never_makes_a_devices_finished_card_recent() {
    let boards = |woken_hours_ago: i64| {
        let mut ordinary = agent("i", "%1", "idle", "fix toast", 72 * 60);
        ordinary["last_response"] = json!("done");
        ordinary["started_at"] = json!(at(72 * 60));
        ordinary["last_response_at"] = json!(at(48 * 60));
        let mut woken = agent("x", "%2", "idle", "review", 72 * 60);
        woken["started_at"] = json!(at(72 * 60));
        woken["last_prompt"] = json!(wake_text("dispatch-secret-1", "Merged?"));
        woken["last_prompt_at"] = json!(at(woken_hours_ago * 60));
        woken["state_entered_at"] = json!(at(woken_hours_ago * 60));
        woken["last_activity_at"] = json!(at(woken_hours_ago * 60));
        let input = BoardInput {
            hosts: vec![host(
                "mba",
                true,
                vec![ordinary, woken],
                vec![stamped("%1", "impl"), stamped("%2", "review")],
            )],
            now: Some(now()),
            ..Default::default()
        };
        let mut shown = input.clone();
        for host in &mut shown.hosts {
            for agent in &mut host.agents {
                device_row(agent);
            }
        }
        draft(&input).finish_for_device(None, &shown)
    };
    let card = |board: &Value| {
        let finished = items(board, "finished");
        assert_eq!(finished.len(), 1, "{board}");
        (
            finished[0]["age_group"].clone(),
            finished[0]["recent"].clone(),
        )
    };
    let (owner_before, device_before) = boards(72);
    let (owner_after, device_after) = boards(1);
    assert_eq!(card(&device_before), (json!("older"), json!(false)));
    assert_eq!(card(&device_before), card(&device_after));
    assert_eq!(device_before["counts"], device_after["counts"]);
    assert_eq!(card(&owner_after), (json!("recent"), json!(true)));
    assert_ne!(owner_before["counts"], owner_after["counts"]);
}

/// An agent moved to another pane or tmux socket, nothing a reader sees
/// changed: a device's revision and Looks Good key stay the same, with an
/// external part (the device's own revision) and without one, and the
/// operator's revision too (no reader shows a pane or socket).
#[cfg(feature = "dashboard")]
#[test]
fn a_pane_or_socket_change_leaves_a_devices_revision_and_key_alone() {
    let keyed = |pane: &str, socket: &str, external: bool| {
        let mut ordinary = agent("i", pane, "idle", "fix toast", 30);
        ordinary["last_response"] = json!("done");
        ordinary["tmux_socket"] = json!(socket);
        let mut agents = vec![ordinary];
        let mut panes = vec![stamped(pane, "impl")];
        panes[0]["socket"] = json!(socket);
        if external {
            let mut woken = agent("x", "%2", "idle", "review", 10);
            woken["last_prompt"] = json!(wake_text("dispatch-secret-1", "Merged?"));
            woken["tmux_socket"] = json!(socket);
            agents.push(woken);
            let mut review = stamped("%2", "review");
            review["socket"] = json!(socket);
            panes.push(review);
        }
        let input = BoardInput {
            hosts: vec![host("mba", true, agents, panes)],
            now: Some(now()),
            ..Default::default()
        };
        let mut shown = input.clone();
        for host in &mut shown.hosts {
            for agent in &mut host.agents {
                device_row(agent);
            }
        }
        let draft = draft(&input);
        let parts = draft.external_parts();
        let (mut owner, mut device) = draft.finish_for_device(None, &shown);
        let keys = unit_keys(&owner, Some(&device), &parts, &[7; 32]);
        attach_unit_keys(&mut owner, &keys, false);
        attach_unit_keys(&mut device, &keys, true);
        let unit = |board: &Value| {
            let finished = items(board, "finished");
            assert_eq!(finished.len(), 1, "{board}");
            (
                finished[0]["review_key"].clone(),
                finished[0]["card_keys"]["revision"].clone(),
            )
        };
        (unit(&owner), unit(&device))
    };
    for external in [false, true] {
        let (owner, device) = keyed("%1", "s", external);
        let (owner_moved, device_moved) = keyed("%7", "other", external);
        assert_eq!(device, device_moved, "{external}");
        assert_eq!(owner.1, owner_moved.1, "{external}");
    }
}

/// A pipeline run finished with nobody left on it, then a newer generation
/// of it finished the same stages, or the same generation moved to another
/// checkout: the unit's revision and a device's Looks Good key differ each
/// time, so a key shown before is refused after.
#[cfg(feature = "dashboard")]
#[test]
fn a_newer_run_generation_is_another_devices_review_key() {
    let keyed = |generation: u64, checkout: &str| {
        let mut finished = run(
            json!([{"alias": "impl", "program": "claude"}]),
            json!({"impl": {"alias": "impl", "status": "done"}}),
        );
        finished["generation"] = json!(generation);
        finished["cwd"] = json!(checkout);
        let input = BoardInput {
            hosts: vec![host("mba", true, vec![], vec![])],
            runs: vec![finished],
            now: Some(now()),
            ..Default::default()
        };
        let draft = draft(&input);
        let parts = draft.external_parts();
        let (mut owner, mut device) = draft.finish_for_device(None, &input);
        let keys = unit_keys(&owner, Some(&device), &parts, &[7; 32]);
        attach_unit_keys(&mut owner, &keys, false);
        attach_unit_keys(&mut device, &keys, true);
        let unit = items(&device, "finished")
            .into_iter()
            .find(|unit| unit["id"] == "work:tend/w")
            .unwrap_or_else(|| panic!("{device}"));
        (
            unit["review_key"].clone(),
            unit["card_keys"]["revision"].clone(),
        )
    };
    let (first_key, first_revision) = keyed(1, "/w/tend");
    let (second_key, second_revision) = keyed(2, "/w/tend");
    assert_ne!(first_key, second_key);
    assert_ne!(first_revision, second_revision);
    // The same generation, its checkout moved: the device shows the new
    // checkout, so its key and revision are new too.
    let (moved_key, moved_revision) = keyed(1, "/srv/tend");
    assert_ne!(first_key, moved_key);
    assert_ne!(first_revision, moved_revision);
}

/// The board's own cuts (a first line, a digest, a result to review) never
/// split an external endpoint's generated id: a device's redactor would
/// not know the few hex digits left.
#[test]
fn a_board_cut_never_splits_an_external_id() {
    let identity = crate::collaboration::redact::SAMPLE_IDENTITY;
    let participant = &identity["external:".len()..identity.rfind(':').unwrap()];
    let around = |kept: usize| format!("{} {participant} done", "w".repeat(kept - 13));
    let line = first_line(&around(159)).unwrap();
    assert!(!line.contains("external_"), "{line}");
    assert!(line.starts_with("www") && line.ends_with('…'), "{line}");
    // No space or sentence end to back off to: the digest's own last cut.
    let digested = digest(&format!("{}/{participant}", "w".repeat(80 - 13)), 80).unwrap();
    assert!(!digested.contains("external_"), "{digested}");
    let (capped, cut) = cap_chars(&around(4000), 4000);
    assert!(cut);
    assert!(!capped.contains("external_"), "{capped}");
}
