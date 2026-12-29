//! `tend new "prompt"`: start a task with one agent (Task contract in
//! docs/proposals/APPROACHABLE.md). Every step is `tend_work::task_start`'s.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use tend::config::Config;
use tend::ipc::Client;
use tend::task_control;
use tend::work::{CheckoutMode, WorkCheckout, WorkIdentity};
use tend_work::agent_launch::AgentProgram;
use tend_work::task_start::{self, CheckoutChoice, TaskStartRequest};

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags
pub struct Args {
    /// What the agent should do.
    #[arg(value_name = "PROMPT")]
    prompt: String,
    /// Agent to start. Defaults to the configured agent or the only
    /// installed one.
    #[arg(long, value_enum)]
    agent: Option<AgentProgram>,
    /// Project folder. Defaults to the current directory.
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Run in a new worktree (branch `task/<id>`) from this checkout's HEAD,
    /// instead of in this checkout. Uncommitted edits stay behind. The
    /// default on a clean checkout of the default branch.
    #[arg(long)]
    worktree: bool,
    /// Run in this checkout, even on the default branch.
    #[arg(long, conflicts_with = "worktree")]
    here: bool,
    /// Start in this checkout even though another task is working in it.
    #[arg(long, conflicts_with = "worktree")]
    shared_checkout: bool,
    /// Start the agent without its permission prompts.
    #[arg(long)]
    yes: bool,
    /// Reuse a task id minted earlier; a retry returns the same task.
    #[arg(long, value_name = "ID", hide = true)]
    work_id: Option<String>,
    /// Refuse when the checkout's HEAD is no longer this commit.
    #[arg(long, value_name = "SHA", hide = true)]
    expect_head: Option<String>,
    /// Show what would happen; start nothing.
    #[arg(long)]
    dry_run: bool,
    /// Print the preview, the result or the failure as JSON.
    #[arg(long)]
    json: bool,
}

impl Args {
    pub(crate) fn first_task(prompt: String, cwd: PathBuf, agent: AgentProgram) -> Self {
        Self {
            prompt,
            agent: Some(agent),
            cwd: Some(cwd),
            worktree: false,
            here: false,
            shared_checkout: false,
            yes: false,
            work_id: None,
            expect_head: None,
            dry_run: false,
            json: false,
        }
    }
}

#[derive(serde::Deserialize)]
struct TaskReceipt {
    identity: WorkIdentity,
    checkout: WorkCheckout,
    pane: Option<String>,
    needs_you: bool,
    reused: bool,
}

pub(super) async fn run(
    args: Args,
    client: &Client,
    config: &Config,
    socket: &std::path::Path,
    config_path: Option<PathBuf>,
) -> Result<()> {
    if !args.dry_run {
        if !ensure_hooks(&args, config, socket, config_path.clone()).await? {
            return Ok(());
        }
        // A first `tend new` starts Tend's daemon as `tend` does, rather
        // than failing with "daemon not reachable".
        if !crate::daemon::socket_responding(socket) {
            crate::daemon::run(
                crate::daemon::Action::Start { quiet: true },
                client,
                socket,
                config_path.as_deref(),
            )
            .await?;
        }
    }
    let selected = args.cwd.clone().map_or_else(std::env::current_dir, Ok)?;
    let checkout = checkout_choice(&args, &selected);
    let request = TaskStartRequest {
        prompt: args.prompt,
        selected,
        agent: args.agent,
        checkout,
        shared_checkout: args.shared_checkout,
        bypass_permissions: args.yes,
        work_id: args.work_id,
        expect_head: args.expect_head,
    };
    if args.dry_run {
        let preview = task_start::preview(&request, client, config).await?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&preview)?);
        } else {
            print_preview(&preview);
        }
        return Ok(());
    }
    let task = if needs_daemon(client).await? {
        start_via_daemon(request, client, args.json).await?
    } else {
        match task_start::start(request, client, config).await {
            Ok(task) => serde_json::to_value(task)?,
            Err(failure) => return print_failure(*failure, args.json),
        }
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&task)?);
    } else {
        let task: TaskReceipt = serde_json::from_value(task)?;
        let place = match task.checkout.mode {
            CheckoutMode::Worktree => format!("worktree {}", task.checkout.path),
            CheckoutMode::Checkout => task.checkout.path,
        };
        let pane = task.pane.as_deref().unwrap_or("?");
        let verb = if task.reused {
            "Already running"
        } else {
            "Started"
        };
        // The full name: `tend work pr` and `tend work cleanup` take it.
        println!(
            "{verb} task {} in {place} (pane {pane})",
            task.identity.key()
        );
        if task.needs_you {
            println!("The agent is waiting for you in pane {pane}.");
            if task.pane.is_some() {
                crate::start::go_to_waiting_pane(pane);
            }
        }
    }
    Ok(())
}

