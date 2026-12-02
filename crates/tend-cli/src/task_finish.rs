//! `tend work pr` and `tend work cleanup`: what a person does with a task
//! after accepting its result. Every step is `tend_work::task_finish`'s.

use std::fmt::Write as _;

use anyhow::{bail, Result};
use tend::ipc::Client;
use tend::work::WorkIdentity;
use tend_work::task_finish;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The task, as `workspace/work` (`tend work list` shows them).
    #[arg(value_name = "WORKSPACE/WORK")]
    task: String,
    /// Show what would happen and the token to pass back; change nothing.
    #[arg(long)]
    dry_run: bool,
    /// The preview's token: refused when the plan changed since.
    #[arg(long, value_name = "TOKEN", required_unless_present = "dry_run")]
    expect: Option<String>,
    /// `pr` only: commit the task's uncommitted changes the preview listed
    /// ("Commit them as <title>"), with the preview's commit token.
    #[arg(long, conflicts_with = "dry_run", requires = "expect")]
    commit: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

fn identity(task: &str) -> Result<WorkIdentity> {
    let Some((workspace, work)) = task.split_once('/') else {
        bail!("name the task as workspace/work, for example app/TASK-1A2B");
    };
    let identity = WorkIdentity::new(workspace.trim(), work.trim());
    tend::work::validate_identity(&identity).map_err(anyhow::Error::msg)?;
    Ok(identity)
}

fn print<T: serde::Serialize>(
    value: &T,
    json: bool,
    text: impl FnOnce(&T) -> String,
) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string(value)?);
    } else {
        print!("{}", text(value));
    }
    Ok(())
}

pub(super) async fn run_pr(args: Args, client: &Client) -> Result<()> {
    let identity = identity(&args.task)?;
    if args.dry_run {
        let preview = task_finish::pr_preview(client, &identity).await?;
        return print(&preview, args.json, |preview| {
            let mut out = String::new();
            match (&preview.existing_url, &preview.reason) {
                (_, Some(reason)) => {
                    let _ = writeln!(out, "Create PR is not available: {reason}");
                }
                (Some(url), None) => {
                    let _ = writeln!(out, "A PR is already open: {url}");
                }
                (None, None) => {
                    let _ = writeln!(
                        out,
                        "Pushes {} to {} ({}) and opens a PR on {} into {}: {} commit(s).",
                        preview.branch.as_deref().unwrap_or("?"),
                        preview.remote.as_deref().unwrap_or("?"),
                        preview.remote_url.as_deref().unwrap_or("?"),
                        preview.repo.as_deref().unwrap_or("?"),
                        preview.base.as_deref().unwrap_or("?"),
                        preview.commits
                    );
                }
            }
            if preview.uncommitted {
                out.push_str("Uncommitted changes are not in the PR.\n");
            }
            if preview.enabled {
                let _ = writeln!(out, "Run again with --expect {} to do it.", preview.token);
            }
            if let Some(offer) = &preview.commit {
                commit_lines(&mut out, offer);
            }
            out
        });
    }
    let token = args.expect.unwrap_or_default();
    if args.commit {
        let done = task_finish::pr_commit(client, &identity, &token).await?;
        return print(&done, args.json, |done| {
            format!(
                "Committed {} file(s) on {} as {}. Preview Create PR again: tend work pr {} --dry-run\n",
                done.files,
                done.branch,
                &done.commit[..done.commit.len().min(12)],
                args.task
            )
        });
    }
    let created = match task_finish::pr_create(client, &identity, &token).await {
        Ok(created) => created,
        Err(error) => {
            if args.json {
                if let Some(partial) = error.downcast_ref::<task_finish::PrAfterPush>() {
                    println!(
                        "{}",
                        serde_json::json!({"error": partial.to_string(), "receipt": {"state": "partial"}})
                    );
                }
            }
            return Err(error);
        }
    };
    print(&created, args.json, |created| {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{} {}",
            if created.created {
                "Opened"
            } else {
                "Already open:"
            },
            created.url
        );
        if let Some(warning) = &created.link_warning {
            let _ = writeln!(out, "(not linked on the task: {warning})");
        }
        out
    })
}

/// "Commit them as <title>": what would be committed and what stays.
fn commit_lines(out: &mut String, offer: &task_finish::CommitOffer) {
    if !offer.plan.files.is_empty() {
        let _ = writeln!(out, "Commit them as \"{}\":", offer.plan.message);
        for file in &offer.plan.files {
            let _ = writeln!(out, "  {} {}", file.change, file.path);
        }
    }
    for left in &offer.plan.left_out {
        let _ = writeln!(out, "Not committed: {} ({})", left.path, left.reason);
    }
    if !offer.token.is_empty() {
        let _ = writeln!(
            out,
            "Run again with --commit --expect {} to commit them.",
            offer.token
        );
    }
}

pub(super) async fn run_cleanup(args: Args, client: &Client) -> Result<()> {
    if args.commit {
        bail!("--commit is for `tend work pr`");
    }
    let identity = identity(&args.task)?;
    if args.dry_run {
        let preview = task_finish::cleanup_preview(client, &identity).await?;
        return print(&preview, args.json, |preview| {
            let mut out = String::new();
            if let Some(reason) = &preview.reason {
                let _ = writeln!(out, "Clean up is not available: {reason}");
                return out;
            }
            for pane in &preview.close {
                let _ = writeln!(
                    out,
                    "Closes {} ({}), which tend started.",
                    pane.pane, pane.agent
                );
            }
            for pane in &preview.keep_panes {
                let _ = writeln!(out, "Keeps {pane}: tend did not start it.");
            }
            match &preview.worktree {
                Some(tree) if tree.remove => {
                    let _ = writeln!(
                        out,
                        "Removes the worktree {}; branch {} and its commits stay.",
                        tree.path.display(),
                        tree.branch.as_deref().unwrap_or("?")
                    );
                }
                Some(tree) => {
                    let _ = writeln!(
                        out,
                        "Keeps the worktree {}: {}",
                        tree.path.display(),
                        tree.reason.as_deref().unwrap_or("")
                    );
                }
                None => {}
            }
            if preview.nothing {
                out.push_str("Nothing to clean up.\n");
            } else {
                let _ = writeln!(out, "Run again with --expect {} to do it.", preview.token);
            }
            out
        });
    }
    let token = args.expect.unwrap_or_default();
    let done = task_finish::cleanup(client, &identity, &token).await?;
    print(&done, args.json, |done| {
        let mut out = String::new();
        for pane in &done.closed {
            let _ = writeln!(out, "Closed {pane}");
        }
        for (pane, why) in &done.skipped {
            let _ = writeln!(out, "Left {pane}: {why}");
        }
        if let Some(path) = &done.removed_worktree {
            let _ = writeln!(out, "Removed {}", path.display());
        }
        if let Some(why) = &done.worktree_kept {
            let _ = writeln!(out, "Kept the worktree: {why}");
        }
        if out.is_empty() {
            out.push_str("Nothing to clean up.\n");
        }
        out
    })
}
