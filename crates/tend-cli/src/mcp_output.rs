//! Bounded MCP views; daemon and CLI history/topology contracts stay intact.
use serde_json::{json, Value};
use std::time::Duration;
use tend::ipc::Client;

pub const DEFAULT_HISTORY_LIMIT: usize = 20;
pub const MAX_HISTORY_LIMIT: usize = 100;
const MAX_FLEET_AGENTS: usize = 20;

pub fn history_limit(args: &Value) -> Result<usize, &'static str> {
    let full = args.get("full").and_then(Value::as_bool).unwrap_or(false);
    let Some(value) = args.get("limit") else {
        return Ok(if full { 0 } else { DEFAULT_HISTORY_LIMIT });
    };
    let limit = value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("limit must be a non-negative integer")?;
    if !full && !(1..=MAX_HISTORY_LIMIT).contains(&limit) {
        return Err("limit must be 1..100; use full=true for an explicit larger/full history read");
    }
    Ok(limit)
}

pub async fn recent_prompts(client: &Client, args: &Value) -> Result<Value, String> {
    let limit = history_limit(args).map_err(str::to_owned)?;
    // One extra entry detects truncation without downloading retained history.
    let fetch = if limit == 0 {
        0
    } else {
        limit.saturating_add(1)
    };
    let mut prompts = client
        .recent_prompts(args.get("pane").and_then(Value::as_str), Some(fetch))
        .await
        .map_err(|error| error.to_string())?;
    let has_more = limit > 0 && prompts.len() > limit;
    if limit > 0 {
        prompts.truncate(limit);
    }
    Ok(json!({"prompts":prompts,"has_more":has_more}))
}

pub fn validate_message_read(args: &Value) -> Result<(), &'static str> {
    let exact = args
        .get("request_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.trim().is_empty());
    if args.get("after_update").is_some() && !exact {
        return Err("after_update requires an exact request_id");
    }
    if args.get("include_body").and_then(Value::as_bool) == Some(true)
        && !exact
        && args.get("full").and_then(Value::as_bool) != Some(true)
    {
        return Err("include_body requires an exact request_id; use inbox for pending instructions or full=true for explicit full history");
    }
    if args
        .get("after_update")
        .is_some_and(|value| value.as_u64().is_none())
    {
        return Err("after_update must be a non-negative integer");
    }
    Ok(())
}

fn timestamp(at: time::OffsetDateTime) -> Option<String> {
    at.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// `last_notification` outlives the wait that produced it: a resolved prompt
/// leaves it set while the agent works or idles. Report it only while the
/// current state still needs someone (the same states `needs_attention` counts).
pub fn current_attention(agent: &tend::Agent) -> Option<String> {
    matches!(
        agent.state,
        tend::AgentState::WaitingInput | tend::AgentState::WaitingChoice | tend::AgentState::Error
    )
    .then(|| agent.last_notification.as_deref())
    .flatten()
    .map(|s| crate::truncate_cell(s, 160))
}

fn fleet_agent_row(agent: &tend::Agent) -> Value {
    let mut row = json!({"pane":agent.pane,"socket":agent.tmux_socket,"kind":agent.kind,
        "agent_session_id":agent.session_id,"state":agent.state,
        "last_activity_at":timestamp(agent.last_activity_at),
        "attention":current_attention(agent)});
    add_state_evidence(&mut row, agent);
    row
}

/// Whether `agent` is only a pane's placeholder: a process or a screen showed
/// it, and no hook or command line has named its session.
fn session_unknown(agent: &tend::Agent) -> bool {
    agent
        .session_id
        .starts_with(tend::state::SYNTHETIC_SESSION_PREFIX)
}

/// What an idle agent left running or scheduled. An agent that reported none
/// says all zeros; one that reported nothing is `"unknown"`, not done.
pub fn background_evidence(agent: &tend::Agent) -> Option<Value> {
    (agent.state == tend::AgentState::Idle).then(|| {
        agent
            .background
            .map_or_else(|| json!("unknown"), |background| json!(background))
    })
}

/// What a caller must weigh before it hands work to `agent` or calls it done:
/// the same for a local and a Fleet summary.
pub fn add_state_evidence(row: &mut Value, agent: &tend::Agent) {
    if let Some(background) = background_evidence(agent) {
        row["background"] = background;
    }
    if session_unknown(agent) {
        row["agent_session"] = json!("unknown");
    }
    if let Some(evidence) = agent.state_source {
        row["state_source"] = json!(evidence.source);
    }
    if let Some(since) = agent.working_unverified_since.and_then(timestamp) {
        row["working_unverified_since"] = json!(since);
    }
    if let Some(at) = agent.last_response_at.and_then(timestamp) {
        row["last_response_at"] = json!(at);
    }
    if let Some(scope) = &agent.rate_limit_scope {
        row["rate_limit_scope"] = json!(scope);
    }
    if let Some(source) = &agent.rate_limit_source {
        row["rate_limit_source"] = json!(source);
    }
    if let Some(until) = agent.rate_limited_until.and_then(timestamp) {
        row["rate_limited_until"] = json!(until);
    }
}

/// The live agent of one pane of a Fleet host, from the published list. One
/// that ended is not the pane's agent, as in [`fleet_view`].
fn fleet_pane_agent<'a>(
    snapshot: &'a tend::fleet::FleetSnapshot,
    alias: &str,
    key: &tend::PaneKey,
) -> Option<&'a tend::Agent> {
    let host = snapshot.hosts.iter().find(|host| host.alias == alias)?;
    let remote = host.remote.as_ref()?;
    let panes = crate::fleet_cli::panes_by_kind(remote);
    let (kind, pane) = panes
        .iter()
        .find(|(kind, pane)| &tend::PaneKey::from_pane(*kind, pane) == key)?;
    tend::topology::agent_in_pane(*kind, pane, &panes, &remote.agents)
        .filter(|agent| agent.state != tend::AgentState::Stopped)
}