/// The checkout the person asked for. Without a choice, a person at a
/// terminal on a clean default branch gets a worktree, so the agent's edits
/// land on a branch of their own ([`task_start::default_checkout`]). A
/// program (`--json`) or a retry of a minted task states its own choice:
/// no flag means this checkout, as it always did.
fn checkout_choice(args: &Args, selected: &std::path::Path) -> CheckoutChoice {
    if args.worktree {
        return CheckoutChoice::Worktree;
    }
    if args.here || args.shared_checkout || args.json || args.work_id.is_some() {
        return CheckoutChoice::Here;
    }
    match task_start::default_checkout(selected) {
        Ok(task_start::DefaultCheckout::Worktree { base }) => {
            eprintln!(
                "tend: {base} is the default branch, so the task runs in a separate worktree on a branch of its own. \
                 Pass --here to run in this checkout."
            );
            CheckoutChoice::Worktree
        }
        Ok(task_start::DefaultCheckout::Here { why }) => {
            if let Some(why) = why {
                eprintln!("tend: {why}");
            }
            CheckoutChoice::Here
        }
        Err(_) => CheckoutChoice::Here,
    }
}

/// The agent's hooks are how its questions and its result reach Your turn.
/// Without them, and when the agent cannot take them for one session, set
/// them up first as `tend` does (preview, confirm);
/// declining cancels the start. A script is told, and starts anyway.
async fn ensure_hooks(
    args: &Args,
    config: &Config,
    socket: &std::path::Path,
    config_path: Option<PathBuf>,
) -> Result<bool> {
    let Ok(program) = task_start::resolve_agent(args.agent, config) else {
        return Ok(true);
    };
    let component = crate::start::hook_component(program);
    if !crate::init::would_change(component, socket) {
        return Ok(true);
    }
    // Claude takes the hooks for this session alone (`carries_hooks`):
    // nothing of the person's is edited, so there is nothing to ask.
    if crate::agent_launch::carries_hooks(program, &config.launch_options(program.label(), None)) {
        if !args.json {
            eprintln!(
                "tend: your {} settings stay as they are; this task reports to Tend by itself. \
                 For the ones you start yourself: `tend init`.",
                program.label()
            );
        }
        return Ok(true);
    }
    if args.json || !crate::start::interactive() {
        eprintln!(
            "tend: {} hooks are not set up, so Tend will not see this agent's questions or result. \
             Set them up with `tend init --component {component}`.",
            program.label()
        );
        return Ok(true);
    }
    crate::start::configure_agent(program, socket, config_path).await
}

async fn needs_daemon(client: &Client) -> Result<bool> {
    if task_control::is_task_start_child() {
        return Ok(false);
    }
    let hello = client.hello(Duration::from_secs(3)).await?;
    if !hello
        .capabilities
        .iter()
        .any(|cap| cap == task_control::CHECKOUT_DECLARER_CAPABILITY)
    {
        return Ok(false);
    }
    Ok(client.task_start_needs_daemon().await?)
}

