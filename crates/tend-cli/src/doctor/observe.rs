//! `tend doctor --observe`: can Tend see the agents on this machine?
//!
//! Read-only. Per provider: whether its hook is installed and how long ago
//! tendd last heard from one of its agents. Per multiplexer pane: whether
//! an agent runs there, whether tendd tracks it, and from what evidence;
//! when it does not, why, and what to do.
//!
//! `--self-test` (opt-in) makes a stand-in agent wait in a scratch tmux
//! server and checks the path a real one takes: hook → tendd → `tend go`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tend::event::{AgentKind, AgentState};
use tend::ipc::Client;
use tend::tmux::PaneInfo;
use tend::Agent;
use time::OffsetDateTime;
use tokio::time::timeout;

use super::{
    antigravity, check_one_agent_hook, claude, claude_hook_configured, codex,
    codex_hook_configured, copilot, copilot_hook_configured, paint, tilde, CheckResult, Level,
};

/// One provider's hook, as `tend doctor` checks it.
pub(super) struct ProviderHook {
    kind: AgentKind,
    label: &'static str,
    hook: CheckResult,
}

impl ProviderHook {
    fn installed(&self) -> bool {
        matches!(self.hook, CheckResult::Ok(_))
    }
}

fn provider_hooks() -> Vec<ProviderHook> {
    let mut hooks = vec![
        ProviderHook {
            kind: AgentKind::ClaudeCode,
            label: "Claude",
            hook: check_one_agent_hook("claude", claude::default_path(), claude_hook_configured),
        },
        ProviderHook {
            kind: AgentKind::Codex,
            label: "Codex",
            hook: check_one_agent_hook("codex", codex::default_path(), codex_hook_configured),
        },
    ];
    if crate::init::detect::antigravity_installed() {
        hooks.push(ProviderHook {
            kind: AgentKind::Antigravity,
            label: "Antigravity",
            hook: check_one_agent_hook(
                "agy",
                antigravity::default_path(),
                super::antigravity_hook_configured,
            ),
        });
    }
    if which::which("copilot").is_ok() {
        hooks.push(ProviderHook {
            kind: AgentKind::Copilot,
            label: "Copilot CLI",
            hook: check_one_agent_hook("copilot", copilot::default_path(), copilot_hook_configured),
        });
    }
    hooks
}

/// What Tend knows about one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Observation {
    /// tendd tracks the agent and has its provider's events.
    Observed { last_event: OffsetDateTime },
    /// tendd tracks the agent from the process or the screen, with no
    /// provider event yet.
    Inferred { why: String },
    /// An agent runs here and tendd has no record of it.
    Unobserved { why: String },
    /// No agent in this pane.
    NoAgent,
}

#[derive(Debug)]
pub(super) struct PaneRow {
    pub(super) label: String,
    pub(super) kind: Option<AgentKind>,
    pub(super) observation: Observation,
    /// Where the current state came from, for an observed agent.
    pub(super) source: Option<String>,
}

fn kind_label(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Task => "task",
        other => crate::watch::agent_kind_short(other),
    }
}

/// Why an agent of this kind has sent no provider event, and the fix.
fn no_event_why(kind: AgentKind, hooks: &[ProviderHook], codex_trust_warn: bool) -> String {
    let Some(hook) = hooks.iter().find(|hook| hook.kind == kind) else {
        return "Tend has no hooks for this program; its state comes from the screen".into();
    };
    if !hook.installed() {
        let component = match kind {
            AgentKind::ClaudeCode => "claude-hooks",
            AgentKind::Codex => "codex-hooks",
            AgentKind::Antigravity => "agy-hooks",
            AgentKind::Copilot => "copilot-hooks",
            _ => "",
        };
        return format!(
            "{} hooks are not installed: run `tend init --component {component}`, then restart it",
            hook.label
        );
    }
    if kind == AgentKind::Codex && codex_trust_warn {
        return "Codex has not trusted Tend's hooks yet (see Providers): approve them in Codex's \
                hook review, then restart it"
            .into();
    }
    "no hook event yet: it started before the hooks were installed, or has taken no turn since. \
     Send it a prompt; restart it if this stays"
        .into()
}

fn agent_for<'a>(pane: &PaneInfo, agents: &'a [Agent]) -> Option<&'a Agent> {
    let matches = |agent: &&Agent| {
        agent.pane.as_deref() == Some(pane.pane_id.as_str())
            && match (agent.tmux_socket.as_deref(), pane.socket.as_deref()) {
                (Some(left), Some(right)) => {
                    tend::backend::pane_endpoints_match(Some(&pane.pane_id), left, right)
                }
                _ => true,
            }
    };
    // A live row before a stopped one left behind by a pane id reused.
    agents
        .iter()
        .filter(matches)
        .min_by_key(|agent| agent.state == AgentState::Stopped)
}