/// The session a message to one pane of a Fleet host goes to, by the same
/// rows that host may deliver to (`collaboration::participants_from`): not a
/// background task the pane also shows, a placeholder, or a row left from an
/// earlier server that had a pane of this id.
pub fn fleet_pane_session(
    snapshot: &tend::fleet::FleetSnapshot,
    alias: &str,
    key: &tend::PaneKey,
) -> Option<String> {
    let host = snapshot.hosts.iter().find(|host| host.alias == alias)?;
    let remote = host.remote.as_ref()?;
    let panes = crate::fleet_cli::panes_by_kind(remote);
    let (kind, pane) = panes
        .iter()
        .find(|(kind, pane)| &tend::PaneKey::from_pane(*kind, pane) == key)?;
    let addressable: Vec<tend::Agent> = remote
        .agents
        .iter()
        .filter(|agent| {
            agent.state != tend::AgentState::Stopped
                && agent.kind != tend::AgentKind::Task
                && !session_unknown(agent)
        })
        .cloned()
        .collect();
    let addressable = tend::collaboration::without_earlier_servers(addressable, &remote.panes);
    tend::topology::agent_in_pane(*kind, pane, &panes, &addressable)
        .map(|agent| agent.session_id.clone())
}

/// One pane of a Fleet host and its agent, from the published list: no
/// screen is read. `None` when this list no longer has the pane.
pub fn fleet_pane_view(
    snapshot: &tend::fleet::FleetSnapshot,
    alias: &str,
    key: &tend::PaneKey,
) -> Option<Value> {
    let host = snapshot.hosts.iter().find(|host| host.alias == alias)?;
    let remote = host.remote.as_ref()?;
    crate::fleet_cli::panes_by_kind(remote)
        .iter()
        .find(|(kind, pane)| &tend::PaneKey::from_pane(*kind, pane) == key)?;
    let agent = fleet_pane_agent(snapshot, alias, key);
    Some(json!({"host":alias,"host_state":host.state,"pane_key":key,
        "observed_at":timestamp(remote.observed_at),"agent":agent.map(fleet_agent_row)}))
}

