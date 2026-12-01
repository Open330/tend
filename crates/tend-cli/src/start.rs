//! A single interactive entry point; explicit commands remain scriptable.

use anyhow::{Context, Result};
use std::io::IsTerminal;
use std::path::PathBuf;
use tend::{ipc::Client, Config};

use crate::agent_launch::{AgentProgram, LaunchHost, Placement, StartArgs};

pub(crate) fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

pub(crate) fn print_help() {
    println!("Tend — see your coding agents and go to the one waiting for you.\n\nRun `tend` in a terminal to get started.\n  tend status --json          inspect running agents\n  tend watch                 open the live view\n  tend doctor --observe      check that Tend sees your agents\n  tend onboard --quick        try the three-step demo\n  tend onboard --quick --print  read the demo guide\n  tend --help                list all commands");
}

pub(crate) async fn run(
    client: &Client,
    cfg: Config,
    socket: PathBuf,
    config_path: Option<PathBuf>,
) -> Result<()> {
    // Existing users go directly to their agents. Do not turn an endpoint
    // failure into an empty fleet or offer to spawn duplicate workers.
    if crate::daemon::socket_responding(&socket) {
        let agents = client.snapshot().await.context("finding running agents")?;
        if !agents.is_empty() {
            return crate::cmd_watch(client, cfg, config_path, crate::WatchInvocation::default())
                .await;
        }
    }

    let cwd = std::env::current_dir().context("finding the current project")?;
    let choice = choose(&cwd)?;
    if choice == "exit" {
        return Ok(());
    }
    if choice == "observe" {
        return crate::doctor::run_observe(&socket, config_path.as_deref(), false, false).await;
    }
    if choice == "demo" {
        return crate::onboarding::run(crate::onboarding::Args {
            quick: true,
            ..Default::default()
        });
    }
    if choice == "watch" {
        crate::daemon::run(
            crate::daemon::Action::Start { quiet: true },
            client,
            &socket,
            config_path.as_deref(),
        )
        .await?;
    } else {
        anyhow::ensure!(
            which::which("tmux").is_ok(),
            "Starting an agent in this terminal needs tmux. Install tmux, then run `tend` again."
        );
        let program = AgentProgram::parse(choice).map_err(anyhow::Error::msg)?;
        if !configure_agent(program, &socket, config_path.clone()).await? {
            return Ok(());
        }
        crate::daemon::run(
            crate::daemon::Action::Start { quiet: true },
            client,
            &socket,
            config_path.as_deref(),
        )
        .await?;
        let launched = crate::agent_launch::run(
            StartArgs {
                // The agent asks before it acts, as it does on its own: the
                // person never consented to running it without prompts here.
                provider_permissions: true,
                purpose: tend::collaboration::LaunchPurpose::Primary,
                agent: program,
                host: LaunchHost::Tmux,
                placement: if std::env::var_os("TMUX").is_some() {
                    Placement::Pane
                } else {
                    Placement::Session
                },
                cwd: Some(cwd),
                target: None,
                prompt: None,
                name: None,
                workspace: None,
                work: None,
                role: None,
                task: None,
                alias: None,
                options: Vec::new(),
                direction: None,
                json: false,
            },
            client,
            &socket,
            &cfg,
        )
        .await;
        if let Err(error) = launched {
            // A first-run or trust dialog kept the pane: take the person to
            // it rather than leaving them at a shell with a pane id.
            let Some(pane) = crate::agent_launch::not_started_in(&error)
                .and_then(|not_started| not_started.pane.clone())
            else {
                return Err(error);
            };
            eprintln!("{error:#}");
            go_to_waiting_pane(&pane);
            return Ok(());
        }
    }
    crate::cmd_watch(client, cfg, config_path, crate::WatchInvocation::default()).await
}

/// The `tend init` component that lets Tend see `program`.
pub(crate) fn hook_component(program: AgentProgram) -> &'static str {
    match program {
        AgentProgram::Claude => "claude-hooks",
        AgentProgram::Codex => "codex-hooks",
        AgentProgram::Antigravity => "agy-hooks",
        AgentProgram::Opencode => "opencode-hooks",
    }
}

