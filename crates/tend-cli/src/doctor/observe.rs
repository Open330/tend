//! `tend doctor --observe`: can Tend see the agents on this machine?
//!
//! Read-only. Per provider: whether its hook is installed and how long ago
//! tendd last heard from one of its agents. Per multiplexer pane: whether
//! an agent runs there, whether tendd tracks it, and from what evidence;
//! when it does not, why, and what to do.
//!
//! `--self-test` (opt-in) builds a private tend (own tendd, socket, data
//! and tmux server), makes a stand-in agent wait there and checks the path
//! a real one takes: hook → tendd → `tend go` focusing its pane.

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
    if which::which("opencode").is_ok()
        || crate::init::files::opencode::config_dir().is_some_and(|dir| dir.exists())
    {
        hooks.push(ProviderHook {
            kind: AgentKind::Opencode,
            label: "opencode",
            hook: opencode_plugins(),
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

/// opencode reports through tend's plugins: `plugins/tend.ts` (1.x) and
/// `plugins/tend/tui.ts` (2.x). Either one installed is enough.
fn opencode_plugins() -> CheckResult {
    use crate::init::files::opencode;
    let paths: Vec<std::path::PathBuf> = [opencode::default_path(), opencode::tui_path()]
        .into_iter()
        .flatten()
        .collect();
    let installed: Vec<String> = paths
        .iter()
        .filter(|path| {
            std::fs::read_to_string(path).is_ok_and(|text| opencode::plugin_configured(&text))
        })
        .map(|path| path.display().to_string())
        .collect();
    if installed.is_empty() {
        CheckResult::Fail(format!(
            "no tend plugin in {} — run `tend init --component opencode-hooks`",
            opencode::config_dir().map_or_else(
                || "opencode's plugins directory".to_string(),
                |dir| dir.join("plugins").display().to_string()
            )
        ))
    } else {
        CheckResult::Ok(format!("plugin installed in {}", installed.join(", ")))
    }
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
    /// A record exists but cannot be trusted for this pane: it names no
    /// server while several share the pane id, or the pane now runs a shell.
    Uncertain { why: String },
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
            AgentKind::Opencode => "opencode-hooks",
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

/// A pane across servers: its socket and id. Pane ids repeat from one
/// tmux server to the next, so the id alone names no pane.
pub(super) type PaneIdentity = (Option<String>, String);

pub(super) fn identity(pane: &PaneInfo) -> PaneIdentity {
    (pane.socket.clone(), pane.pane_id.clone())
}

/// Which live record, if any, is this pane's.
enum RecordMatch<'a> {
    One(&'a Agent),
    /// A record names this pane id but no server, and several servers have
    /// a pane with that id.
    Ambiguous(usize),
    None,
}

/// Whether a record can be about this pane: same id, and the same server
/// when both name one.
fn same_endpoint(agent: &Agent, pane: &PaneInfo) -> Option<bool> {
    if agent.pane.as_deref() != Some(pane.pane_id.as_str()) {
        return None;
    }
    Some(
        match (agent.tmux_socket.as_deref(), pane.socket.as_deref()) {
            (Some(left), Some(right)) => {
                tend::backend::pane_endpoints_match(Some(&pane.pane_id), left, right)
            }
            _ => false,
        },
    )
}

fn record_for<'a>(pane: &PaneInfo, panes: &[PaneInfo], agents: &'a [Agent]) -> RecordMatch<'a> {
    let live = agents
        .iter()
        .filter(|agent| agent.state != AgentState::Stopped);
    let mut loose = None;
    for agent in live {
        match same_endpoint(agent, pane) {
            Some(true) => return RecordMatch::One(agent),
            Some(false) if agent.tmux_socket.is_none() || pane.socket.is_none() => {
                loose.get_or_insert(agent);
            }
            _ => {}
        }
    }
    let Some(agent) = loose else {
        return RecordMatch::None;
    };
    let servers = panes
        .iter()
        .filter(|other| other.pane_id == pane.pane_id)
        .count();
    if servers > 1 {
        RecordMatch::Ambiguous(servers)
    } else {
        RecordMatch::One(agent)
    }
}

/// A provider Tend tells apart by process: a mismatch between two of
/// these is a different agent, not a guess.
fn provider_kind(kind: AgentKind) -> bool {
    matches!(
        kind,
        AgentKind::ClaudeCode
            | AgentKind::Codex
            | AgentKind::Opencode
            | AgentKind::Antigravity
            | AgentKind::Copilot
    )
}

/// A shell in the foreground: whatever agent was here has exited.
fn is_shell(command: &str) -> bool {
    let name = tend::discovery::command_name(command).trim_start_matches('-');
    matches!(
        name,
        "zsh" | "bash" | "sh" | "fish" | "dash" | "ksh" | "tcsh" | "csh" | "nu" | "pwsh"
    )
}

/// Why the pane's live record is no longer its agent, and which agent the
/// row then names; `None` when the record still fits the pane's process.
fn stale_record(
    agent: &Agent,
    pane: &PaneInfo,
    running: Option<AgentKind>,
    hooks: &[ProviderHook],
    codex_trust_warn: bool,
) -> Option<(AgentKind, String)> {
    // The pane's process runs a different provider than the record names:
    // another agent started in this pane, and the record is the old one's.
    if let Some(now_running) = running
        .filter(|kind| *kind != agent.kind && provider_kind(*kind) && provider_kind(agent.kind))
    {
        return Some((
            now_running,
            format!(
                "stale record: tendd lists {} here, but the pane now runs {}, which tendd has \
                 no record of; {}",
                kind_label(agent.kind),
                kind_label(now_running),
                no_event_why(now_running, hooks, codex_trust_warn)
            ),
        ));
    }
    // The record says an agent is here; the pane's own process says a shell
    // is. The agent exited and the record has not caught up.
    (running.is_none() && agent.kind != AgentKind::Task && is_shell(&pane.current_command)).then(
        || {
            (
                agent.kind,
                format!(
                    "stale record: tendd lists {} here, but the pane now runs `{}`; the agent \
                     has likely exited",
                    kind_label(agent.kind),
                    tend::discovery::command_name(&pane.current_command)
                ),
            )
        },
    )
}

/// Live records that match no pane in the inventory.
pub(super) fn orphan_records(panes: &[PaneInfo], agents: &[Agent]) -> usize {
    agents
        .iter()
        .filter(|agent| agent.state != AgentState::Stopped && agent.kind != AgentKind::Task)
        .filter(|agent| {
            !panes.iter().any(|pane| {
                same_endpoint(agent, pane).is_some_and(|exact| {
                    exact || agent.tmux_socket.is_none() || pane.socket.is_none()
                })
            })
        })
        .count()
}

async fn discover_panes(panes: &[PaneInfo]) -> HashMap<PaneIdentity, AgentKind> {
    let panes = panes.to_vec();
    tokio::task::spawn_blocking(move || tend::discovery::discover_from_panes(&panes))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|found| (identity(&found.pane), found.kind))
        .collect()
}

/// Count the same unobserved agent panes shown by doctor.
pub(crate) async fn unobserved_panes(
    panes: &[PaneInfo],
    agents: &[Agent],
    now: OffsetDateTime,
) -> usize {
    let discovered = discover_panes(panes).await;
    classify(panes, agents, &discovered, &[], false, now)
        .into_iter()
        .filter(|row| matches!(row.observation, Observation::Unobserved { .. }))
        .count()
}

/// Classify every pane. `discovered` maps a pane to the agent its process
/// tree runs now.
pub(super) fn classify(
    panes: &[PaneInfo],
    agents: &[Agent],
    discovered: &HashMap<PaneIdentity, AgentKind>,
    hooks: &[ProviderHook],
    codex_trust_warn: bool,
    now: OffsetDateTime,
) -> Vec<PaneRow> {
    panes
        .iter()
        .map(|pane| {
            let label = format!("{}:{}.{}", pane.session, pane.window_index, pane.pane_index);
            let running = discovered.get(&identity(pane)).copied();
            let agent = match record_for(pane, panes, agents) {
                RecordMatch::One(agent) => agent,
                RecordMatch::Ambiguous(servers) => {
                    return PaneRow {
                        label,
                        kind: running,
                        observation: Observation::Uncertain {
                            why: format!(
                                "ambiguous: a tendd record names pane {} but no server, and {servers} \
                                 servers have a pane {}; Tend cannot tell which this is",
                                pane.pane_id, pane.pane_id
                            ),
                        },
                        source: None,
                    };
                }
                RecordMatch::None => {
                    return match running {
                        Some(kind) => PaneRow {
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
                }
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
            if let Some((kind, why)) =
                stale_record(agent, pane, running, hooks, codex_trust_warn)
            {
                return PaneRow {
                    label,
                    kind: Some(kind),
                    observation: Observation::Uncertain { why },
                    source,
                };
            }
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
    let uncertain = count(|o| matches!(o, Observation::Uncertain { .. }));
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
        Observation::Uncertain { .. } => 1,
        Observation::Inferred { .. } => 2,
        _ => 3,
    });
    for row in ordered {
        let kind = row.kind.map_or("-", kind_label);
        let label = crate::truncate_cell(&row.label, width);
        let Some((level, text)) = pane_line(row, now) else {
            continue;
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
    if uncertain > 0 {
        let _ = write!(out, " · {uncertain} uncertain");
    }
    if shells > 0 && !verbose {
        let _ = write!(out, " · {shells} panes without an agent (-v lists them)");
    }
    out.push('\n');
}

/// One pane's verdict; `None` for a pane without an agent.
fn pane_line(row: &PaneRow, now: OffsetDateTime) -> Option<(Level, String)> {
    Some(match &row.observation {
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
        Observation::Uncertain { why } => (Level::Warn, why.clone()),
        Observation::NoAgent => return None,
    })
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
        // The self-test runs its own tendd, so it still answers whether
        // hooks reach a daemon and `tend go` gets there.
        if self_test {
            println!();
            self_test_run().await?;
        }
        return Ok(());
    };
    let panes = tend::tmux::canonical_panes(&crate::all_panes().await);
    let discovered = discover_panes(&panes).await;
    let hooks = provider_hooks();
    let codex_trust = super::check_codex_hook_trust(config).await;
    let trust_warn = matches!(
        codex_trust,
        Some(CheckResult::Warn(_) | CheckResult::Fail(_))
    );
    let now = OffsetDateTime::now_utc();
    let rows = classify(&panes, &agents, &discovered, &hooks, trust_warn, now);
    let orphans = orphan_records(&panes, &agents);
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
        self_test_run().await?;
    } else {
        println!(
            "└  `tend doctor --observe --self-test` makes a stand-in agent wait in a private tend (own \
             tendd and tmux server) and checks hook → tendd → `tend go`"
        );
    }
    Ok(())
}

// ------------------------------------------------------------- self-test --

/// A private tend for the self-test: its own tendd, socket, config, data
/// and tmux server, from the same `tend-sandbox.sh` the live tour uses, so
/// nothing reaches the daemon, registry or terminals you use. `down` runs on
/// drop and verifies everything is gone.
struct SelfTestSandbox {
    script: std::path::PathBuf,
    name: String,
    tmux: std::path::PathBuf,
    exe: std::path::PathBuf,
    tendd: std::path::PathBuf,
    env: std::collections::BTreeMap<String, String>,
}

impl SelfTestSandbox {
    fn create() -> Result<Self> {
        let tmux = which::which("tmux").context("the self-test needs tmux on PATH")?;
        let exe = std::env::current_exe().context("locating tend")?;
        let tendd = crate::onboarding::live::tendd_beside(&exe)
            .context("the self-test needs tendd beside tend or on PATH")?;
        let name = format!("tend-selftest-{}", std::process::id());
        let script = std::env::temp_dir().join(format!("{name}.sh"));
        std::fs::write(&script, crate::onboarding::live::SANDBOX_SCRIPT)
            .context("staging the sandbox script")?;
        let mut sandbox = Self {
            script,
            name,
            tmux,
            exe,
            tendd,
            env: std::collections::BTreeMap::new(),
        };
        sandbox.script(&["up", "--tmux-config", "/dev/null", "--allow-inside-tmux"])?;
        sandbox.script(&["daemon"])?;
        let raw = sandbox.script(&["env"])?;
        for line in raw.lines() {
            let Some((key, value)) = line
                .strip_prefix("export ")
                .and_then(|rest| rest.split_once('='))
            else {
                continue;
            };
            let value = value
                .split(":\"$PATH\"")
                .next()
                .unwrap_or_default()
                .trim_matches('\'');
            sandbox.env.insert(key.to_string(), value.to_string());
        }
        if let Some(prefix) = sandbox.env.get_mut("PATH") {
            let path = std::env::var("PATH").unwrap_or_default();
            *prefix = format!("{prefix}:{path}");
        }
        if !sandbox.env.contains_key("TEND_SOCKET") || !sandbox.env.contains_key("TEND_TMUX_SOCKET")
        {
            bail!("the sandbox did not report its environment");
        }
        Ok(sandbox)
    }

    fn script(&self, args: &[&str]) -> Result<String> {
        let out = std::process::Command::new("bash")
            .arg(&self.script)
            .arg(args[0])
            .args(["--name", &self.name])
            .arg("--tmux")
            .arg(&self.tmux)
            .arg("--tend")
            .arg(&self.exe)
            .arg("--tendd")
            .arg(&self.tendd)
            .args(&args[1..])
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .context("running the sandbox script")?;
        if !out.status.success() {
            bail!(
                "sandbox {} failed: {}",
                args[0],
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn socket(&self) -> std::path::PathBuf {
        self.env["TEND_SOCKET"].clone().into()
    }

    fn tmux(&self, args: &[&str]) -> Result<String> {
        let out = std::process::Command::new(&self.tmux)
            .args(["-u", "-f", "/dev/null", "-S", &self.env["TEND_TMUX_SOCKET"]])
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

    /// `tend`, run as if from `pane` of the sandbox server.
    fn tend(&self, pane: &Pane, args: &[&str], stdin: Option<&str>) -> Result<String> {
        use std::io::Write as _;
        let mut command = std::process::Command::new(&self.exe);
        command.args(args).envs(&self.env);
        command
            .env("TMUX", &pane.tmux_env)
            .env("TMUX_PANE", &pane.id)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().context("running tend")?;
        let mut input = child.stdin.take().context("tend stdin")?;
        if let Some(stdin) = stdin {
            input.write_all(stdin.as_bytes())?;
        }
        drop(input);
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!(
                "`tend {}` failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

impl Drop for SelfTestSandbox {
    fn drop(&mut self) {
        if let Err(error) = self.script(&["down"]) {
            eprintln!("tend: self-test cleanup: {error}");
        }
        let _ = std::fs::remove_file(&self.script);
    }
}

struct Pane {
    id: String,
    /// `$TMUX` as tmux sets it inside this pane.
    tmux_env: String,
}

fn scratch_panes(sandbox: &SelfTestSandbox) -> Result<(Pane, Pane)> {
    sandbox.tmux(&[
        "new-session",
        "-d",
        "-s",
        "self-test",
        "-x",
        "120",
        "-y",
        "30",
        "exec cat",
    ])?;
    sandbox.tmux(&["split-window", "-t", "self-test", "exec cat"])?;
    let listing = sandbox.tmux(&[
        "list-panes",
        "-t",
        "self-test",
        "-F",
        "#{pane_id}|#{socket_path},#{pid},#{session_id}",
    ])?;
    let mut panes = listing.lines().filter_map(|line| {
        let (id, env) = line.split_once('|')?;
        Some(Pane {
            id: id.to_string(),
            tmux_env: env.replacen(",$", ",", 1),
        })
    });
    let (Some(here), Some(waiting)) = (panes.next(), panes.next()) else {
        bail!("the scratch session did not get two panes: {listing}");
    };
    Ok((here, waiting))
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

/// Prints one step; returns whether it passed.
fn step(ok: bool, text: &str) -> bool {
    let level = if ok { Level::Ok } else { Level::Fail };
    println!("  {} {text}", mark(level, &paint));
    ok
}

/// The self-test. An error, or any failed step, fails the command.
async fn self_test_run() -> Result<()> {
    println!("Self-test: a stand-in agent waits in a private tend (its own tendd and tmux server)");
    let sandbox = SelfTestSandbox::create()?;
    let (here, waiting) = scratch_panes(&sandbox)?;
    sandbox.tmux(&["select-pane", "-t", &here.id])?;
    let id = "tend-self-test";
    let hook = |event: &str, body: serde_json::Value| {
        sandbox.tend(
            &waiting,
            &["hook", "claude", "--event", event],
            Some(&body.to_string()),
        )
    };
    hook("session_start", serde_json::json!({ "session_id": id }))?;
    hook(
        "notification",
        serde_json::json!({
            "session_id": id,
            "notification_type": "elicitation_dialog",
            "message": "Tend self-test: waiting for you",
        }),
    )?;
    let client = Client::new(sandbox.socket());
    let mut passed = step(
        wait_for(&client, id, |agent| agent.state == AgentState::WaitingInput)
            .await
            .is_some(),
        "hook → tendd: the stand-in agent shows as waiting on you",
    );
    if passed {
        // The real route: `tend go` from the other pane, then ask tmux which
        // pane is active.
        let went = sandbox.tend(&here, &["go"], None);
        let active = sandbox.tmux(&["display", "-p", "-t", "self-test", "#{pane_id}"])?;
        passed &= step(
            went.is_ok() && active == waiting.id,
            &match went {
                Ok(_) if active == waiting.id => {
                    format!("`tend go` focused the waiting pane ({})", waiting.id)
                }
                Ok(_) => format!(
                    "`tend go` left {active} active; the waiting pane is {}",
                    waiting.id
                ),
                Err(error) => format!("`tend go` failed: {error}"),
            },
        );
    }
    drop(client);
    drop(sandbox);
    if !passed {
        bail!("the self-test failed (see ✗ above)");
    }
    println!("└  self-test passed; its tendd and tmux server are gone");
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
            ((None, "%2".to_string()), AgentKind::Codex),
            ((None, "%3".to_string()), AgentKind::ClaudeCode),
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
    fn the_same_pane_id_on_two_servers_is_two_panes() {
        let now = OffsetDateTime::now_utc();
        let on = |socket: &str, command: &str| {
            let mut pane = pane("%5", socket);
            pane.socket = Some(format!("/tmp/tmux-501/{socket}"));
            pane.current_command = command.into();
            pane
        };
        let panes = vec![on("one", "claude"), on("two", "codex")];
        let mut claude = crate::tests::agent("c", Some("%5"), AgentState::Working, "go");
        claude.tmux_socket = Some("/tmp/tmux-501/one".into());
        claude.last_event_at = Some(now);
        let discovered = HashMap::from([
            (
                (panes[0].socket.clone(), "%5".to_string()),
                AgentKind::ClaudeCode,
            ),
            (
                (panes[1].socket.clone(), "%5".to_string()),
                AgentKind::Codex,
            ),
        ]);
        let rows = classify(
            &panes,
            &[claude.clone()],
            &discovered,
            &hooks(true),
            false,
            now,
        );
        assert!(matches!(rows[0].observation, Observation::Observed { .. }));
        assert_eq!(rows[0].kind, Some(AgentKind::ClaudeCode));
        assert!(
            matches!(rows[1].observation, Observation::Unobserved { .. }),
            "server two's %5 runs codex, which has no record: {:?}",
            rows[1].observation
        );
        assert_eq!(rows[1].kind, Some(AgentKind::Codex));

        // A record that names no server cannot pick between them.
        claude.tmux_socket = None;
        let rows = classify(&panes, &[claude], &discovered, &hooks(true), false, now);
        for row in &rows {
            match &row.observation {
                Observation::Uncertain { why } => assert!(why.contains("ambiguous"), "{why}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn another_provider_in_the_same_pane_is_not_the_recorded_one() {
        let now = OffsetDateTime::now_utc();
        let mut pane = pane("%7", "swap");
        pane.socket = Some("/tmp/tmux-501/default".into());
        pane.current_command = "codex".into();
        let mut claude = crate::tests::agent("c", Some("%7"), AgentState::Idle, "go");
        claude.tmux_socket = pane.socket.clone();
        claude.last_event_at = Some(now - time::Duration::hours(1));
        let discovered = HashMap::from([(identity(&pane), AgentKind::Codex)]);
        let rows = classify(&[pane], &[claude], &discovered, &hooks(true), false, now);
        assert_eq!(rows[0].kind, Some(AgentKind::Codex));
        match &rows[0].observation {
            Observation::Uncertain { why } => {
                assert!(why.contains("now runs codex"), "{why}");
            }
            other => panic!("not observed as claude: {other:?}"),
        }
    }

    #[test]
    fn a_record_on_a_pane_back_at_its_shell_is_stale() {
        let now = OffsetDateTime::now_utc();
        let mut shell = pane("%6", "old");
        shell.current_command = "-zsh".into();
        let mut gone = crate::tests::agent("g", Some("%6"), AgentState::Idle, "go");
        gone.last_event_at = Some(now - time::Duration::days(2));
        let rows = classify(&[shell], &[gone], &HashMap::new(), &hooks(true), false, now);
        match &rows[0].observation {
            Observation::Uncertain { why } => assert!(why.contains("stale record"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn codex_trust_is_named_as_the_reason() {
        let why = no_event_why(AgentKind::Codex, &hooks(true), true);
        assert!(why.contains("trusted"), "{why}");
        let why = no_event_why(AgentKind::Unknown, &hooks(true), false);
        assert!(why.contains("from the screen"), "{why}");
        let mut with_opencode = hooks(true);
        with_opencode.push(ProviderHook {
            kind: AgentKind::Opencode,
            label: "opencode",
            hook: CheckResult::Fail("no tend plugin".into()),
        });
        let why = no_event_why(AgentKind::Opencode, &with_opencode, false);
        assert!(
            why.contains("tend init --component opencode-hooks"),
            "{why}"
        );
    }
}