async fn start_via_daemon(
    request: TaskStartRequest,
    client: &Client,
    json: bool,
) -> Result<serde_json::Value> {
    // The task-control request mirrors the local start request on the wire.
    let mut request: task_control::TaskStartRequest =
        serde_json::from_value(serde_json::to_value(request)?)?;
    let work = request
        .work_id
        .get_or_insert_with(|| task_start::mint_id(&request.prompt));
    let work = work.clone();
    match client.task_start(&request).await {
        Ok(Ok(task)) => Ok(task),
        Ok(Err(failure)) => print_failure(failure, json),
        Err(error) => print_failure(
            task_control::TaskStartFailure::message(format!(
                "{error}; task {work} may have started. Retry with --work-id {work} to resume it."
            )),
            json,
        ),
    }
}

fn print_failure<T>(
    failure: impl std::error::Error + serde::Serialize + Send + Sync + 'static,
    json: bool,
) -> Result<T> {
    if json {
        println!("{}", serde_json::json!({ "error": failure }));
    }
    Err(anyhow::Error::new(failure))
}

fn print_preview(preview: &task_start::TaskPreview) {
    println!("Folder: {}", preview.selected.display());
    match (&preview.branch, &preview.head_commit) {
        (Some(branch), _) => println!(
            "Branch: {branch}{}",
            if preview.dirty {
                " (uncommitted changes)"
            } else {
                ""
            }
        ),
        (None, Some(head)) => println!("Detached at {}", &head[..head.len().min(12)]),
        (None, None) => println!("Not a Git checkout"),
    }
    for task in &preview.busy_with {
        println!(
            "Busy: {} is working here",
            task.title.as_deref().unwrap_or(&task.work_id)
        );
    }
    if let Some(tree) = &preview.worktree {
        println!(
            "Worktree option: {} on {} from {}{}",
            tree.path.display(),
            tree.branch,
            tree.base,
            if preview.recommend_worktree {
                " (recommended)"
            } else {
                ""
            }
        );
    }
    if let Some(blocked) = &preview.blocked {
        println!("Cannot start here: {}", blocked.message);
    }
    match preview.agent {
        Some(agent) => println!("Agent: {}", agent.label()),
        None => println!("Agent: choose one with --agent"),
    }
    if !preview.first_run.is_empty() {
        println!("What you'll see next (the first start in a folder; Tend never answers these):");
        for step in preview.first_run {
            println!("  {}: {}", step.dialog, step.answer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_start_uses_the_selected_agent_and_checkout_with_permission_prompts() {
        let project = PathBuf::from("project");
        let args = Args::first_task(
            "Check the build".into(),
            project.clone(),
            AgentProgram::Codex,
        );
        assert_eq!(args.prompt, "Check the build");
        assert_eq!(args.cwd, Some(project));
        assert_eq!(args.agent, Some(AgentProgram::Codex));
        assert!(!args.worktree && !args.shared_checkout && !args.yes);
    }

    #[test]
    fn a_stated_checkout_is_kept_and_programs_never_get_the_default() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            args: Args,
        }
        let parse = |argv: &[&str]| Cli::try_parse_from(argv).map(|cli| cli.args);
        assert!(parse(&["tend", "--here", "--worktree", "p"]).is_err());
        let anywhere = std::path::Path::new("/nonexistent");
        for (argv, choice) in [
            (&["tend", "--worktree", "p"][..], CheckoutChoice::Worktree),
            (&["tend", "--here", "p"][..], CheckoutChoice::Here),
            (
                &["tend", "--shared-checkout", "p"][..],
                CheckoutChoice::Here,
            ),
            (&["tend", "--json", "p"][..], CheckoutChoice::Here),
            (
                &["tend", "--work-id", "TASK-1", "p"][..],
                CheckoutChoice::Here,
            ),
            // An unreadable folder: this checkout, and the start says why.
            (&["tend", "p"][..], CheckoutChoice::Here),
        ] {
            assert_eq!(
                checkout_choice(&parse(argv).unwrap(), anywhere),
                choice,
                "{argv:?}"
            );
        }
    }
}