/// Classify every pane. `discovered` maps a pane id to the agent its
/// process tree runs.
pub(super) fn classify(
    panes: &[PaneInfo],
    agents: &[Agent],
    discovered: &HashMap<String, AgentKind>,
    hooks: &[ProviderHook],
    codex_trust_warn: bool,
    now: OffsetDateTime,
) -> Vec<PaneRow> {
    panes
        .iter()
        .map(|pane| {
            let label = format!("{}:{}.{}", pane.session, pane.window_index, pane.pane_index);
            let agent = agent_for(pane, agents).filter(|agent| agent.state != AgentState::Stopped);
            let Some(agent) = agent else {
                return match discovered.get(&pane.pane_id) {
                    Some(&kind) => PaneRow {
                        label,
                        kind: Some(kind),
                        observation: Observation::Unobserved {
                            why: format!(
                                "{} runs here and tendd has no record of it; {}",
                                kind_label(kind),
                                no_event_why(kind, hooks, codex_trust_warn)
                            ),
                        },
                        source: None,
                    },
                    None => PaneRow {
                        label,
                        kind: None,
                        observation: Observation::NoAgent,
                        source: None,
                    },
                };
            };
            let source = agent.state_source.map(|provenance| {
                format!(
                    "{}{}, {}",
                    if provenance.source.is_deterministic() {
                        ""
                    } else {
                        "~"
                    },
                    provenance.source,
                    crate::relative_time(now, provenance.at)
                )
            });
            let synthetic = agent
                .session_id
                .starts_with(tend::state::SYNTHETIC_SESSION_PREFIX);
            let observation = match agent.last_event_at {
                Some(last_event) if !synthetic => Observation::Observed { last_event },
                _ => Observation::Inferred {
                    why: no_event_why(agent.kind, hooks, codex_trust_warn),
                },
            };
            PaneRow {
                label,
                kind: Some(agent.kind),
                observation,
                source,
            }
        })
        .collect()
}

/// Everything the report reads.
pub(super) struct Observed<'a> {
    pub(super) hooks: &'a [ProviderHook],
    pub(super) codex_trust: Option<&'a CheckResult>,
    pub(super) agents: &'a [Agent],
    pub(super) rows: &'a [PaneRow],
    /// Live agent records whose pane is not in the inventory.
    pub(super) orphans: usize,
    pub(super) verbose: bool,
    pub(super) now: OffsetDateTime,
}

/// The report, without color when `paint` is the identity.
pub(super) fn render(observed: &Observed<'_>, paint: &dyn Fn(Level, &str) -> String) -> String {
    let mut out = render_providers(observed, paint);
    render_panes(&mut out, observed, paint);
    out
}

fn render_providers(observed: &Observed<'_>, paint: &dyn Fn(Level, &str) -> String) -> String {
    let Observed {
        hooks,
        codex_trust,
        agents,
        now,
        ..
    } = *observed;
    let mut out = String::new();
    out.push_str("Providers\n");
    for hook in hooks {
        let live: Vec<&Agent> = agents
            .iter()
            .filter(|agent| agent.kind == hook.kind && agent.state != AgentState::Stopped)
            .collect();
        let last = live.iter().filter_map(|agent| agent.last_event_at).max();
        let (level, text) = match &hook.hook {
            CheckResult::Ok(message) => (Level::Ok, message.clone()),
            CheckResult::Warn(message) => (Level::Warn, message.clone()),
            CheckResult::Fail(message) => (Level::Fail, message.clone()),
        };
        let events = match last {
            Some(at) => format!(
                "{} agent{} · last event {}",
                live.len(),
                if live.len() == 1 { "" } else { "s" },
                crate::relative_time(now, at)
            ),
            None if live.is_empty() => "no agents running".into(),
            None => format!("{} agent{} · no event yet", live.len(), plural(live.len())),
        };
        let _ = writeln!(
            out,
            "  {} {:<12} {} · {events}",
            mark(level, paint),
            hook.label,
            tilde(&text)
        );
    }
    if let Some(CheckResult::Warn(message) | CheckResult::Fail(message)) = codex_trust {
        let _ = writeln!(
            out,
            "  {} {:<12} {}",
            mark(Level::Warn, paint),
            "Codex",
            tilde(message)
        );
    }
    out
}

