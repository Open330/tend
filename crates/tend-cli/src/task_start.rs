//! `tend new "prompt"`: start a task with one agent (Task contract in
//! docs/proposals/APPROACHABLE.md). Every step is `tend_work::task_start`'s.

use std::path::PathBuf;

use anyhow::Result;
use tend::config::Config;
use tend::ipc::Client;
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
    /// instead of in this checkout. Uncommitted edits stay behind.
    #[arg(long)]
    worktree: bool,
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

pub(super) async fn run(args: Args, client: &Client, config: &Config) -> Result<()> {
    let request = TaskStartRequest {
        prompt: args.prompt,
        selected: args.cwd.map_or_else(std::env::current_dir, Ok)?,
        agent: args.agent,
        checkout: if args.worktree {
            CheckoutChoice::Worktree
        } else {
            CheckoutChoice::Here
        },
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
    match task_start::start(request, client, config).await {
        Ok(task) => {
            if args.json {
                println!("{}", serde_json::to_string_pretty(&task)?);
            } else {
                let place = match task.checkout.mode {
                    tend::work::CheckoutMode::Worktree => {
                        format!("worktree {}", task.checkout.path)
                    }
                    tend::work::CheckoutMode::Checkout => task.checkout.path.clone(),
                };
                let pane = task.pane.as_deref().unwrap_or("?");
                let verb = if task.reused {
                    "Already running"
                } else {
                    "Started"
                };
                println!(
                    "{verb} task {} in {place} (pane {pane})",
                    task.identity.work_id
                );
                if task.needs_you {
                    println!("The agent is waiting for you in pane {pane}.");
                }
            }
            Ok(())
        }
        Err(failure) => {
            if args.json {
                println!("{}", serde_json::json!({ "error": failure }));
            }
            Err(anyhow::Error::new(*failure))
        }
    }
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
}