pub fn fleet_view(snapshot: &tend::fleet::FleetSnapshot, full: bool) -> Value {
    if full {
        return json!(snapshot);
    }
    let hosts: Vec<_> = snapshot.hosts.iter().map(|host| {
        let mut active: Vec<_> = host.remote.iter().flat_map(|r| &r.agents)
            .filter(|agent| agent.state != tend::AgentState::Stopped).collect();
        active.sort_by(|a,b| (&a.pane, &a.session_id).cmp(&(&b.pane, &b.session_id)));
        let count = active.len();
        let agents: Vec<_> = active.into_iter().take(MAX_FLEET_AGENTS).map(fleet_agent_row).collect();
        json!({"alias":host.alias,"local":host.local,"node_id":host.node_id,
            "labels":host.labels,"capabilities":host.capabilities,"mode":host.mode,"state":host.state,
            "tend_version":host.tend_version,"daemon_generation":host.daemon_generation,"latency_ms":host.latency_ms,
            "last_seen_at":host.last_seen_at.and_then(timestamp),"observed_at":host.remote.as_ref().and_then(|r| timestamp(r.observed_at)),
            "error":host.error.as_deref().map(|s| crate::truncate_cell(s,160)),
            "agent_count":host.agent_count(),"active_agent_count":count,
            "pane_count":host.pane_count(),"needs_attention":host.needs_attention(),
            "agents":agents,"agents_truncated":count > MAX_FLEET_AGENTS})
    }).collect();
    json!({"generated_at":timestamp(snapshot.generated_at),"hosts":hosts})
}

pub async fn human_actions_supported(client: &Client) -> bool {
    client
        .hello(Duration::from_secs(2))
        .await
        .is_ok_and(|hello| {
            hello
                .capabilities
                .iter()
                .any(|c| c == tend::collaboration::HUMAN_ACTIONS_CAPABILITY)
        })
}

pub async fn require_human_actions(client: &Client) -> Result<(), String> {
    if human_actions_supported(client).await {
        return Ok(());
    }
    Err("running tendd has not advertised human-action support; ask in the existing user conversation or upgrade the daemon. Do not retry peer aliases or impersonate the console".into())
}