fn render_panes(out: &mut String, observed: &Observed<'_>, paint: &dyn Fn(Level, &str) -> String) {
    let Observed {
        rows,
        orphans,
        verbose,
        now,
        ..
    } = *observed;

    let agent_rows: Vec<&PaneRow> = rows
        .iter()
        .filter(|row| row.observation != Observation::NoAgent)
        .collect();
    let shells = rows.len() - agent_rows.len();
    let count = |want: fn(&Observation) -> bool| {
        agent_rows
            .iter()
            .filter(|row| want(&row.observation))
            .count()
    };
    let observed = count(|o| matches!(o, Observation::Observed { .. }));
    let inferred = count(|o| matches!(o, Observation::Inferred { .. }));
    let unobserved = count(|o| matches!(o, Observation::Unobserved { .. }));
    if rows.is_empty() {
        out.push_str("\nPanes: no tmux or rmux panes found. Agents Tend watches run in a multiplexer pane.\n");
    } else {
        let _ = writeln!(
            out,
            "\nPanes ({} with an agent, {shells} without)",
            agent_rows.len()
        );
    }
    let width = agent_rows
        .iter()
        .map(|row| row.label.chars().count())
        .max()
        .unwrap_or(0)
        .min(28);
    // Problems first, so they are on screen without scrolling.
    let mut ordered = agent_rows.clone();
    ordered.sort_by_key(|row| match row.observation {
        Observation::Unobserved { .. } => 0,
        Observation::Inferred { .. } => 1,
        _ => 2,
    });
    for row in ordered {
        let kind = row.kind.map_or("-", kind_label);
        let label = crate::truncate_cell(&row.label, width);
        let (level, text) = match &row.observation {
            Observation::Observed { last_event } => {
                let mut text = format!(
                    "observed · last provider event {}",
                    crate::relative_time(now, *last_event)
                );
                if let Some(source) = row.source.as_deref().filter(|s| s.starts_with('~')) {
                    let _ = write!(text, " · state now from {source}");
                }
                (Level::Ok, text)
            }
            Observation::Inferred { why } => (
                Level::Warn,
                format!(
                    "seen without hooks ({}) · {why}",
                    row.source.as_deref().unwrap_or("process")
                ),
            ),
            Observation::Unobserved { why } => (Level::Fail, format!("not observed · {why}")),
            Observation::NoAgent => continue,
        };
        let _ = writeln!(
            out,
            "  {} {label:<width$} {kind:<7} {text}",
            mark(level, paint)
        );
    }
    if verbose {
        for row in rows
            .iter()
            .filter(|row| row.observation == Observation::NoAgent)
        {
            let _ = writeln!(out, "  · {:<width$} no agent", row.label);
        }
    }
    if orphans > 0 {
        let _ = writeln!(
            out,
            "  · {orphans} agent record{} with no live pane (paneless or closed): `tend status --all`",
            plural(orphans)
        );
    }
    let _ = write!(
        out,
        "\n{observed} observed · {inferred} without hooks · {unobserved} not observed"
    );
    if shells > 0 && !verbose {
        let _ = write!(out, " · {shells} panes without an agent (-v lists them)");
    }
    out.push('\n');
}