pub(crate) async fn configure_agent(
    program: AgentProgram,
    socket: &std::path::Path,
    config_path: Option<PathBuf>,
) -> Result<bool> {
    // Reuse the installer's preview, backups, and confirmation. MCP and
    // collaboration are not prerequisites for this first agent.
    crate::init::run_for_start(
        crate::init::Args {
            component: vec!["tmux-popup".into(), hook_component(program).into()],
            start_daemon: true,
            ..Default::default()
        },
        socket.to_path_buf(),
        config_path,
    )
    .await
}

fn choose(cwd: &std::path::Path) -> Result<&'static str> {
    let language = crate::onboarding::Language::Auto.resolve();
    let text = |en, ko| crate::onboarding::tr(language, en, ko);
    cliclack::intro("Tend")?;
    let mut choices = cliclack::select(format!(
        "{}: {}",
        text("Project", "프로젝트"),
        cwd.display()
    ));
    let programs = [
        AgentProgram::Codex,
        AgentProgram::Claude,
        AgentProgram::Antigravity,
        AgentProgram::Opencode,
    ];
    for program in programs {
        if which::which(program.label()).is_ok() {
            choices = choices.item(
                program.label(),
                format!(
                    "{} {}",
                    program.label(),
                    text("— start here", "— 여기서 시작")
                ),
                text(
                    "Use the current folder; no task or role required",
                    "현재 폴더에서 시작합니다. 작업명·역할 입력은 필요 없습니다.",
                ),
            );
        }
    }
    choices = choices.item(
        "watch",
        text("View existing terminals", "기존 터미널 보기"),
        text(
            "Find agents already running in your multiplexer",
            "이미 실행 중인 에이전트를 찾습니다.",
        ),
    );
    choices = choices.item(
        "observe",
        text(
            "Check what Tend can see (tend doctor --observe)",
            "Tend가 무엇을 보는지 확인 (tend doctor --observe)",
        ),
        text(
            "Hooks per provider and every terminal pane; changes nothing",
            "제공자별 훅과 모든 터미널 창을 확인합니다. 아무것도 바꾸지 않습니다.",
        ),
    );
    // The isolated tour cannot nest inside a real tmux client.
    if std::env::var_os("TMUX").is_none() && which::which("tmux").is_ok() {
        choices = choices.item(
            "demo",
            text("Try the three-step demo", "3단계 데모 체험"),
            text(
                "Practice agents; no API calls or account required",
                "연습용 에이전트입니다. API 호출·계정이 필요 없습니다.",
            ),
        );
    }
    choices = choices.item("exit", text("Exit", "종료"), "");
    let choice = choices.interact()?;
    cliclack::outro(text("Ready", "선택 완료"))?;
    Ok(choice)
}

/// Take an interactive terminal to the agent waiting in `pane`, or say how
/// to get there.
pub(crate) fn go_to_waiting_pane(pane: &str) {
    if interactive() {
        println!(
            "Opening it now. When you are done, detach with Ctrl-b d (tmux's prefix, then d)."
        );
        crate::navigation::jump_to_pane(pane);
    } else {
        println!("Go there with: {}", route_to_pane(pane));
    }
}

/// The command that reaches `pane` from this terminal: tmux's own for a
/// tmux pane (`%N`), otherwise `tend watch`, which jumps on every backend.
pub(crate) fn route_to_pane(pane: &str) -> String {
    route_for(pane, std::env::var_os("TMUX").is_some())
}

fn route_for(pane: &str, inside_tmux: bool) -> String {
    let tmux_pane = pane
        .strip_prefix('%')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    match (tmux_pane, inside_tmux) {
        (true, true) => format!("tmux switch-client -t {pane}"),
        (true, false) => format!("tmux attach -t {pane}"),
        (false, _) => format!("tend watch (select {pane}, then Enter)"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_route_names_the_backend_that_reaches_the_pane() {
        assert_eq!(super::route_for("%3", false), "tmux attach -t %3");
        assert_eq!(super::route_for("%3", true), "tmux switch-client -t %3");
        assert!(super::route_for("rmux:%3", false).starts_with("tend watch"));
        assert!(super::route_for("herdr:w1:p2", false).starts_with("tend watch"));
    }
}