/// Refuse to send withdrawals to a daemon that would silently drop them.
pub async fn require_reply_wake_withdraw(client: &Client, ids: &[String]) -> Result<(), String> {
    if ids.is_empty()
        || client
            .hello(Duration::from_secs(2))
            .await
            .is_ok_and(|hello| {
                hello
                    .capabilities
                    .iter()
                    .any(|c| c == tend::collaboration::REPLY_WAKE_WITHDRAW_CAPABILITY)
            })
    {
        return Ok(());
    }
    Err("running tendd cannot withdraw reply wakes; upgrade the daemon, or send without withdraw_reply_wakes".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fleet_pane_read_without_its_screen_names_its_own_agent_only() {
        let agent = |id: &str, socket: Option<&str>, state| {
            let mut agent = crate::tests::agent(id, Some("%1"), state, "a prompt");
            agent.tmux_socket = socket.map(Into::into);
            agent
        };
        let mut host = crate::fleet_watch::tests::host();
        let remote = host.remote.as_mut().unwrap();
        let key = tend::PaneKey::from_pane(tend::HostKind::Tmux, &remote.panes[0]);
        let mut elsewhere = remote.panes[0].clone();
        elsewhere.socket = Some("work".into());
        remote.panes.push(elsewhere);
        remote.agents = vec![
            agent("before", Some("default"), tend::AgentState::Stopped),
            agent("mine", Some("default"), tend::AgentState::Working),
            agent("other", Some("work"), tend::AgentState::Working),
            agent("either", None, tend::AgentState::Working),
        ];
        let mut snapshot = tend::fleet::FleetSnapshot {
            generated_at: time::OffsetDateTime::now_utc(),
            hosts: vec![host],
        };
        let view = fleet_pane_view(&snapshot, "dev", &key).unwrap();
        assert_eq!(view["agent"]["agent_session_id"], "mine", "{view}");
        assert_eq!(view["host_state"], "online");
        assert!(view.get("capture").is_none());

        // It ended, and its shell is still open.
        let remote = snapshot.hosts[0].remote.as_mut().unwrap();
        remote.agents.retain(|agent| agent.session_id != "mine");
        let view = fleet_pane_view(&snapshot, "dev", &key).unwrap();
        assert!(view["agent"].is_null(), "{view}");

        // An agent that did not say which server it is on may be the other's.
        let remote = snapshot.hosts[0].remote.as_mut().unwrap();
        remote.agents.retain(|agent| agent.session_id == "either");
        let view = fleet_pane_view(&snapshot, "dev", &key).unwrap();
        assert!(view["agent"].is_null(), "{view}");

        // The id was taken by a pane of another window since it was looked up.
        let remote = snapshot.hosts[0].remote.as_mut().unwrap();
        remote.panes[0].window_id = "@7".into();
        assert!(fleet_pane_view(&snapshot, "dev", &key).is_none());
    }

    /// A caller decides the same way about a local and a remote agent.
    #[test]
    fn local_and_fleet_rows_carry_the_same_evidence() {
        let at = time::OffsetDateTime::UNIX_EPOCH;
        let mut agent = crate::tests::agent("s", Some("%1"), tend::AgentState::Idle, "p");
        let evidence = |agent: &tend::Agent| {
            let mut local = json!({});
            add_state_evidence(&mut local, agent);
            let fleet = fleet_agent_row(agent);
            for (field, value) in local.as_object().unwrap() {
                assert_eq!(&fleet[field], value, "{field}");
            }
            fleet
        };
        let row = evidence(&agent);
        assert_eq!(row["background"], "unknown");
        assert!(row.get("agent_session").is_none());
        assert!(row.get("rate_limited_until").is_none());

        agent.session_id = "synthetic-7:default:%1".into();
        agent.background = Some(tend::state::BackgroundWork::default());
        agent.rate_limited_until = Some(at);
        agent.last_response_at = Some(at);
        agent.state_source = Some(tend::provenance::StateProvenance {
            source: tend::provenance::StateSource::Screen,
            at,
            deterministic_at: None,
        });
        let row = evidence(&agent);
        assert_eq!(row["background"]["shells"], 0);
        assert_eq!(row["agent_session"], "unknown");
        assert_eq!(row["state_source"], "screen");
        assert_eq!(row["rate_limited_until"], "1970-01-01T00:00:00Z");
        assert_eq!(row["last_response_at"], "1970-01-01T00:00:00Z");

        // What a working agent has in the background is not known yet.
        agent.state = tend::AgentState::Working;
        assert!(evidence(&agent).get("background").is_none());
    }

    #[tokio::test]
    async fn history_bounds_and_capability_are_enforced_over_ipc() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bounded.sock");
        let store = tend::Store::shared();
        for i in 0..25 {
            store
                .history()
                .append(tend::history::HistoryEntry::new(
                    tend::AgentKind::Codex,
                    "session",
                    "rmux:%1",
                    format!("prompt {i}"),
                    time::OffsetDateTime::now_utc(),
                    None,
                ))
                .await;
        }
        let server = tend::ipc::Server::new(socket.clone(), store).with_backends(vec![]);
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let daemon = tokio::spawn(async move { server.run(rx).await.unwrap() });
        tokio::time::timeout(Duration::from_secs(5), async {
            // A Windows named pipe leaves no file to wait for.
            while !tend::transport::endpoint_is_live(&socket) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let client = Client::new(socket);
        for (args, count, more) in [
            (json!({}), 20, true),
            (json!({"limit":5}), 5, true),
            (json!({"full":true}), 25, false),
            (json!({"pane":"rmux:%2"}), 0, false),
        ] {
            let view = recent_prompts(&client, &args).await.unwrap();
            assert_eq!(view["prompts"].as_array().unwrap().len(), count);
            assert_eq!(view["has_more"], more);
        }
        assert!(require_human_actions(&client).await.is_ok());
        shutdown.send(()).unwrap();
        daemon.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_daemon_does_not_enable_human_actions() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("legacy.sock");
        let listener = tend::transport::Listener::bind(&socket).unwrap();
        let daemon = tokio::spawn(async move {
            let stream = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["kind"],
                "hello"
            );
            reader
                .get_mut()
                .write_all(b"{\"ok\":true,\"capabilities\":[]}\n")
                .await
                .unwrap();
        });
        let error = require_human_actions(&Client::new(socket))
            .await
            .unwrap_err();
        assert!(error.contains("existing user conversation"));
        daemon.await.unwrap();
    }

    #[test]
    fn history_is_bounded_unless_full_is_explicit() {
        assert_eq!(history_limit(&json!({})), Ok(20));
        assert_eq!(history_limit(&json!({"limit":5})), Ok(5));
        assert_eq!(history_limit(&json!({"limit":100})), Ok(100));
        for limit in [json!(0), json!(101), json!(-1), json!("5")] {
            assert!(history_limit(&json!({"limit":limit})).is_err());
        }
        assert_eq!(history_limit(&json!({"full":true})), Ok(0));
        assert_eq!(history_limit(&json!({"full":true,"limit":500})), Ok(500));
    }

    #[test]
    fn instruction_reads_require_an_exact_request_or_explicit_full_history() {
        for args in [
            json!({}),
            json!({"include_body":true,"request_id":"req-1"}),
            json!({"include_body":true,"full":true}),
            json!({"after_update":0,"request_id":"req-1"}),
        ] {
            assert!(validate_message_read(&args).is_ok());
        }
        for args in [
            json!({"include_body":true}),
            json!({"include_body":true,"request_id":" "}),
            json!({"after_update":0}),
            json!({"after_update":-1,"request_id":"req-1"}),
            json!({"after_update":"0","request_id":"req-1"}),
            json!({"after_update":null,"request_id":"req-1"}),
        ] {
            assert!(validate_message_read(&args).is_err());
        }
    }

    #[test]
    fn fleet_summary_omits_prompt_bodies_and_bounds_active_agents() {
        let agents: Vec<_> = (0..25)
            .map(|i| {
                json!({"kind":"codex","session_id":format!("s{i}"),
            "pane":format!("rmux:%{i}"),"state":if i==24 {"stopped"} else {"working"},
            "started_at":"2026-10-15T00:00:00Z","last_activity_at":"2026-10-15T00:00:00Z",
            "state_entered_at":"2026-10-15T00:00:00Z","last_prompt":"PRIVATE PROMPT"})
            })
            .collect();
        let snapshot: tend::fleet::FleetSnapshot = serde_json::from_value(json!({
            "generated_at":"2026-10-15T00:00:00Z","hosts":[{"alias":"local","local":true,
            "ssh_target":"","labels":{},"annotations":{},"mode":"control","state":"online",
            "remote":{"revision":1,"observed_at":"2026-10-15T00:00:00Z","agents":agents,
                "panes":[],"sessions":[],"backends":[]}}]}))
        .unwrap();
        let summary = fleet_view(&snapshot, false);
        assert_eq!(summary["hosts"][0]["agents"].as_array().unwrap().len(), 20);
        assert_eq!(summary["generated_at"], "2026-10-15T00:00:00Z");
        assert!(summary["hosts"][0]["agents"][0]["agent_session_id"].is_string());
        assert_eq!(summary["hosts"][0]["agent_count"], 25);
        assert_eq!(summary["hosts"][0]["active_agent_count"], 24);
        assert_eq!(summary["hosts"][0]["agents_truncated"], true);
        assert!(!summary.to_string().contains("PRIVATE PROMPT"));
        assert_eq!(fleet_view(&snapshot, true), json!(snapshot));
    }

    #[test]
    fn fleet_summary_attention_follows_current_state_not_stale_notifications() {
        let notice = "Claude needs your permission to use Bash";
        let states = [
            "starting",
            "working",
            "idle",
            "waiting_input",
            "waiting_choice",
            "error",
        ];
        let agents: Vec<_> = states
            .iter()
            .enumerate()
            .map(|(i, state)| {
                json!({"kind":"claude_code","session_id":format!("s{i}"),
            "pane":format!("rmux:%{i}"),"state":state,"last_notification":notice,
            "started_at":"2026-10-15T00:00:00Z","last_activity_at":"2026-10-15T00:00:00Z",
            "state_entered_at":"2026-10-15T00:00:00Z"})
            })
            .collect();
        let snapshot: tend::fleet::FleetSnapshot = serde_json::from_value(json!({
            "generated_at":"2026-10-15T00:00:00Z","hosts":[{"alias":"local","local":true,
            "ssh_target":"","labels":{},"annotations":{},"mode":"control","state":"online",
            "remote":{"revision":1,"observed_at":"2026-10-15T00:00:00Z","agents":agents,
                "panes":[],"sessions":[],"backends":[]}}]}))
        .unwrap();
        let summary = fleet_view(&snapshot, false);
        let host = &summary["hosts"][0];
        let attention: Vec<_> = host["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|agent| {
                (
                    agent["state"].as_str().unwrap(),
                    !agent["attention"].is_null(),
                )
            })
            .collect();
        assert_eq!(
            attention,
            [
                ("starting", false),
                ("working", false),
                ("idle", false),
                ("waiting_input", true),
                ("waiting_choice", true),
                ("error", true),
            ]
        );
        // Per-agent attention and the host badge count the same agents.
        assert_eq!(host["needs_attention"], 3);
        assert_eq!(host["agents"][3]["attention"], notice);
        // An idle agent's leftover notification stays available in full mode.
        assert_eq!(
            fleet_view(&snapshot, true)["hosts"][0]["remote"]["agents"][2]["last_notification"],
            notice
        );
    }
}