fn mark(level: Level, paint: &dyn Fn(Level, &str) -> String) -> String {
    paint(
        level,
        match level {
            Level::Ok => "✔",
            Level::Warn => "⚠",
            Level::Fail => "✗",
        },
    )
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

pub(crate) async fn run(
    socket: &Path,
    config: Option<&Path>,
    verbose: bool,
    self_test: bool,
) -> Result<()> {
    let client = Client::new(socket.to_path_buf());
    let Ok(Ok(agents)) = timeout(Duration::from_secs(3), client.snapshot()).await else {
        println!(
            "tendd is not answering on {}, so nothing is observed. Start it with \
             `tend daemon start`, then run `tend doctor --observe` again.",
            tilde(&socket.display().to_string())
        );
        return Ok(());
    };
    let panes = tend::tmux::canonical_panes(&crate::all_panes().await);
    let discovered = {
        let panes = panes.clone();
        tokio::task::spawn_blocking(move || tend::discovery::discover_from_panes(&panes))
            .await
            .unwrap_or_default()
    }
    .into_iter()
    .map(|found| (found.pane.pane_id, found.kind))
    .collect::<HashMap<_, _>>();
    let hooks = provider_hooks();
    let codex_trust = super::check_codex_hook_trust(config).await;
    let trust_warn = matches!(
        codex_trust,
        Some(CheckResult::Warn(_) | CheckResult::Fail(_))
    );
    let now = OffsetDateTime::now_utc();
    let rows = classify(&panes, &agents, &discovered, &hooks, trust_warn, now);
    let orphans = agents
        .iter()
        .filter(|agent| agent.state != AgentState::Stopped && agent.kind != AgentKind::Task)
        .filter(|agent| {
            !panes
                .iter()
                .any(|pane| agent_for(pane, std::slice::from_ref(agent)).is_some())
        })
        .count();
    println!("┌  tend doctor --observe (read-only)");
    let observed = Observed {
        hooks: &hooks,
        codex_trust: codex_trust.as_ref(),
        agents: &agents,
        rows: &rows,
        orphans,
        verbose,
        now,
    };
    print!("{}", render(&observed, &paint));
    if self_test {
        println!();
        self_test_run(&client, socket).await?;
    } else {
        println!(
            "└  `tend doctor --observe --self-test` makes a stand-in agent wait in a scratch tmux \
             server and checks hook → tendd → `tend go`"
        );
    }
    Ok(())
}

// ------------------------------------------------------------- self-test --

/// A scratch tmux server, killed by name (never a bare `kill-server`) when
/// dropped.
struct Scratch {
    name: String,
}

impl Scratch {
    fn tmux(&self, args: &[&str]) -> Result<String> {
        let out = std::process::Command::new("tmux")
            .args(["-L", &self.name, "-f", "/dev/null"])
            .args(args)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .context("running tmux")?;
        if !out.status.success() {
            bail!(
                "tmux {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]);
    }
}

fn hook(
    socket: &Path,
    tmux_env: &str,
    pane: &str,
    event: &str,
    body: &serde_json::Value,
) -> Result<()> {
    use std::io::Write as _;
    let exe = std::env::current_exe().context("locating tend")?;
    let mut child = std::process::Command::new(exe)
        .args(["hook", "claude", "--event", event])
        .env("TEND_SOCKET", socket)
        .env("TMUX", tmux_env)
        .env("TMUX_PANE", pane)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running `tend hook`")?;
    child
        .stdin
        .take()
        .context("hook stdin")?
        .write_all(body.to_string().as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "`tend hook claude --event {event}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

async fn wait_for<F: Fn(&Agent) -> bool>(
    client: &Client,
    session: &str,
    want: F,
) -> Option<Vec<Agent>> {
    for _ in 0..50 {
        if let Ok(agents) = client.snapshot().await {
            if agents
                .iter()
                .any(|agent| agent.session_id == session && want(agent))
            {
                return Some(agents);
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

fn step(ok: bool, text: &str) {
    let level = if ok { Level::Ok } else { Level::Fail };
    println!("  {} {text}", mark(level, &paint));
}

async fn self_test_run(client: &Client, socket: &Path) -> Result<()> {
    println!("Self-test: a stand-in agent waits in a scratch tmux server");
    if which::which("tmux").is_err() {
        step(false, "tmux is not on PATH; the self-test needs it");
        return Ok(());
    }
    let id = format!("tend-self-test-{}", std::process::id());
    let scratch = Scratch { name: id.clone() };
    scratch.tmux(&[
        "new-session",
        "-d",
        "-s",
        "self-test",
        "-x",
        "80",
        "-y",
        "24",
        "sh -c 'echo Tend self-test pane; exec cat'",
    ])?;
    let info = scratch.tmux(&[
        "display",
        "-p",
        "-t",
        "self-test",
        "#{socket_path}|#{pid}|#{session_id}|#{pane_id}",
    ])?;
    let [path, pid, session, pane] = info.split('|').collect::<Vec<_>>()[..] else {
        bail!("reading the scratch pane: {info}");
    };
    // `$TMUX` as tmux sets it inside a pane: socket, server pid, session.
    let tmux_env = format!("{path},{pid},{}", session.trim_start_matches('$'));
    let pane = pane.to_string();

    hook(
        socket,
        &tmux_env,
        &pane,
        "session_start",
        &serde_json::json!({ "session_id": id }),
    )?;
    hook(
        socket,
        &tmux_env,
        &pane,
        "notification",
        &serde_json::json!({
            "session_id": id,
            "notification_type": "elicitation_dialog",
            "message": "Tend self-test: waiting for you",
        }),
    )?;
    let waiting = wait_for(client, &id, |agent| agent.state == AgentState::WaitingInput).await;
    step(
        waiting.is_some(),
        "hook → tendd: the stand-in agent shows as waiting on you",
    );
    if let Some(agents) = &waiting {
        let panes = crate::all_panes().await;
        match crate::attend::go_reaches(agents, &panes, &id) {
            Some(true) => step(true, "`tend go` picks it first"),
            Some(false) => step(
                true,
                "`tend go --cycle` reaches it (plain `tend go` picks an agent that has waited longer)",
            ),
            None => step(false, "`tend go` does not list it: its pane is not in the pane inventory"),
        }
        let selected = scratch.tmux(&["select-pane", "-t", &pane]).is_ok();
        step(
            selected,
            "the pane `tend go` would focus exists and takes focus",
        );
    }

    // Leave nothing behind: end the stand-in session, then the server.
    let _ = hook(
        socket,
        &tmux_env,
        &pane,
        "session_end",
        &serde_json::json!({ "session_id": id }),
    );
    drop(scratch);
    let gone = wait_for(client, &id, |agent| agent.state != AgentState::Stopped)
        .await
        .is_none();
    println!(
        "└  {}",
        if gone {
            "scratch server and stand-in agent removed"
        } else {
            "scratch server removed; the stand-in agent's row stops on tendd's next sweep"
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, session: &str) -> PaneInfo {
        let mut pane = crate::tests::pane(id, session);
        pane.window_index = "1".into();
        pane.pane_index = "0".into();
        pane
    }

    fn hooks(claude: bool) -> Vec<ProviderHook> {
        vec![
            ProviderHook {
                kind: AgentKind::ClaudeCode,
                label: "Claude",
                hook: if claude {
                    CheckResult::Ok("hook installed in ~/.claude/settings.json".into())
                } else {
                    CheckResult::Fail("missing".into())
                },
            },
            ProviderHook {
                kind: AgentKind::Codex,
                label: "Codex",
                hook: CheckResult::Ok("hook installed in ~/.codex/config.toml".into()),
            },
        ]
    }

    #[test]
    fn every_pane_gets_its_observation_and_why() {
        let now = OffsetDateTime::now_utc();
        let panes = vec![
            pane("%1", "hooked"),
            pane("%2", "synthetic"),
            pane("%3", "unseen"),
            pane("%4", "shell"),
        ];
        let mut hooked = crate::tests::agent("s1", Some("%1"), AgentState::Working, "go");
        hooked.last_event_at = Some(now - time::Duration::seconds(5));
        let mut synthetic = crate::tests::agent(
            &format!("{}%2", tend::state::SYNTHETIC_SESSION_PREFIX),
            Some("%2"),
            AgentState::Idle,
            "",
        );
        synthetic.kind = AgentKind::Codex;
        let agents = vec![hooked, synthetic];
        let discovered = HashMap::from([
            ("%2".to_string(), AgentKind::Codex),
            ("%3".to_string(), AgentKind::ClaudeCode),
        ]);
        let rows = classify(&panes, &agents, &discovered, &hooks(false), false, now);
        assert!(matches!(rows[0].observation, Observation::Observed { .. }));
        match &rows[1].observation {
            Observation::Inferred { why } => assert!(why.contains("Send it a prompt"), "{why}"),
            other => panic!("{other:?}"),
        }
        match &rows[2].observation {
            Observation::Unobserved { why } => {
                assert!(why.contains("tend init --component claude-hooks"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(rows[3].observation, Observation::NoAgent);

        let plain = |_: Level, text: &str| text.to_string();
        let hooks = hooks(false);
        let mut observed = Observed {
            hooks: &hooks,
            codex_trust: None,
            agents: &agents,
            rows: &rows,
            orphans: 0,
            verbose: false,
            now,
        };
        let out = render(&observed, &plain);
        assert!(out.contains("Panes (3 with an agent, 1 without)"), "{out}");
        assert!(
            out.contains("1 observed · 1 without hooks · 1 not observed"),
            "{out}"
        );
        let unseen = out.find("unseen").unwrap();
        let hooked = out.find("hooked").unwrap();
        assert!(unseen < hooked, "problems first: {out}");
        assert!(!out.contains("shell:"), "shells only with -v: {out}");
        observed.verbose = true;
        let verbose = render(&observed, &plain);
        assert!(verbose.contains("shell:1.0"), "{verbose}");
    }

    #[test]
    fn codex_trust_is_named_as_the_reason() {
        let why = no_event_why(AgentKind::Codex, &hooks(true), true);
        assert!(why.contains("trusted"), "{why}");
        let why = no_event_why(AgentKind::Opencode, &hooks(true), false);
        assert!(why.contains("from the screen"), "{why}");
    }
}
