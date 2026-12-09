//! What a person does with a task after accepting its result (C2-C): open a
//! pull request from the task's own branch, and clean up what tend made for
//! it. Both are explicit: a preview first (`--dry-run`), then the action
//! with the preview's `token`, re-checked when it runs, so nothing happens
//! that the person did not see.
//!
//! - **Create PR** pushes the task's branch to the previewed remote and runs
//!   `gh pr create`. Only a task with a branch of its own: a worktree task,
//!   or a checkout task whose branch is not the branch it started from. In
//!   "Use this checkout" mode that branch can be the person's main.
//! - **Clean up** closes the agent panes tend launched for the task (the
//!   managed mark and the task binding, checked again per pane right before
//!   it closes) and removes the task's own worktree with `git worktree
//!   remove`, never forced: only a tree tend's receipt still marks, with no
//!   changes (tracked or untracked) and no other pane in it. Panes a person
//!   opened are never touched; the branch and its commits stay.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tend::ipc::Client;
use tend::work::{CheckoutMode, WorkCheckout, WorkIdentity, WorkRecord};

use crate::task_checkout as git;
use crate::task_commit::{self, CommitPlan};
use tend::review_evidence::filed::{self, AcceptedPatch};

/// What Create PR would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrPreview {
    pub workspace_id: String,
    pub work_id: String,
    /// Whether Create PR can run; otherwise `reason` says why not.
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The task's branch: what is pushed, the PR's head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The PR's base.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Where the push goes, credentials removed.
    pub remote_url: Option<String>,
    /// The push URL as configured: what is pushed to (never shown).
    #[serde(skip)]
    push_url: Option<String>,
    /// `[HOST/]OWNER/REPO`, as `gh --repo` takes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    /// Commits on `branch` since the task started.
    pub commits: u32,
    /// Changes not committed yet: they are not in the PR.
    pub uncommitted: bool,
    /// An open PR from `branch` already: Create PR returns it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_url: Option<String>,
    /// "Commit them as <title>": the task's uncommitted changes, when
    /// there are any to tell apart from the person's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitOffer>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete_patch_confirmed: bool,
    pub title: String,
    /// Pass back with the action; a different plan is refused.
    pub token: String,
    #[serde(skip)]
    fence: String,
}

/// The commit Create PR offers first, and the token that does it
/// (`tend work pr --commit --expect TOKEN`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitOffer {
    #[serde(flatten)]
    pub plan: CommitPlan,
    /// Empty when nothing listed is the task's to commit.
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitDone {
    pub commit: String,
    pub branch: String,
    pub files: usize,
    /// Committed, but Git's index was not refreshed: what to do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrCreated {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete_patch_confirmed: bool,
    pub url: String,
    /// False when the PR already existed and nothing was pushed.
    pub created: bool,
    /// Set when the PR could not be linked on the task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_warning: Option<String>,
}

/// The branch was pushed, but there is no confirmed pull request URL.
#[derive(Debug)]
pub struct PrAfterPush {
    branch: String,
    detail: String,
}

impl std::fmt::Display for PrAfterPush {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "Pushed {}, but GitHub did not confirm that the pull request opened: {}",
            self.branch, self.detail
        )
    }
}

impl std::error::Error for PrAfterPush {}

/// One agent pane tend launched for the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnedPane {
    pub pane: String,
    pub agent: String,
    /// The server and process behind `pane`, so a reused `%N` is not it.
    #[serde(skip)]
    incarnation: String,
}

impl OwnedPane {
    /// `<server socket>:<pane id>`, as [`crate::tmux_work::panes_on_every_server`] names it.
    fn server_key(&self) -> String {
        let socket = self.incarnation.split('\t').next().unwrap_or_default();
        format!("{socket}:{}", self.pane)
    }

    fn matches_agent(&self, agent: &tend::Agent) -> bool {
        let socket = self.incarnation.split('\t').next().unwrap_or_default();
        matches_agent_pane(agent, socket, &self.pane)
    }
}

fn matches_agent_pane(agent: &tend::Agent, socket: &str, pane: &str) -> bool {
    agent.pane.as_deref() == Some(pane)
        && agent.tmux_socket.as_deref().is_some_and(|endpoint| {
            endpoint == socket || endpoint == tend::tmux::socket_short_name(socket)
        })
}

/// The task's worktree and whether Clean up removes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanupWorktree {
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub remove: bool,
    /// Why it stays (`remove` false).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What Clean up would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanupPreview {
    pub workspace_id: String,
    pub work_id: String,
    /// Why Clean up is not offered: the task's newest result is not an
    /// accepted one that closed it (reopened, or a newer result). Then it
    /// closes and removes nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Agent panes tend launched for the task: closed.
    pub close: Vec<OwnedPane>,
    /// Other panes in the task's window (opened by a person): kept.
    pub keep_panes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<CleanupWorktree>,
    /// Nothing to close or remove.
    pub nothing: bool,
    pub token: String,
    /// What the token is fenced on ([`finish_fence`]).
    #[serde(skip)]
    fence: String,
    /// The id of the receipt that marks the worktree ("" without one).
    #[serde(skip)]
    receipt: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CleanupDone {
    pub closed: Vec<String>,
    /// Panes not closed, with why (gone, or no longer the task's own).
    pub skipped: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_worktree: Option<PathBuf>,
    /// Why the worktree stayed, when it was to be removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_kept: Option<String>,
}

async fn record(client: &Client, identity: &WorkIdentity) -> Result<WorkRecord> {
    client
        .work_record_show(identity)
        .await
        .with_context(|| format!("read task {}", identity.key()))?
        .record
        .with_context(|| format!("no task record for {}", identity.key()))
}

/// What Create PR would do for this task.
///
/// # Errors
/// The task record cannot be read.
pub async fn pr_preview(client: &Client, identity: &WorkIdentity) -> Result<PrPreview> {
    pr_preview_with(client, identity, &Tools::real()).await
}

async fn pr_preview_with(
    client: &Client,
    identity: &WorkIdentity,
    tools: &Tools,
) -> Result<PrPreview> {
    let (fence, blocked, record, accepted) = finish_fence(client, identity).await?;
    let checkout = record.plan.as_ref().and_then(|plan| plan.checkout.clone());
    let title = pr_title(&record);
    let mut preview = PrPreview {
        workspace_id: identity.workspace_id.clone(),
        work_id: identity.work_id.clone(),
        enabled: false,
        reason: None,
        path: None,
        branch: None,
        base: None,
        remote: None,
        remote_url: None,
        push_url: None,
        repo: None,
        head_commit: None,
        commits: 0,
        uncommitted: false,
        existing_url: None,
        commit: None,
        title,
        token: String::new(),
        incomplete_patch_confirmed: accepted.as_ref().is_some_and(|p| p.incomplete.is_some()),
        fence,
    };
    let result = match (blocked, checkout.as_ref()) {
        (Some(reason), _) => Err(reason.to_owned()),
        (None, None) => Err("This task has no checkout record; Create PR works on tasks started with Start a task or `tend new`.".into()),
        (None, Some(checkout)) => {
            let inspected = inspect_pr(checkout, tools, &mut preview);
            check_pr_patch(checkout, &mut preview, accepted.as_ref()).await.and(inspected)
        }
    };
    match result {
        Ok(()) => preview.enabled = true,
        Err(reason) => preview.reason = Some(reason),
    }
    preview.token = token(&[
        &preview.fence,
        &preview.enabled.to_string(),
        &opt_path(preview.path.as_deref()),
        preview.branch.as_deref().unwrap_or(""),
        preview.base.as_deref().unwrap_or(""),
        preview.remote.as_deref().unwrap_or(""),
        preview.push_url.as_deref().unwrap_or(""),
        preview.repo.as_deref().unwrap_or(""),
        preview.head_commit.as_deref().unwrap_or(""),
        preview.existing_url.as_deref().unwrap_or(""),
    ]);
    let (fence, path, branch) = (
        preview.fence.clone(),
        opt_path(preview.path.as_deref()),
        preview.branch.clone().unwrap_or_default(),
    );
    if let Some(offer) = preview
        .commit
        .as_mut()
        .filter(|offer| !offer.plan.files.is_empty())
    {
        let files: Vec<String> = offer
            .plan
            .files
            .iter()
            .map(|file| format!("{}:{}", file.change, file.path))
            .collect();
        offer.token = token(&[
            &fence,
            "commit",
            &path,
            &branch,
            &offer.plan.parent,
            &offer.plan.tree,
            &offer.plan.message,
            &files.join("\n"),
        ]);
    }
    Ok(preview)
}

/// Check both possible outputs of the preview. Only offer a commit if that
/// immutable tree would produce the accepted task changes.
async fn check_pr_patch(
    checkout: &WorkCheckout,
    preview: &mut PrPreview,
    accepted: Option<&AcceptedPatch>,
) -> Result<(), String> {
    let Some(head) = preview.head_commit.as_deref() else {
        return Ok(());
    };
    let Some(accepted) = accepted else {
        preview.commit = None;
        return Err("This acceptance has no filed task patch. File and accept a fresh result before creating a PR.".into());
    };
    if accepted.permits_preview(checkout) {
        return Ok(());
    }
    let head_check = filed::verify(checkout, head, head, accepted).await;
    if let Some(offer) = &preview.commit {
        if !offer.plan.files.is_empty()
            && filed::verify(checkout, head, &offer.plan.tree, accepted)
                .await
                .is_err()
        {
            preview.commit = None;
        }
    }
    if head_check.is_ok() {
        return Ok(());
    }
    let can_commit = preview
        .commit
        .as_ref()
        .is_some_and(|offer| !offer.plan.files.is_empty());
    if !can_commit && preview.uncommitted {
        if let Ok(Some(plan)) = task_commit::attributed_plan(checkout, head, &preview.title).await {
            if !plan.files.is_empty()
                && filed::verify(checkout, head, &plan.tree, accepted)
                    .await
                    .is_ok()
            {
                preview.commit = Some(CommitOffer {
                    plan,
                    token: String::new(),
                });
            }
        }
    }
    head_check.map_err(|reason| {
        if preview
            .commit
            .as_ref()
            .is_some_and(|offer| !offer.plan.files.is_empty())
        {
            "Commit them first to put the accepted task patch on the branch.".into()
        } else {
            reason
        }
    })
}

/// The commands Create PR runs, so tests can stand in for `gh`.
struct Tools {
    gh: String,
}

impl Tools {
    fn real() -> Self {
        Self { gh: "gh".into() }
    }
}

fn inspect_pr(
    checkout: &WorkCheckout,
    tools: &Tools,
    preview: &mut PrPreview,
) -> Result<(), String> {
    let path = PathBuf::from(&checkout.path);
    if !path.is_dir() {
        return Err("This task's folder no longer exists.".into());
    }
    preview.path = Some(path.clone());
    let branch = checkout.branch.clone().ok_or_else(|| {
        "The task started on a detached checkout, so it has no branch to open a PR from.".to_owned()
    })?;
    preview.branch = Some(branch.clone());
    let base = checkout
        .base
        .clone()
        .filter(|base| *base != branch || checkout.mode == CheckoutMode::Worktree);
    let Some(base) = base else {
        return Err(format!(
            "This task ran on {branch} itself, so it has no branch of its own. Create PR needs a task started in a separate worktree, or on a branch other than the one it started from."
        ));
    };
    if checkout.base_commit.as_deref() == Some(base.as_str()) || looks_like_commit(&base) {
        return Err(format!(
            "The task started from commit {}, not a branch, so there is no base to open a PR against.",
            short(&base)
        ));
    }
    preview.base = Some(base.clone());
    let now = git_line(&path, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if now.as_deref() != Some(branch.as_str()) {
        return Err(match now {
            Some(other) => format!("The checkout is on {other} now, not {branch}."),
            None => format!("The checkout is detached now, not on {branch}."),
        });
    }
    let head = git_line(&path, &["rev-parse", "HEAD"])
        .ok_or_else(|| "The task's branch has no commit.".to_owned())?;
    preview.head_commit = Some(head);
    let since = checkout.base_commit.clone().unwrap_or_else(|| base.clone());
    preview.commits = git_line(&path, &["rev-list", "--count", &format!("{since}..HEAD")])
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    read_uncommitted(&path, checkout, preview);
    let remote = pick_remote(&path, &branch, &base)
        .ok_or_else(|| "This repository has no Git remote to push to.".to_owned())?;
    preview.remote = Some(remote.clone());
    // The repository is the fetch URL's; what is shown is where the push
    // goes (a separate `pushurl` when there is one).
    let url = git_line(&path, &["remote", "get-url", &remote])
        .ok_or_else(|| format!("Could not read the URL of remote {remote}."))?;
    // Git pushes to every `pushurl` a remote has: Create PR names one
    // destination, so it needs exactly one.
    let pushes: Vec<String> = git_line(&path, &["remote", "get-url", "--push", "--all", &remote])
        .unwrap_or_else(|| url.clone())
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    let [push] = pushes.as_slice() else {
        return Err(format!(
            "Remote {remote} pushes to {} URLs; Create PR pushes to one. Set a single push URL for it.",
            pushes.len()
        ));
    };
    // Pushed to as a URL (the remote's config may change before the push):
    // only a URL Git does not rewrite again, so what is shown is where it
    // goes.
    if !resolves_to_itself(&path, push) {
        return Err(format!(
            "The push URL of {remote} is rewritten again by an insteadOf rule; Create PR needs a push URL that is where the push goes."
        ));
    }
    preview.remote_url = Some(redact(push));
    preview.push_url = Some(push.clone());
    let repo = repo_slug(&url).ok_or_else(|| {
        format!(
            "Create PR needs a GitHub remote; {remote} is {}.",
            redact(&url)
        )
    })?;
    preview.repo = Some(repo.clone());
    if preview.commits == 0 {
        return Err(no_commits_for(&branch, checkout, preview));
    }
    if !command_ok(&tools.gh, &["--version"], &path) {
        return Err(
            "Create PR needs the GitHub CLI: install gh and sign in with `gh auth login`.".into(),
        );
    }
    preview.existing_url = gh_line(
        &tools.gh,
        &path,
        &[
            "pr", "list", "--repo", &repo, "--head", &branch, "--state", "open", "--json", "url",
            "--jq", ".[0].url",
        ],
    )
    .filter(|url| url.starts_with("https://"));
    Ok(())
}

/// Whether the task left changes uncommitted, and what "Commit them" offers.
fn read_uncommitted(path: &Path, checkout: &WorkCheckout, preview: &mut PrPreview) {
    preview.uncommitted = git_line(path, &["status", "--porcelain", "--untracked-files=normal"])
        .is_some_and(|status| !status.is_empty());
    if preview.uncommitted {
        preview.commit = commit_offer(checkout, preview);
    }
}

fn no_commits_for(branch: &str, checkout: &WorkCheckout, preview: &PrPreview) -> String {
    let offered = preview
        .commit
        .as_ref()
        .is_some_and(|offer| !offer.plan.files.is_empty());
    no_commits(branch, &checkout.path, preview.uncommitted, offered)
}

/// What "Commit them" offers; none when the plan cannot be read (the reason
/// then says how to commit by hand).
fn commit_offer(checkout: &WorkCheckout, preview: &PrPreview) -> Option<CommitOffer> {
    let head = preview.head_commit.as_deref()?;
    let plan = task_commit::plan(checkout, head, &preview.title).ok()??;
    Some(CommitOffer {
        plan,
        token: String::new(),
    })
}

/// Why Create PR has nothing to push. A real agent often leaves its edits
/// uncommitted ("I haven't committed it"): then say how to commit them.
fn no_commits(branch: &str, path: &str, uncommitted: bool, offered: bool) -> String {
    if !uncommitted {
        return format!(
            "There are no commits on {branch} since the task started. Commit the changes first."
        );
    }
    if offered {
        return format!(
            "The task's changes are not committed on {branch} yet. Commit them first, then Create PR."
        );
    }
    // Never `add -A`: in "Use this checkout" the folder can hold the
    // person's own unrelated edits.
    let dir = tend::work_control::shell_quote(path);
    format!(
        "The task's changes are not committed on {branch} yet. Ask the agent to commit them, \
         or look at `git -C {dir} status`, stage the task's own files with `git -C {dir} add <path>…` \
         and commit, then Create PR again."
    )
}

/// How long "Commit them" may run, from its start, before it stops itself:
/// short of the finish limit, so Git's index lock is never left behind by
/// the kill at that limit.
const COMMIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(80);

/// Commit the task's uncommitted changes the preview listed
/// ([`CommitOffer`]), exactly as listed, on the task's branch.
///
/// # Errors
/// The plan changed since `token` was previewed (a different tree, a moved
/// branch, a newer result), the task is not finishable, or Git failed.
pub async fn pr_commit(
    client: &Client,
    identity: &WorkIdentity,
    token: &str,
) -> Result<CommitDone> {
    pr_commit_with(client, identity, token, &Tools::real()).await
}

async fn pr_commit_with(
    client: &Client,
    identity: &WorkIdentity,
    token: &str,
    tools: &Tools,
) -> Result<CommitDone> {
    // The locked commit must end well before the finish command's limit
    // (`tend::task_control::FINISH_LIMITS`, which kills this process).
    let deadline = std::time::Instant::now() + COMMIT_BUDGET;
    let preview = pr_preview_with(client, identity, tools).await?;
    let Some(offer) = preview
        .commit
        .clone()
        .filter(|offer| !offer.token.is_empty() && offer.token == token)
    else {
        bail!("The task changed since you looked; check again.");
    };
    let branch = preview
        .branch
        .clone()
        .context("The task has no branch to commit on.")?;
    let hold = take_finish_hold(client, identity, &preview.fence).await?;
    let result = async {
        let checkout = record(client, identity)
            .await?
            .plan
            .and_then(|plan| plan.checkout)
            .context("This task has no checkout record.")?;
        fence_holds(client, identity, &preview.fence)
            .await
            .map_err(anyhow::Error::msg)?;
        renew(client, identity, &hold)
            .await
            .map_err(anyhow::Error::msg)?;
        let made = task_commit::commit(&checkout, &branch, &offer.plan, deadline)?;
        Ok(CommitDone {
            commit: made.commit,
            branch: branch.clone(),
            files: offer.plan.files.len(),
            index_warning: made.index_warning,
        })
    }
    .await;
    let _ = client.work_release(identity, &hold).await;
    result
}

/// Push the task's branch and open the PR the preview described.
///
/// # Errors
/// The plan changed since `token` was previewed, Create PR is not available
/// (the reason), or the push or `gh` failed.
pub async fn pr_create(client: &Client, identity: &WorkIdentity, token: &str) -> Result<PrCreated> {
    pr_create_with(client, identity, token, &Tools::real()).await
}

async fn pr_create_with(
    client: &Client,
    identity: &WorkIdentity,
    token: &str,
    tools: &Tools,
) -> Result<PrCreated> {
    let preview = pr_preview_with(client, identity, tools).await?;
    if preview.token != token {
        bail!("The task changed since you looked; check again.");
    }
    if !preview.enabled {
        bail!(
            "{}",
            preview
                .reason
                .unwrap_or_else(|| "Create PR is not available".into())
        );
    }
    let hold = take_finish_hold(client, identity, &preview.fence).await?;
    let result = pr_create_held(client, identity, tools, &preview, &hold).await;
    let _ = client.work_release(identity, &hold).await;
    result
}

async fn pr_create_held(
    client: &Client,
    identity: &WorkIdentity,
    tools: &Tools,
    preview: &PrPreview,
    hold: &str,
) -> Result<PrCreated> {
    if let Some(url) = &preview.existing_url {
        return Ok(PrCreated {
            incomplete_patch_confirmed: preview.incomplete_patch_confirmed,
            url: url.clone(),
            created: false,
            link_warning: None,
        });
    }
    let (Some(path), Some(branch), Some(base), Some(push_url), Some(repo), Some(head)) = (
        preview.path.as_deref(),
        preview.branch.as_deref(),
        preview.base.as_deref(),
        preview.push_url.as_deref(),
        preview.repo.as_deref(),
        preview.head_commit.as_deref(),
    ) else {
        bail!("Create PR is not available");
    };
    // The previewed commit to the previewed URL, not through the remote's
    // name: an edit of the remote after the preview cannot move the push.
    // The URL resolves to itself (checked again here, just before), so no
    // `insteadOf` rewrites it either. Never forced.
    let body = verified_pr_body(client, identity, &preview.fence, head).await?;
    renew(client, identity, hold)
        .await
        .map_err(anyhow::Error::msg)?;
    if git_line(path, &["rev-parse", "HEAD"]).as_deref() != Some(head)
        || !resolves_to_itself(path, push_url)
    {
        bail!("The task changed since you looked; check again.");
    }
    let refspec = format!("{head}:refs/heads/{branch}");
    if let Err(error) = git::git_env(
        path,
        &["push", push_url, refspec.as_str()],
        &[("GIT_TERMINAL_PROMPT", "0".as_ref())],
    ) {
        bail!(
            "push {} to {}: {}",
            short(head),
            redact(push_url),
            scrub(&format!("{error:#}"), push_url)
        );
    }
    let after_push = |detail| PrAfterPush {
        branch: branch.to_owned(),
        detail,
    };
    let output = run(
        &tools.gh,
        &[
            "pr",
            "create",
            "--repo",
            repo,
            "--head",
            branch,
            "--base",
            base,
            "--title",
            &preview.title,
            "--body",
            &body,
        ],
        path,
    )
    .map_err(|error| after_push(format!("{error:#}")))?;
    let url = output
        .lines()
        .map(str::trim)
        .rfind(|line| line.starts_with("https://"))
        .map(str::to_owned)
        .ok_or_else(|| after_push("gh pr create returned no pull request URL".into()))?;
    let link_warning = link_pr(client, identity, repo, &url, &preview.title)
        .await
        .err()
        .map(|error| format!("{error:#}"));
    Ok(PrCreated {
        incomplete_patch_confirmed: preview.incomplete_patch_confirmed,
        url,
        created: true,
        link_warning,
    })
}

/// Check the exact commit under the finish hold immediately before push.
async fn verified_pr_body(
    client: &Client,
    identity: &WorkIdentity,
    expected_fence: &str,
    head: &str,
) -> Result<String> {
    let (fence, blocked, record, accepted) = finish_fence(client, identity).await?;
    if blocked.is_some() || fence != expected_fence {
        bail!("The task changed since you looked; check again.");
    }
    let checkout = record
        .plan
        .as_ref()
        .and_then(|plan| plan.checkout.as_ref())
        .context("No task checkout.")?;
    let accepted = accepted.context("No accepted patch.")?;
    if accepted.digest.is_some() {
        filed::verify(checkout, head, head, &accepted)
            .await
            .map_err(anyhow::Error::msg)?;
    } else if !accepted.permits_preview(checkout) {
        bail!("The task checkout changed since the incomplete patch was accepted.");
    }
    let mut body = pr_body(&record, identity);
    if accepted.incomplete.is_some() {
        use std::fmt::Write as _;
        let _ = write!(body, "\n\nThe reviewer accepted an incomplete patch for result generation {}. Create PR used the confirmed preview of commit `{head}`.", accepted.generation);
    }
    Ok(body)
}

/// Record the PR on the task, like `tend work link` would.
async fn link_pr(
    client: &Client,
    identity: &WorkIdentity,
    repo: &str,
    url: &str,
    title: &str,
) -> Result<()> {
    let number = url.rsplit('/').next().unwrap_or_default();
    let scope = repo.rsplitn(3, '/').take(2).collect::<Vec<_>>();
    let item = tend::work::ExternalItemRef {
        source: "github".into(),
        scope: (scope.len() == 2).then(|| format!("{}/{}", scope[1], scope[0])),
        stable_id: None,
        display_key: format!("#{number}"),
        title: Some(title.to_owned()),
        url: Some(url.to_owned()),
        status: Some("open".into()),
        item_type: Some("pull_request".into()),
        synced_at: time::OffsetDateTime::now_utc(),
        fetched_at: None,
    };
    client
        .work_external_upsert(identity, &item)
        .await
        .context("link the PR on the task")?;
    Ok(())
}

/// What Clean up would do for this task.
///
/// # Errors
/// The task record or the tmux layout cannot be read.
#[allow(clippy::too_many_lines)] // the fence, the panes and the worktree: one plan, one token
pub async fn cleanup_preview(client: &Client, identity: &WorkIdentity) -> Result<CleanupPreview> {
    let (fence, blocked, record, _) = finish_fence(client, identity).await?;
    if let Some(reason) = blocked {
        return Ok(CleanupPreview {
            workspace_id: identity.workspace_id.clone(),
            work_id: identity.work_id.clone(),
            reason: Some(reason.to_owned()),
            close: Vec::new(),
            keep_panes: Vec::new(),
            worktree: None,
            nothing: true,
            token: token(&[&fence, "blocked"]),
            fence,
            receipt: String::new(),
        });
    }
    let checkout = record.plan.as_ref().and_then(|plan| plan.checkout.clone());
    let live = crate::tmux_work::find_work_in(&identity.work_id, Some(&identity.workspace_id))?;
    let window_panes = crate::tmux_work::all_pane_paths()?;
    let close: Vec<OwnedPane> = live
        .as_ref()
        .map(|work| {
            work.agents
                .iter()
                .filter_map(|agent| {
                    if !crate::tmux_work::owned_agent_pane(
                        &agent.pane,
                        &identity.workspace_id,
                        &identity.work_id,
                    )
                    .ok()?
                    {
                        return None;
                    }
                    Some(OwnedPane {
                        pane: agent.pane.clone(),
                        agent: agent.agent.clone(),
                        incarnation: crate::tmux_work::pane_incarnation(&agent.pane).ok()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let keep_panes: Vec<String> = live
        .as_ref()
        .map(|work| {
            window_panes
                .iter()
                .filter(|(pane, window, _)| {
                    *window == work.window && !close.iter().any(|owned| owned.pane == *pane)
                })
                .map(|(pane, _, _)| pane.clone())
                .collect()
        })
        .unwrap_or_default();
    let everywhere = crate::tmux_work::panes_on_every_server();
    let (worktree, receipt) = checkout
        .as_ref()
        .filter(|checkout| checkout.mode == CheckoutMode::Worktree)
        .map(|checkout| {
            inspect_worktree(
                checkout,
                identity,
                &close,
                everywhere.as_deref().map_err(String::as_str),
            )
        })
        .map_or((None, String::new()), |(tree, receipt)| {
            (Some(tree), receipt)
        });
    let reason = match worktree
        .as_ref()
        .filter(|tree| !receipt.is_empty() && tree.path.is_absolute())
    {
        Some(tree) => live_worktree_blocker(client, &tree.path, &close, OWN_AGENT_SETTLE).await?,
        None => None,
    };
    let nothing =
        reason.is_some() || (close.is_empty() && worktree.as_ref().is_none_or(|tree| !tree.remove));
    let token = token(&[
        &fence,
        reason.as_deref().unwrap_or(""),
        &close
            .iter()
            .map(|pane| format!("{}={}", pane.pane, pane.incarnation))
            .collect::<Vec<_>>()
            .join(","),
        &worktree.as_ref().map_or_else(String::new, |tree| {
            format!("{}:{}:{receipt}", tree.path.display(), tree.remove)
        }),
    ]);
    Ok(CleanupPreview {
        workspace_id: identity.workspace_id.clone(),
        work_id: identity.work_id.clone(),
        reason,
        close,
        keep_panes,
        worktree,
        nothing,
        token,
        fence,
        receipt,
    })
}

/// What finishing is fenced on: the task's newest result is the accepted
/// one that closed it, of the task's current run, and the task is still
/// done. Returns the fence (to bind a token to and check again before each
/// destructive step), why finishing is refused, and the record.
async fn finish_fence(
    client: &Client,
    identity: &WorkIdentity,
) -> Result<(
    String,
    Option<&'static str>,
    WorkRecord,
    Option<AcceptedPatch>,
)> {
    let show = client
        .work_record_show_newest(identity, Some(1))
        .await
        .with_context(|| format!("read task {}", identity.key()))?;
    let record = show
        .record
        .clone()
        .with_context(|| format!("no task record for {}", identity.key()))?;
    let accepted = show.reviews.last().filter(|item| {
        item.disposition
            .as_ref()
            .is_some_and(|d| d.kind == tend::review::DispositionKind::Accepted)
            && item
                .work_close
                .as_ref()
                .is_some_and(|close| close.state == tend::review::WorkCloseState::Done)
    });
    let generation = |item: &tend::review::ReviewItem| match &item.target {
        tend::review::ReviewTarget::Work {
            pipeline_generation,
            ..
        } => *pipeline_generation,
        _ => None,
    };
    let run = show.run.as_ref().map(|run| run.generation);
    let blocked = match accepted {
        None => Some("Finish a task after accepting its newest result."),
        Some(_) if record.metadata.stage != tend::work::WorkStage::Done => {
            Some("This task was reopened since its result was accepted.")
        }
        Some(item) if generation(item) != run => {
            Some("A newer run of this task started after the accepted result.")
        }
        Some(_) => None,
    };
    let fence = [
        accepted.map(|item| item.id.clone()).unwrap_or_default(),
        accepted
            .map(|item| item.generation.to_string())
            .unwrap_or_default(),
        identity.key(),
        run.map(|run| run.to_string()).unwrap_or_default(),
        client.socket().display().to_string(),
    ]
    .join("|");
    let patch = accepted
        .and_then(|item| {
            item.disposition
                .as_ref()?
                .accepted_patch
                .as_ref()
                .filter(|p| p.generation == item.generation)
        })
        .cloned();
    Ok((fence, blocked, record, patch))
}

/// Whether the fence still holds now, else why not.
async fn fence_holds(client: &Client, identity: &WorkIdentity, fence: &str) -> Result<(), String> {
    match finish_fence(client, identity).await {
        Ok((now, None, _, _)) if now == fence => Ok(()),
        Ok((_, Some(reason), _, _)) => Err(reason.to_owned()),
        Ok(_) => Err("The task changed since you looked; check again.".into()),
        Err(error) => Err(format!("{error:#}")),
    }
}

/// Renew tendd's hold right before a destructive step; why not, if not.
async fn renew(client: &Client, identity: &WorkIdentity, hold: &str) -> Result<(), String> {
    client
        .work_hold_check(identity, hold)
        .await
        .map_err(|error| format!("{error}"))
}

/// The worktree and the id of the receipt that marks it ("" without one).
fn inspect_worktree(
    checkout: &WorkCheckout,
    identity: &WorkIdentity,
    close: &[OwnedPane],
    panes: Result<&[(String, PathBuf)], &str>,
) -> (CleanupWorktree, String) {
    let keep = |path: PathBuf, reason: &str| CleanupWorktree {
        path,
        branch: checkout.branch.clone(),
        remove: false,
        reason: Some(reason.to_owned()),
    };
    let path = PathBuf::from(&checkout.path);
    let Some(root) = git::toplevel(&path) else {
        return (
            keep(
                path,
                "This folder no longer exists or is not a Git checkout.",
            ),
            String::new(),
        );
    };
    let receipt = git::owned_worktree(&root, &identity.workspace_id, &identity.work_id)
        .map(|receipt| receipt.id)
        .unwrap_or_default();
    let closing: Vec<String> = close.iter().map(OwnedPane::server_key).collect();
    if let Some(reason) = worktree_blocker(&root, !receipt.is_empty(), &closing, panes) {
        return (keep(root, &reason), receipt);
    }
    (
        CleanupWorktree {
            path: root,
            branch: checkout.branch.clone(),
            remove: true,
            reason: None,
        },
        receipt,
    )
}

const LIVE_AGENT: &str =
    "A live agent still holds this worktree. Close the agent before cleaning up.";
const OWN_AGENT_BUSY: &str = "The task's agent is still working in this worktree. \
     Let it finish (or close it), then clean up.";

/// How long Clean up waits for the task's own agent to settle to idle. Right
/// after Create PR its row can still be catching up (a hook replayed late, a
/// screen refinement, a pane binding), and the person should not have to
/// cancel and ask again. Bounded and read-only: an agent still working after
/// it is never closed, only named. The wait is spent OUTSIDE tendd's finish
/// hold (see [`cleanup`]), so it never blocks a reopen or a new run.
const OWN_AGENT_SETTLE: std::time::Duration = std::time::Duration::from_secs(8);
const OWN_AGENT_POLL: std::time::Duration = std::time::Duration::from_millis(250);
/// Upper bound on one settle snapshot's RPC, so the whole wait (RPC + sleep)
/// stays near [`OWN_AGENT_SETTLE`] rather than each call's own 3 s default.
const SETTLE_SNAPSHOT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Floor for a deadline-bounded snapshot RPC: never shrink a poll's timeout
/// below this, so a snapshot started with little time left still has a fair
/// chance to answer rather than being cut to near-zero.
const POLL_MIN_RPC: std::time::Duration = std::time::Duration::from_millis(300);

/// Who, among the live agents, holds the worktree at `root`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    Nobody,
    /// Only agents provably in the task's own panes, which Clean up closes
    /// once they are idle.
    OwnAgent,
    Other,
}

/// How one live agent row relates to this Clean up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentRole {
    /// Not inside the worktree: not a holder.
    Outside,
    /// Inside the worktree and provably one of the task's closing panes.
    Own,
    /// Inside the worktree but not provably own (someone else's pane, or a
    /// row whose `(socket basename, pane id)` is ambiguous across servers).
    Foreign,
}

/// Does `agent`'s endpoint+pane resolve to the inventory `key`
/// (`<socket_path>:<pane_id>`)? A tmux row carries the SHORT socket name, so
/// the compare is basename-wise; that is exactly why a basename shared by two
/// servers is ambiguous and handled in [`classify_agent`].
fn agent_matches_key(agent: &tend::Agent, key: &str) -> bool {
    key.rsplit_once(':')
        .is_some_and(|(socket, pane)| matches_agent_pane(agent, socket, pane))
}

/// Classify one live agent row against the worktree `root`, the live pane
/// `inventory` (keyed `<socket_path>:<pane_id>`) and the task's `closing`
/// panes.
///
/// Ownership is proven, not assumed. A row's only identity is its short
/// socket name plus `%N`, which a second server with the same socket basename
/// also answers to. So the row is `Own` only when EVERY inventory pane it
/// resolves to, and that sits inside `root`, is one of the task's `closing`
/// panes: if any look-alike on another server shares that `basename:%N`, the
/// row cannot be proven own and is `Foreign` (refused, never waited on and
/// never silently killed). A row placed inside `root` only by its own `cwd`
/// (no inventory pane) can never be proven own either, so it is `Foreign`.
fn classify_agent(
    agent: &tend::Agent,
    root: &Path,
    inventory: &[(String, PathBuf)],
    closing: &[OwnedPane],
) -> AgentRole {
    let inside =
        |path: &Path| tend::paths::canonicalize(path).is_ok_and(|path| path.starts_with(root));
    // Every inventory pane this row answers to that sits inside the worktree.
    let mut matched_inside = inventory
        .iter()
        .filter(|(key, cwd)| agent_matches_key(agent, key) && inside(cwd))
        .peekable();
    if matched_inside.peek().is_none() {
        // Not bound to any pane in the worktree. It may still be inside by its
        // own cwd — then it holds the tree, but it is not one of our panes, so
        // it can only be foreign.
        return if agent
            .cwd
            .as_deref()
            .is_some_and(|cwd| inside(Path::new(cwd)))
        {
            AgentRole::Foreign
        } else {
            AgentRole::Outside
        };
    }
    let closing_keys: std::collections::HashSet<String> =
        closing.iter().map(OwnedPane::server_key).collect();
    // Own only if every worktree pane it resolves to is one of ours: a single
    // look-alike on another server makes the row ambiguous → foreign.
    if matched_inside.all(|(key, _)| closing_keys.contains(key)) {
        AgentRole::Own
    } else {
        AgentRole::Foreign
    }
}

fn worktree_holder(
    agents: &[tend::Agent],
    root: &Path,
    inventory: &[(String, PathBuf)],
    closing: &[OwnedPane],
    is_idle_own: impl Fn(&tend::Agent) -> bool,
) -> Holder {
    agents
        .iter()
        .filter(|agent| agent.state != tend::AgentState::Stopped)
        .fold(Holder::Nobody, |held, agent| {
            match classify_agent(agent, root, inventory, closing) {
                AgentRole::Outside => held,
                // An idle own pane is about to be closed: not a holder.
                AgentRole::Own if is_idle_own(agent) => held,
                AgentRole::Own => match held {
                    Holder::Other => Holder::Other,
                    _ => Holder::OwnAgent,
                },
                AgentRole::Foreign => Holder::Other,
            }
        })
}

/// Why a live agent keeps the worktree, if one does. An agent provably in one
/// of the task's own `closing` panes that is not idle yet is waited on for up
/// to `settle`; any other agent (or a row that cannot be proven own) refuses
/// at once. The pane inventory is re-read each poll (`inventory`) so a pane
/// that comes or goes during the wait is seen.
async fn live_worktree_blocker(
    client: &Client,
    root: &Path,
    closing: &[OwnedPane],
    settle: std::time::Duration,
) -> Result<Option<String>> {
    settled_worktree_blocker(
        |timeout| async move {
            client
                .snapshot_with_timeout(timeout)
                .await
                .context("check the worktree for live agents")
        },
        || crate::tmux_work::panes_on_every_server().unwrap_or_default(),
        root,
        closing,
        |agent| agent.state == tend::AgentState::Idle,
        settle,
    )
    .await
}

async fn settled_worktree_blocker<S, SFut, P>(
    mut snapshot: S,
    mut inventory: P,
    root: &Path,
    closing: &[OwnedPane],
    is_idle: impl Fn(&tend::Agent) -> bool,
    settle: std::time::Duration,
) -> Result<Option<String>>
where
    S: FnMut(std::time::Duration) -> SFut,
    SFut: std::future::Future<Output = Result<Vec<tend::Agent>>>,
    P: FnMut() -> Vec<(String, PathBuf)>,
{
    let deadline = std::time::Instant::now() + settle;
    loop {
        // Bound this RPC to the time left (capped at the normal timeout), so a
        // snapshot started near the deadline cannot overrun it. A zero-settle
        // call still gets the full timeout for its single check.
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let timeout = if settle.is_zero() {
            SETTLE_SNAPSHOT_TIMEOUT
        } else {
            SETTLE_SNAPSHOT_TIMEOUT.min(left).max(POLL_MIN_RPC)
        };
        let agents = snapshot(timeout).await?;
        let panes = inventory();
        match worktree_holder(&agents, root, &panes, closing, &is_idle) {
            Holder::Nobody => return Ok(None),
            Holder::Other => return Ok(Some(LIVE_AGENT.to_owned())),
            Holder::OwnAgent if std::time::Instant::now() >= deadline => {
                return Ok(Some(OWN_AGENT_BUSY.to_owned()));
            }
            // Don't start another poll cycle unless a full one (sleep + a
            // minimum RPC) still fits before the deadline; otherwise settle
            // for the deadline verdict now rather than overrunning it.
            Holder::OwnAgent => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left <= OWN_AGENT_POLL + POLL_MIN_RPC {
                    return Ok(Some(OWN_AGENT_BUSY.to_owned()));
                }
                tokio::time::sleep(OWN_AGENT_POLL).await;
            }
        }
    }
}

/// Why the worktree at `root` must stay, if it must.
fn worktree_blocker(
    root: &Path,
    owned: bool,
    closing: &[String],
    panes: Result<&[(String, PathBuf)], &str>,
) -> Option<String> {
    if !owned {
        return Some(
            "tend did not create this folder for the task (no receipt), so it stays.".into(),
        );
    }
    match git_line(root, &["status", "--porcelain", "--untracked-files=all"]) {
        None => return Some("Could not read the folder's Git status, so it stays.".into()),
        Some(status) if !status.is_empty() => {
            return Some(
                "It has changes that are not committed, so it stays. Commit or discard them first."
                    .into(),
            );
        }
        Some(_) => {}
    }
    // A server that could not be listed may have a pane in it.
    let panes = match panes {
        Ok(panes) => panes,
        Err(why) => {
            return Some(format!(
                "Could not list every tmux server ({why}), so it stays."
            ))
        }
    };
    let inside = panes.iter().find(|(pane, cwd)| {
        !closing.contains(pane)
            && tend::paths::canonicalize(cwd).is_ok_and(|cwd| cwd.starts_with(root))
    });
    inside.map(|(pane, _)| {
        let pane = pane.rsplit(':').next().unwrap_or(pane);
        format!("Pane {pane}, which tend did not start, is open in this folder, so it stays.")
    })
}

/// Close the task's own panes and remove its clean worktree, as previewed.
///
/// # Errors
/// The plan changed since `token` was previewed, or the layout cannot be
/// read.
pub async fn cleanup(client: &Client, identity: &WorkIdentity, token: &str) -> Result<CleanupDone> {
    // `cleanup_preview` already spent the one settle wait for the task's own
    // agent (outside any hold), and set `reason` if the worktree is still
    // blocked after it. Bail on that here — do NOT wait a second time.
    let preview = cleanup_preview(client, identity).await?;
    if preview.token != token {
        bail!("The task changed since you looked; check again.");
    }
    if let Some(reason) = preview.reason {
        bail!("{reason}");
    }
    let hold = take_finish_hold(client, identity, &preview.fence).await?;
    if let Some(tree) = preview
        .worktree
        .as_ref()
        .filter(|_| !preview.receipt.is_empty())
    {
        // A single fresh check under the hold — no waiting (settle = 0), so
        // the hold is never held across a settle window.
        match live_worktree_blocker(
            client,
            &tree.path,
            &preview.close,
            std::time::Duration::ZERO,
        )
        .await
        {
            Ok(None) => {}
            blocked => {
                let _ = client.work_release(identity, &hold).await;
                bail!("{}", blocked?.unwrap_or_default());
            }
        }
    }
    let done = clean_held(client, identity, &preview, &hold).await;
    let _ = client.work_release(identity, &hold).await;
    Ok(done)
}

async fn take_finish_hold(client: &Client, identity: &WorkIdentity, fence: &str) -> Result<String> {
    // Tendd holds the task while the action runs: no
    // reopen and no new Run until it is released (or lapses).
    if !client
        .hello(std::time::Duration::from_secs(3))
        .await
        .is_ok_and(|hello| {
            hello
                .capabilities
                .iter()
                .any(|cap| cap == tend::work_hold::CAPABILITY)
        })
    {
        bail!(
            "this tendd cannot hold a task while finishing ({}); update tend",
            tend::work_hold::CAPABILITY
        );
    }
    let accepted = fence.split('|').next().unwrap_or_default();
    let hold = client
        .work_hold(identity, accepted, tend::work_hold::MAX_HOLD)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    if let Err(error) = fence_holds(client, identity, fence).await {
        let _ = client.work_release(identity, &hold).await;
        bail!("{error}");
    }
    Ok(hold)
}

/// The destructive steps, under tendd's hold, each fenced again.
async fn clean_held(
    client: &Client,
    identity: &WorkIdentity,
    preview: &CleanupPreview,
    hold: &str,
) -> CleanupDone {
    let mut done = CleanupDone::default();
    let mut closed_panes = Vec::new();
    for owned in &preview.close {
        match close_owned_pane(client, identity, preview, hold, owned).await {
            Ok(()) => {
                done.closed.push(owned.pane.clone());
                closed_panes.push(owned);
            }
            Err(error) => done
                .skipped
                .push((owned.pane.clone(), format!("{error:#}"))),
        }
    }
    if let Some(tree) = preview.worktree.as_ref().filter(|tree| tree.remove) {
        // The fence, dirtiness, the receipt (the same one) and the panes in
        // it, checked again now.
        let panes = crate::tmux_work::panes_on_every_server();
        let owned = git::owned_worktree(&tree.path, &identity.workspace_id, &identity.work_id)
            .is_some_and(|receipt| receipt.id == preview.receipt);
        let blocker = match fence_holds(client, identity, &preview.fence).await {
            Err(why) => Some(why),
            Ok(()) => worktree_blocker(
                &tree.path,
                owned,
                &[],
                panes.as_deref().map_err(String::as_str),
            ),
        };
        // Last before the removal, as before a kill. The task's panes are
        // closed now, so any agent still in the worktree is someone else's —
        // except a just-closed pane whose row has not caught up yet (its
        // pane is already gone from the live inventory).
        let blocker = match blocker {
            None => {
                let agents = client.snapshot().await;
                let live_panes = crate::tmux_work::panes_on_every_server();
                match (agents, &live_panes) {
                    (Err(error), _) => Some(format!("{error:#}")),
                    (Ok(agents), panes) => {
                        let inventory: &[(String, PathBuf)] = panes.as_deref().unwrap_or_default();
                        let gone = |agent: &tend::Agent| {
                            closed_panes.iter().any(|pane| {
                                pane.matches_agent(agent)
                                    && !inventory.iter().any(|(key, _)| *key == pane.server_key())
                            })
                        };
                        let foreign = agents.iter().any(|agent| {
                            agent.state != tend::AgentState::Stopped
                                && !gone(agent)
                                && classify_agent(agent, &tree.path, inventory, &[])
                                    != AgentRole::Outside
                        });
                        if foreign {
                            Some(LIVE_AGENT.to_owned())
                        } else {
                            renew(client, identity, hold).await.err()
                        }
                    }
                }
            }
            blocker => blocker,
        };
        match blocker {
            Some(reason) => done.worktree_kept = Some(reason),
            None => match remove_worktree(&tree.path, identity, &preview.receipt) {
                Ok(()) => done.removed_worktree = Some(tree.path.clone()),
                Err(error) => done.worktree_kept = Some(format!("{error:#}")),
            },
        }
    }
    done
}

/// Whether any `rows` for the owned pane show it mid-turn (not idle/stopped).
/// A pane with no matching row (an empty or stale `by_pane`) is NOT treated as
/// idle here: it simply contributes no "active" row, and the identity check
/// that follows the caller's state read refuses a gone/reused pane. Kept pure
/// so the reordered state-read → identity-check sequence is unit-testable.
fn owned_pane_is_active(owned: &OwnedPane, rows: &[tend::Agent]) -> bool {
    rows.iter().any(|agent| {
        owned.matches_agent(agent)
            && !matches!(
                agent.state,
                tend::AgentState::Idle | tend::AgentState::Stopped
            )
    })
}

async fn close_owned_pane(
    client: &Client,
    identity: &WorkIdentity,
    preview: &CleanupPreview,
    hold: &str,
    owned: &OwnedPane,
) -> Result<()> {
    fence_holds(client, identity, &preview.fence)
        .await
        .map_err(anyhow::Error::msg)?;
    renew(client, identity, hold)
        .await
        .map_err(anyhow::Error::msg)?;
    // Read this exact pane's state as late as possible — the per-pane `by_pane`
    // is fresher than a whole-fleet snapshot — and refuse a non-idle agent, so
    // an agent that resumed a turn is not killed mid-turn.
    let rows = client
        .by_pane(&owned.pane)
        .await
        .context("recheck the agent state before closing its pane")?;
    if owned_pane_is_active(owned, &rows) {
        bail!("The agent is active again.");
    }
    // Identity check LAST, immediately before the kill, so a `%N` reused
    // between the state read and the kill cannot be hit: the pane must still
    // be the same server+process (incarnation) and still marked as this task's
    // managed agent. Ordering is state read → identity check → kill.
    let same =
        crate::tmux_work::pane_incarnation(&owned.pane).is_ok_and(|now| now == owned.incarnation);
    if !same
        || !crate::tmux_work::owned_agent_pane(
            &owned.pane,
            &identity.workspace_id,
            &identity.work_id,
        )?
    {
        bail!("no longer this task's agent");
    }
    // Residual window: between this identity check and `kill_pane` the pane
    // could in principle be replaced. It is one tmux round-trip wide — tmux
    // offers no predicate-guarded kill to fuse them — and Clean up only runs
    // on a task whose result was already accepted, so this is the narrowest a
    // tend client can make it.
    crate::tmux_work::kill_pane(&owned.pane)
}

fn remove_worktree(root: &Path, identity: &WorkIdentity, expected: &str) -> Result<()> {
    let receipt = git::owned_worktree(root, &identity.workspace_id, &identity.work_id)
        .filter(|receipt| receipt.id == expected)
        .context("the worktree's receipt is gone or another one marks it now")?;
    let text = root.to_string_lossy();
    // Never `--force`: git refuses a tree with changes on its own too.
    git::git(&receipt.repo, ["worktree", "remove", text.as_ref()])
        .with_context(|| format!("remove worktree {}", root.display()))?;
    if let Err(error) = receipt.removed() {
        tracing::warn!(%error, "could not record the removed worktree");
    }
    Ok(())
}

fn pr_title(record: &WorkRecord) -> String {
    let text = record
        .metadata
        .title
        .clone()
        .or_else(|| record.plan.as_ref().and_then(|plan| plan.prompt.clone()))
        .unwrap_or_else(|| record.identity.work_id.clone());
    let line = text.lines().next().unwrap_or_default().trim();
    let mut title: String = line.chars().take(72).collect();
    if line.chars().count() > 72 {
        title.push('…');
    }
    if title.is_empty() {
        record.identity.work_id.clone()
    } else {
        title
    }
}

fn pr_body(record: &WorkRecord, identity: &WorkIdentity) -> String {
    let mut body = String::new();
    if let Some(text) = record
        .metadata
        .goal
        .clone()
        .or_else(|| record.plan.as_ref().and_then(|plan| plan.prompt.clone()))
    {
        body.push_str(text.trim());
        body.push_str("\n\n");
    }
    let _ = write!(
        body,
        "Opened from Tend task {}/{}.",
        identity.workspace_id, identity.work_id
    );
    body
}

fn pick_remote(path: &Path, branch: &str, base: &str) -> Option<String> {
    for name in [branch, base] {
        if let Some(remote) = git_line(path, &["config", &format!("branch.{name}.remote")]) {
            if !remote.is_empty() && remote != "." {
                return Some(remote);
            }
        }
    }
    let remotes: Vec<String> = git_line(path, &["remote"])?
        .lines()
        .map(str::to_owned)
        .collect();
    if remotes.iter().any(|remote| remote == "origin") {
        return Some("origin".into());
    }
    (remotes.len() == 1).then(|| remotes[0].clone())
}

/// `[HOST/]OWNER/REPO` from a remote URL; `HOST/` only for a host other
/// than github.com.
fn repo_slug(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("ssh://"))
    {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, after)| after);
        let (host, path) = rest.split_once('/')?;
        (host.split(':').next()?.to_owned(), path.to_owned())
    } else {
        // scp-like: git@github.com:owner/repo.git
        let (left, path) = url.split_once(':')?;
        let host = left.rsplit_once('@').map_or(left, |(_, host)| host);
        (host.to_owned(), path.to_owned())
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() || host.is_empty() {
        return None;
    }
    let safe = |part: &str| {
        part.chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    if !safe(owner) || !safe(repo) || !safe(&host) {
        return None;
    }
    Some(if host.eq_ignore_ascii_case("github.com") {
        format!("{owner}/{repo}")
    } else {
        format!("{host}/{owner}/{repo}")
    })
}

/// Whether Git would push to `url` as is (no `insteadOf` rewrites it).
///
/// Git rewrites a URL it pushes to with `url.<base>.insteadOf` (also used
/// for fetching, which `ls-remote --get-url` shows) and with
/// `url.<base>.pushInsteadOf` (push only, which it does not): both are
/// checked, every rule whose prefix the URL starts with.
fn resolves_to_itself(dir: &Path, url: &str) -> bool {
    if git_line(dir, &["ls-remote", "--get-url", url]).as_deref() != Some(url) {
        return false;
    }
    // NUL-delimited (`key\nvalue\0`), so a value with a space or a newline
    // is read whole. Exit 1 means no rule matches; anything else is a read
    // failure, and an unreadable config is not trusted.
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "config",
            "-z",
            "--get-regexp",
            r"^url\..*\.(pushinsteadof|insteadof)$",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .output();
    let Ok(output) = output else {
        return false;
    };
    match output.status.code() {
        Some(0) => {}
        Some(1) if output.stdout.is_empty() => return true,
        _ => return false,
    }
    !output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            let entry = String::from_utf8_lossy(entry);
            entry
                .split_once('\n')
                .is_some_and(|(_, prefix)| !prefix.is_empty() && url.starts_with(prefix))
        })
}

/// A URL without the credentials it may carry (`https://user:token@host`).
fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return url.to_owned();
    };
    // `ssh://git@host` names a user, not a secret.
    let kept = if scheme == "ssh" && !userinfo.contains(':') {
        authority
    } else {
        host
    };
    if rest.contains('/') {
        format!("{scheme}://{kept}/{path}")
    } else {
        format!("{scheme}://{kept}")
    }
}

/// `text` with `url`, and any other credentialed URL in it, redacted.
fn scrub(text: &str, url: &str) -> String {
    text.replace(url, &redact(url))
        .split(' ')
        .map(|word| {
            if word.contains("://") && word.contains('@') {
                redact(word)
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn looks_like_commit(text: &str) -> bool {
    text.len() >= 7 && text.len() <= 64 && text.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn short(text: &str) -> &str {
    text.get(..12).unwrap_or(text)
}

fn opt_path(path: Option<&Path>) -> String {
    path.map(|path| path.display().to_string())
        .unwrap_or_default()
}

/// A stable fingerprint of a previewed plan (FNV-1a), so the action can
/// refuse a plan that changed.
fn token(parts: &[&str]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    git::git(dir, args).ok().map(|out| out.trim().to_owned())
}

fn command_ok(program: &str, args: &[&str], dir: &Path) -> bool {
    run(program, args, dir).is_ok()
}

fn gh_line(program: &str, dir: &Path, args: &[&str]) -> Option<String> {
    run(program, args, dir)
        .ok()
        .map(|out| out.trim().to_owned())
        .filter(|out| !out.is_empty() && out != "null")
}

fn run(program: &str, args: &[&str], dir: &Path) -> Result<String> {
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    let output =
        crate::subprocess::output(&mut command).with_context(|| format!("run {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commit stops itself well before the finish limit kills it.
    #[test]
    fn the_commit_budget_ends_before_the_finish_limit() {
        assert!(
            COMMIT_BUDGET + std::time::Duration::from_secs(30)
                <= tend::task_control::FINISH_LIMITS.timeout
        );
    }

    #[test]
    fn uncommitted_changes_say_how_to_commit_them() {
        let message = no_commits("task/t-1", "/tmp/a b", true, false);
        assert!(message.contains("not committed on task/t-1"));
        assert!(message.contains("git -C '/tmp/a b' status"));
        assert!(!message.contains("add -A"));
        assert!(no_commits("task/t-1", "/tmp/a", false, false).contains("Commit the changes first"));
        // With the commit offered, no shell command.
        let offered = no_commits("task/t-1", "/tmp/a", true, true);
        assert!(offered.contains("Commit them first") && !offered.contains("git -C"));
    }

    #[test]
    fn remote_urls_name_the_repository_gh_takes() {
        for (url, slug) in [
            ("https://github.com/Open330/tend.git", Some("Open330/tend")),
            ("https://github.com/Open330/tend", Some("Open330/tend")),
            ("git@github.com:Open330/tend.git", Some("Open330/tend")),
            (
                "ssh://git@github.com/Open330/tend.git",
                Some("Open330/tend"),
            ),
            (
                "https://ghe.example.com/team/app.git",
                Some("ghe.example.com/team/app"),
            ),
            ("/srv/git/app.git", None),
            ("https://github.com/only-owner", None),
            ("https://github.com/a/b/c", None),
            ("git@github.com:o/r;rm -rf.git", None),
        ] {
            assert_eq!(repo_slug(url).as_deref(), slug, "{url}");
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one repository walked through every refusal
    fn a_task_on_its_own_starting_branch_has_no_branch_to_open_a_pr_from() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "start",
        ]);
        let head = git(&["rev-parse", "HEAD"]);
        let path = tend::paths::canonicalize(repo).unwrap();
        let checkout = |branch: &str, base: &str, mode| WorkCheckout {
            mode,
            selected: path.display().to_string(),
            source: Some(path.display().to_string()),
            path: path.display().to_string(),
            branch: Some(branch.into()),
            base: Some(base.into()),
            base_commit: Some(head.clone()),
            start_snapshot: None,
        };
        let preview = || PrPreview {
            workspace_id: "app".into(),
            work_id: "TASK-1".into(),
            enabled: false,
            reason: None,
            path: None,
            branch: None,
            base: None,
            remote: None,
            remote_url: None,
            push_url: None,
            repo: None,
            incomplete_patch_confirmed: false,
            head_commit: None,
            commits: 0,
            uncommitted: false,
            existing_url: None,
            commit: None,
            title: String::new(),
            token: String::new(),
            fence: String::new(),
        };
        let tools = Tools { gh: "false".into() };
        // "Use this checkout" on main: main is the person's, not the task's.
        let mut seen = preview();
        let reason = inspect_pr(
            &checkout("main", "main", CheckoutMode::Checkout),
            &tools,
            &mut seen,
        )
        .unwrap_err();
        assert!(reason.contains("has no branch of its own"), "{reason}");
        // Its own branch, but no remote yet.
        git(&["checkout", "-q", "-b", "task/fix"]);
        let mut seen = preview();
        let reason = inspect_pr(
            &checkout("task/fix", "main", CheckoutMode::Checkout),
            &tools,
            &mut seen,
        )
        .unwrap_err();
        assert!(reason.contains("no Git remote"), "{reason}");
        // A remote, no commits since the start.
        git(&["remote", "add", "origin", "git@github.com:me/app.git"]);
        let mut seen = preview();
        let reason = inspect_pr(
            &checkout("task/fix", "main", CheckoutMode::Checkout),
            &tools,
            &mut seen,
        )
        .unwrap_err();
        assert!(reason.contains("no commits"), "{reason}");
        assert_eq!(seen.repo.as_deref(), Some("me/app"));
        // A commit, but no gh (`false` stands in for a missing one).
        git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "fix",
        ]);
        let mut seen = preview();
        let reason = inspect_pr(
            &checkout("task/fix", "main", CheckoutMode::Checkout),
            &tools,
            &mut seen,
        )
        .unwrap_err();
        assert!(reason.contains("GitHub CLI"), "{reason}");
        assert_eq!(seen.commits, 1);
        // The checkout moved to another branch.
        git(&["checkout", "-q", "main"]);
        let mut seen = preview();
        let reason = inspect_pr(
            &checkout("task/fix", "main", CheckoutMode::Checkout),
            &tools,
            &mut seen,
        )
        .unwrap_err();
        assert!(reason.contains("on main now"), "{reason}");
        // `true` stands in for gh: enabled, and nothing open yet.
        git(&["checkout", "-q", "task/fix"]);
        let mut seen = preview();
        inspect_pr(
            &checkout("task/fix", "main", CheckoutMode::Checkout),
            &Tools { gh: "true".into() },
            &mut seen,
        )
        .unwrap();
        assert_eq!(seen.base.as_deref(), Some("main"));
        assert_eq!(seen.remote.as_deref(), Some("origin"));
        assert!(seen.existing_url.is_none());
    }

    #[test]
    fn only_a_clean_tend_made_worktree_with_no_other_pane_in_it_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "start",
            ],
        );
        let tree = dir.path().join("tree");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task/x",
                tree.to_str().unwrap(),
            ],
        );
        let tree = tend::paths::canonicalize(&tree).unwrap();
        let agent = "/tmp/tmux-1/default:%1".to_owned();
        let panes = vec![(agent.clone(), tree.clone())];
        // Clean, tend's, only its own agent in it: removed.
        assert_eq!(
            worktree_blocker(&tree, true, std::slice::from_ref(&agent), Ok(&panes)),
            None
        );
        // Not tend's.
        assert!(
            worktree_blocker(&tree, false, std::slice::from_ref(&agent), Ok(&panes))
                .unwrap()
                .contains("no receipt")
        );
        // A pane a person opened in it.
        // On another server, the same id or not.
        let theirs = vec![("/tmp/tmux-1/other:%9".to_owned(), tree.join("."))];
        assert!(
            worktree_blocker(&tree, true, std::slice::from_ref(&agent), Ok(&theirs))
                .unwrap()
                .contains("%9")
        );
        // A tmux server that could not be listed: it stays.
        assert!(worktree_blocker(
            &tree,
            true,
            std::slice::from_ref(&agent),
            Err("permission denied")
        )
        .unwrap()
        .contains("every tmux server"));
        // An untracked file makes it dirty.
        std::fs::write(tree.join("notes.txt"), "keep me").unwrap();
        assert!(
            worktree_blocker(&tree, true, std::slice::from_ref(&agent), Ok(&panes))
                .unwrap()
                .contains("not committed")
        );
    }

    fn agent_row(session: &str, pane: &str, cwd: &Path, state: tend::AgentState) -> tend::Agent {
        agent_on(session, pane, "/tmp/tmux-1/default", cwd, state)
    }

    fn agent_on(
        session: &str,
        pane: &str,
        socket: &str,
        cwd: &Path,
        state: tend::AgentState,
    ) -> tend::Agent {
        serde_json::from_value(serde_json::json!({
            "kind": "claude_code",
            "session_id": session,
            "pane": pane,
            "tmux_socket": socket,
            "cwd": cwd,
            "state": state,
            "started_at": "2026-12-09T00:00:00Z",
            "last_activity_at": "2026-12-09T00:00:00Z",
            "state_entered_at": "2026-12-09T00:00:00Z",
        }))
        .unwrap()
    }

    /// An agent row with no `cwd`, placed in the worktree only through the
    /// pane inventory. It carries the short socket name tmux rows use, so it
    /// still matches a closing pane by endpoint.
    fn paneless_agent(session: &str, pane: &str, state: tend::AgentState) -> tend::Agent {
        serde_json::from_value(serde_json::json!({
            "kind": "claude_code",
            "session_id": session,
            "pane": pane,
            "tmux_socket": "default",
            "state": state,
            "started_at": "2026-12-09T00:00:00Z",
            "last_activity_at": "2026-12-09T00:00:00Z",
            "state_entered_at": "2026-12-09T00:00:00Z",
        }))
        .unwrap()
    }

    fn own_pane(pane: &str) -> OwnedPane {
        OwnedPane {
            pane: pane.to_owned(),
            agent: "claude".to_owned(),
            incarnation: "/tmp/tmux-1/default\t42".to_owned(),
        }
    }

    /// The inventory entry for the task's own `%1` pane, inside `tree`.
    fn own_inventory(tree: &Path) -> Vec<(String, PathBuf)> {
        vec![("/tmp/tmux-1/default:%1".to_owned(), tree.to_path_buf())]
    }

    /// The blocker over scripted snapshots and a per-poll pane inventory, and
    /// how many snapshots it read. `inv` is called with the poll index so a
    /// test can change the inventory between polls (to prove it is re-read).
    async fn read_blocker(
        tree: &Path,
        close: &[OwnedPane],
        inv: impl Fn(usize) -> Vec<(String, PathBuf)>,
        rows: Vec<Vec<tend::Agent>>,
        settle: std::time::Duration,
    ) -> (Option<String>, usize) {
        let mut rows = rows.into_iter();
        let mut reads = 0usize;
        let mut polls = 0usize;
        let reason = settled_worktree_blocker(
            |_timeout| {
                reads += 1;
                let next = rows.next().unwrap_or_default();
                async move { Ok(next) }
            },
            || {
                let at = polls;
                polls += 1;
                inv(at)
            },
            tree,
            close,
            |agent| agent.state == tend::AgentState::Idle,
            settle,
        )
        .await
        .unwrap();
        (reason, reads)
    }

    /// Right after Create PR the task's own agent can still read as not
    /// idle for a moment; Clean up waits for it instead of refusing, and
    /// never ignores it while it works.
    #[tokio::test]
    async fn clean_up_waits_for_the_tasks_own_agent_to_settle() {
        use tend::AgentState::{Idle, Working};
        let dir = tempfile::tempdir().unwrap();
        let tree = tend::paths::canonicalize(dir.path()).unwrap();
        let close = [own_pane("%1")];
        let inv = {
            let tree = tree.clone();
            move |_| own_inventory(&tree)
        };
        let settle = std::time::Duration::from_secs(5);

        // Its own agent still Working on the first read, Idle on the next:
        // no refusal.
        let (reason, reads) = read_blocker(
            &tree,
            &close,
            &inv,
            vec![
                vec![agent_row("own", "%1", &tree, Working)],
                vec![agent_row("own", "%1", &tree, Idle)],
            ],
            settle,
        )
        .await;
        assert_eq!(reason, None);
        assert_eq!(reads, 2);

        // Still working when the wait ends: named, not closed over.
        let (reason, _) = read_blocker(
            &tree,
            &close,
            &inv,
            vec![vec![agent_row("own", "%1", &tree, Working)]; 2],
            std::time::Duration::ZERO,
        )
        .await;
        assert_eq!(reason.as_deref(), Some(OWN_AGENT_BUSY));

        // Another agent (its own pane plus a foreign one) refuses at once.
        let inv_two = {
            let tree = tree.clone();
            move |_| {
                let mut panes = own_inventory(&tree);
                panes.push(("/tmp/tmux-1/default:%2".to_owned(), tree.clone()));
                panes
            }
        };
        let (reason, reads) = read_blocker(
            &tree,
            &close,
            &inv_two,
            vec![vec![
                agent_row("own", "%1", &tree, Idle),
                agent_row("theirs", "%2", &tree, Idle),
            ]],
            settle,
        )
        .await;
        assert_eq!(reason.as_deref(), Some(LIVE_AGENT));
        assert_eq!(reads, 1);
    }

    /// The own agent never settling: the wait ends at the deadline (it does
    /// not loop forever) and names the busy agent, and the whole wait stays
    /// within the deadline plus one poll/RPC budget — it never overruns by a
    /// stray snapshot or sleep.
    #[tokio::test]
    async fn an_own_agent_that_never_settles_times_out() {
        use tend::AgentState::Working;
        let dir = tempfile::tempdir().unwrap();
        let tree = tend::paths::canonicalize(dir.path()).unwrap();
        let close = [own_pane("%1")];
        let inv = {
            let tree = tree.clone();
            move |_| own_inventory(&tree)
        };
        let settle = std::time::Duration::from_millis(600);
        let started = std::time::Instant::now();
        let (reason, reads) = read_blocker(
            &tree,
            &close,
            &inv,
            vec![vec![agent_row("own", "%1", &tree, Working)]; 50],
            settle,
        )
        .await;
        assert_eq!(reason.as_deref(), Some(OWN_AGENT_BUSY));
        assert!(reads >= 2, "expected more than one poll, got {reads}");
        // Immediate snapshots here, so the only wall time is the poll sleeps.
        // The loop stops before a cycle that would cross the deadline, so the
        // total stays within the deadline plus one sleep.
        assert!(
            started.elapsed() <= settle + OWN_AGENT_POLL + std::time::Duration::from_millis(200),
            "the wait overran: {:?}",
            started.elapsed(),
        );
    }

    /// Pane-based detection, and that the inventory is re-read each poll: the
    /// own `%1` pane is absent from the first inventory (so the first poll
    /// sees no holder) and present on the next. The row carries no `cwd`; only
    /// the refreshed inventory places it in the worktree.
    #[tokio::test]
    async fn own_agent_is_found_through_the_refreshed_pane_inventory() {
        use tend::AgentState::Working;
        let dir = tempfile::tempdir().unwrap();
        let tree = tend::paths::canonicalize(dir.path()).unwrap();
        let close = [own_pane("%1")];
        let tree_for_inv = tree.clone();
        // Poll 0: empty inventory → Nobody holds → returns None immediately.
        // (A regression that ignored later inventories would still return
        // None here, so this half alone is weak; the next test half proves
        // the refresh by flipping the verdict.)
        let (reason, reads) = read_blocker(
            &tree,
            &close,
            |poll| {
                if poll == 0 {
                    Vec::new()
                } else {
                    own_inventory(&tree_for_inv)
                }
            },
            vec![vec![paneless_agent("own", "%1", Working)]],
            std::time::Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            reason, None,
            "no inventory pane in the tree yet: nobody holds"
        );
        assert_eq!(reads, 1);

        // Now the pane is in the inventory from the start: the own agent is
        // found there (no cwd on the row) and, Working, holds the tree, so the
        // wait runs. Second poll idle → clears.
        let tree_for_inv = tree.clone();
        let (reason, reads) = read_blocker(
            &tree,
            &close,
            move |_| own_inventory(&tree_for_inv),
            vec![
                vec![paneless_agent("own", "%1", Working)],
                vec![paneless_agent("own", "%1", tend::AgentState::Idle)],
            ],
            std::time::Duration::from_secs(5),
        )
        .await;
        assert_eq!(reason, None, "an idle own pane in the tree is closable");
        assert_eq!(reads, 2);
    }

    #[test]
    fn worktree_holder_tells_the_tasks_own_agent_from_others() {
        use tend::AgentState::{Idle, Stopped, WaitingInput, Working};
        let dir = tempfile::tempdir().unwrap();
        let tree = tend::paths::canonicalize(dir.path()).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let close = [own_pane("%1")];
        let mut inv = own_inventory(&tree);
        inv.push(("/tmp/tmux-1/default:%2".to_owned(), tree.clone()));
        inv.push((
            "/tmp/tmux-1/default:%3".to_owned(),
            elsewhere.path().to_path_buf(),
        ));
        let holder = |agents: &[tend::Agent]| {
            worktree_holder(agents, &tree, &inv, &close, |agent| {
                agent.state == tend::AgentState::Idle
            })
        };
        assert_eq!(
            holder(&[agent_row("own", "%1", &tree, Idle)]),
            Holder::Nobody
        );
        for state in [Working, WaitingInput] {
            assert_eq!(
                holder(&[agent_row("own", "%1", &tree, state)]),
                Holder::OwnAgent
            );
        }
        assert_eq!(
            holder(&[
                agent_row("own", "%1", &tree, Working),
                agent_row("theirs", "%2", &tree, Idle),
            ]),
            Holder::Other
        );
        assert_eq!(
            holder(&[
                agent_row("theirs", "%2", &tree, Stopped),
                agent_row("away", "%3", elsewhere.path(), Working),
            ]),
            Holder::Nobody
        );
    }

    /// The decisive case the round-2 review named: a FOREIGN Working `%1` on
    /// another server shares `default:%1` with the task's own, intact `%1`.
    /// The classifier must not let the look-alike pass as own (which would
    /// make Clean up wait on it) — its inventory pane is not one of the
    /// closing panes, so it is Foreign and refuses at once. An own idle `%1`
    /// alongside it is NOT ignored while a foreign row holds the tree.
    #[test]
    fn a_foreign_lookalike_pane_is_never_treated_as_own() {
        use tend::AgentState::{Idle, Working};
        let dir = tempfile::tempdir().unwrap();
        let tree = tend::paths::canonicalize(dir.path()).unwrap();
        let close = [own_pane("%1")]; // own is /tmp/tmux-1/default:%1
        let mut inv = own_inventory(&tree);
        // A different server, same basename and pane id, inside the tree.
        inv.push(("/tmp/tmux-2/default:%1".to_owned(), tree.clone()));
        let classify = |socket: &str, state| {
            classify_agent(
                &agent_on("x", "%1", socket, Path::new("/elsewhere"), state),
                &tree,
                &inv,
                &close,
            )
        };
        // A row whose short socket is `default` resolves to BOTH inventory
        // panes inside the tree; one is foreign, so it is not provably own.
        assert_eq!(classify("default", Working), AgentRole::Foreign);
        assert_eq!(classify("default", Idle), AgentRole::Foreign);
        // Remove the foreign look-alike: now the only match is the own pane.
        let only_own = own_inventory(&tree);
        assert_eq!(
            classify_agent(
                &agent_on("x", "%1", "default", Path::new("/elsewhere"), Working),
                &tree,
                &only_own,
                &close,
            ),
            AgentRole::Own,
        );
    }

    /// A row placed in the worktree only by its own `cwd` (bound to no pane in
    /// the inventory) can never be proven to be one of the task's panes, so it
    /// is Foreign — Clean up refuses rather than waiting on or killing it.
    #[test]
    fn a_cwd_only_row_is_foreign_not_own() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tend::paths::canonicalize(dir.path()).unwrap();
        let close = [own_pane("%1")];
        let row = agent_row("cwd-only", "%9", &tree, tend::AgentState::Working);
        assert_eq!(classify_agent(&row, &tree, &[], &close), AgentRole::Foreign);
    }

    /// The last state read before the kill (ordering: state read → identity
    /// check → kill). A non-idle row for the pane blocks the kill; an idle or
    /// stopped row does not. A pane with NO matching row — an empty or stale
    /// `by_pane`, e.g. the server restarted and reused `%1` — is not reported
    /// active here, because the identity check that runs AFTER this (same
    /// socket + pane pid + ownership) is what rejects a gone or reused pane.
    #[test]
    fn owned_pane_active_only_on_a_non_idle_matching_row() {
        use tend::AgentState::{Idle, Stopped, WaitingInput, Working};
        let tree = Path::new("/tmp");
        let owned = own_pane("%1"); // socket basename `default`, pane %1
        for state in [Working, WaitingInput, tend::AgentState::Starting] {
            assert!(
                owned_pane_is_active(&owned, &[agent_on("own", "%1", "default", tree, state)]),
                "{state:?} on the pane must block the kill",
            );
        }
        for state in [Idle, Stopped] {
            assert!(!owned_pane_is_active(
                &owned,
                &[agent_on("own", "%1", "default", tree, state)]
            ));
        }
        // No row for the pane: not "active" (the identity check handles a gone
        // or reused pane), even if some OTHER pane's row is busy.
        assert!(!owned_pane_is_active(&owned, &[]));
        assert!(!owned_pane_is_active(
            &owned,
            &[agent_on("other", "%2", "default", tree, Working)]
        ));
    }

    #[cfg(unix)]
    async fn accept_task(client: &Client, identity: &WorkIdentity, incomplete: bool) {
        use tend::review::{ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget};
        client
            .work_edit(
                identity,
                &tend::work::WorkEdit {
                    stage: Some(tend::work::WorkStage::Review),
                    ..tend::work::WorkEdit::default()
                },
            )
            .await
            .unwrap();
        let item = client
            .review_create(&NewReview {
                target: ReviewTarget::Work {
                    workspace: identity.workspace_id.clone(),
                    work: identity.work_id.clone(),
                    alias: None,
                    pipeline_generation: None,
                },
                summary: "Fixed".into(),
                anchor: None,
                idempotency_key: None,
                requested_by: ReviewActor {
                    kind: ActorKind::Agent,
                    label: None,
                },
                decision: None,
            })
            .await
            .unwrap();
        let person = ReviewActor {
            kind: ActorKind::User,
            label: None,
        };
        let action = if incomplete {
            let issue = item.patch_incomplete.as_deref().unwrap();
            assert!(
                issue.contains("Paths edited both before and during the task: 1"),
                "{issue}"
            );
            assert!(!issue.contains("private.txt"));
            assert!(client
                .review_dispose(&item.id, DispositionKind::Accepted, &person, None)
                .await
                .is_err());
            tend::review::ReviewAction::AcceptWithoutCompletePatch
        } else {
            tend::review::ReviewAction::Accepted
        };
        let recorded = client
            .review_dispose(&item.id, action, &person, None)
            .await
            .unwrap();
        let receipt = recorded.disposition.unwrap().accepted_patch.unwrap();
        assert_eq!(receipt.incomplete.is_some(), incomplete);
        assert_eq!(receipt.digest.is_none(), incomplete);
    }

    /// "Commit them as <title>": a task whose agent left its edits
    /// uncommitted. The preview offers exactly the task's files, a stale
    /// token commits nothing, the token commits them on the task's branch,
    /// and Create PR then has a commit to push.
    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one scratch repository, end to end
    async fn commit_them_commits_the_listed_task_files_then_create_pr_can_run() {
        let dir = tempfile::tempdir().unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let repo = dir.path().join("app");
        std::fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.email", "t@t"]);
        run(&repo, &["config", "user.name", "t"]);
        run(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("greet.txt"), "hi\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "start"]);
        run(
            &repo,
            &["remote", "add", "origin", "git@github.com:me/app.git"],
        );
        run(&repo, &["checkout", "-q", "-b", "task/greet"]);
        let base = run(&repo, &["rev-parse", "HEAD"]);
        let repo = tend::paths::canonicalize(&repo).unwrap();
        let path = repo.display().to_string();

        let socket = dir.path().join("tend.sock");
        let works = std::sync::Arc::new(tokio::sync::Mutex::new(
            tend::dashboard::work_store::WorkStore::memory(),
        ));
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_work_store(works.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let identity = WorkIdentity::new("app", "TASK-COMMIT");
        works
            .lock()
            .await
            .edit_as(
                identity.clone(),
                tend::work::WorkEdit {
                    title: Some("Greet in Korean".into()),
                    checkout: Some(WorkCheckout {
                        mode: CheckoutMode::Worktree,
                        selected: path.clone(),
                        source: Some(path.clone()),
                        path: path.clone(),
                        branch: Some("task/greet".into()),
                        base: Some("main".into()),
                        base_commit: Some(base.clone()),
                        start_snapshot: Some(base.clone()),
                    }),
                    ..tend::work::WorkEdit::default()
                },
                Some(&tend::work_verify::Declarer::Operator),
            )
            .await
            .unwrap();
        // The agent files its uncommitted edits, then the person accepts them.
        std::fs::write(repo.join("greet.txt"), "안녕\n").unwrap();
        std::fs::write(repo.join("ko.txt"), "ko\n").unwrap();
        accept_task(&client, &identity, false).await;
        let tools = Tools { gh: "true".into() };

        let preview = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert!(!preview.enabled);
        let reason = preview.reason.as_deref().unwrap();
        assert!(
            reason.contains("Commit them first") && !reason.contains("git -C"),
            "{reason}"
        );
        let offer = preview.commit.clone().unwrap();
        assert_eq!(offer.plan.message, "Greet in Korean");
        let files: Vec<_> = offer
            .plan
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(files, ["greet.txt", "ko.txt"]);
        assert!(!offer.token.is_empty());
        // The PR's token is not the commit's, and a stale one runs nothing.
        assert!(pr_commit_with(&client, &identity, &preview.token, &tools)
            .await
            .is_err());
        assert!(pr_commit_with(&client, &identity, "stale", &tools)
            .await
            .is_err());
        assert_eq!(run(&repo, &["rev-parse", "HEAD"]), base);
        // Another edit after the look: the listed plan no longer holds.
        std::fs::write(repo.join("more.txt"), "more\n").unwrap();
        assert!(pr_commit_with(&client, &identity, &offer.token, &tools)
            .await
            .is_err());
        std::fs::remove_file(repo.join("more.txt")).unwrap();

        let done = pr_commit_with(&client, &identity, &offer.token, &tools)
            .await
            .unwrap();
        assert_eq!(done.files, 2);
        assert_eq!(done.branch, "task/greet");
        assert_eq!(run(&repo, &["rev-parse", "task/greet"]), done.commit);
        assert_eq!(run(&repo, &["log", "-1", "--format=%s"]), "Greet in Korean");
        assert_eq!(run(&repo, &["status", "--porcelain"]), "");
        // Now Create PR has a commit to push.
        let after = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert!(after.enabled, "{:?}", after.reason);
        assert_eq!(after.commits, 1);
        assert!(after.commit.is_none());

        let _ = shutdown.send(());
        let _ = handle.await;
    }

    /// The whole Create PR: a task on its own branch, a remote whose fetch
    /// URL is GitHub's and whose push URL is a scratch bare repository, and
    /// a `gh` that records what it was asked. Preview, refuse a stale token,
    /// push, open, link; a second press finds the open PR.
    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one scratch repository, end to end
    async fn create_pr_pushes_the_previewed_branch_and_opens_the_pr() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let remote_dir = dir.path().join("remote.git");
        run(
            dir.path(),
            &["init", "-q", "--bare", remote_dir.to_str().unwrap()],
        );
        let repo = dir.path().join("app");
        std::fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        let commit = |message: &str| {
            run(
                &repo,
                &[
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "user.name=t",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    message,
                ],
            );
        };
        commit("start");
        let base = run(&repo, &["rev-parse", "HEAD"]);
        run(
            &repo,
            &["remote", "add", "origin", "git@github.com:me/app.git"],
        );
        run(
            &repo,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                remote_dir.to_str().unwrap(),
            ],
        );
        run(&repo, &["checkout", "-q", "-b", "task/fix"]);
        std::fs::write(repo.join("private.txt"), "dirty when the task began\n").unwrap();
        let start = git::snapshot(&repo, Some(&base)).unwrap();
        std::fs::write(repo.join("private.txt"), "the task edited it again\n").unwrap();
        run(&repo, &["add", "private.txt"]);
        commit("fix the login");
        // `gh`: `pr list` finds an open PR once `pr create` made one.
        let log = dir.path().join("gh.log");
        let made = dir.path().join("made");
        let gh = dir.path().join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{log}'\ncase \"$1 $2\" in\n  'pr create') touch '{made}'; echo https://github.com/me/app/pull/7 ;;\n  'pr list') [ -f '{made}' ] && echo https://github.com/me/app/pull/7 ;;\nesac\nexit 0\n",
                log = log.display(),
                made = made.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tools = Tools {
            gh: gh.display().to_string(),
        };

        let socket = dir.path().join("tend.sock");
        let works = std::sync::Arc::new(tokio::sync::Mutex::new(
            tend::dashboard::work_store::WorkStore::memory(),
        ));
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_work_store(works.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let identity = WorkIdentity::new("app", "TASK-7");
        let path = tend::paths::canonicalize(&repo)
            .unwrap()
            .display()
            .to_string();
        works
            .lock()
            .await
            .edit_as(
                identity.clone(),
                tend::work::WorkEdit {
                    title: Some("Fix the login".into()),
                    checkout: Some(WorkCheckout {
                        mode: CheckoutMode::Checkout,
                        selected: path.clone(),
                        source: Some(path.clone()),
                        path: path.clone(),
                        branch: Some("task/fix".into()),
                        base: Some("main".into()),
                        base_commit: Some(base),
                        start_snapshot: Some(start),
                    }),
                    ..tend::work::WorkEdit::default()
                },
                Some(&tend::work_verify::Declarer::Operator),
            )
            .await
            .unwrap();

        accept_task(&client, &identity, true).await;

        let preview = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert!(preview.enabled, "{:?}", preview.reason);
        assert_eq!(
            preview.remote_url.as_deref(),
            Some(remote_dir.to_str().unwrap()),
            "the push URL is shown"
        );
        assert_eq!(preview.repo.as_deref(), Some("me/app"));
        assert_eq!(preview.commits, 1);
        assert!(pr_create_with(&client, &identity, "stale", &tools)
            .await
            .is_err());
        assert!(!made.exists(), "a stale token runs nothing");
        // The branch moves after the preview: its token no longer holds.
        commit("one more");
        assert!(pr_create_with(&client, &identity, &preview.token, &tools)
            .await
            .is_err());
        assert!(!made.exists());
        let preview = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert_eq!(preview.commits, 2);

        let created = pr_create_with(&client, &identity, &preview.token, &tools)
            .await
            .unwrap();
        assert!(preview.incomplete_patch_confirmed && created.incomplete_patch_confirmed);
        assert!(created.created);
        assert_eq!(created.url, "https://github.com/me/app/pull/7");
        assert!(created.link_warning.is_none(), "{:?}", created.link_warning);
        // Pushed to the push URL, the branch as it was previewed.
        let pushed = run(&remote_dir, &["rev-parse", "refs/heads/task/fix"]);
        assert_eq!(Some(pushed), preview.head_commit);
        let asked = std::fs::read_to_string(&log).unwrap();
        assert!(asked.contains("The reviewer accepted an incomplete patch for result generation 1"));
        assert!(
            asked.contains(
                "pr create --repo me/app --head task/fix --base main --title Fix the login"
            ),
            "{asked}"
        );
        // Linked on the task.
        let record = works.lock().await.get(&identity).unwrap();
        assert!(record.external_items.iter().any(|item| item.url.as_deref()
            == Some("https://github.com/me/app/pull/7")
            && item.item_type.as_deref() == Some("pull_request")));
        // Again: the open PR, nothing pushed or opened twice.
        let again = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert_eq!(
            again.existing_url.as_deref(),
            Some("https://github.com/me/app/pull/7")
        );
        let reopened = pr_create_with(&client, &identity, &again.token, &tools)
            .await
            .unwrap();
        assert!(!reopened.created);
        assert_eq!(
            std::fs::read_to_string(&log)
                .unwrap()
                .matches("pr create")
                .count(),
            1
        );
        // A push URL that a rule would rewrite again: refused, since the
        // destination shown would not be where the push goes.
        let decoy = dir.path().join("decoy.git");
        let alias = "alias:app";
        let first = format!("url.{}.insteadOf", remote_dir.display());
        let second = format!("url.{}.insteadOf", decoy.display());
        run(&repo, &["remote", "set-url", "--push", "origin", alias]);
        run(&repo, &["config", &first, alias]);
        run(
            &repo,
            &["config", &second, &remote_dir.display().to_string()],
        );
        let rewritten = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert!(!rewritten.enabled);
        assert!(rewritten.reason.unwrap().contains("insteadOf"));
        run(&repo, &["config", "--unset", &second]);
        run(&repo, &["config", "--unset", &first]);
        // A push-only rewrite of the push URL itself: `ls-remote --get-url`
        // does not see it, Git's push would. Refused too.
        let push_rule = format!("url.{}.pushInsteadOf", decoy.display());
        run(
            &repo,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                remote_dir.to_str().unwrap(),
            ],
        );
        run(
            &repo,
            &["config", &push_rule, &remote_dir.display().to_string()],
        );
        let push_only = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert!(!push_only.enabled, "a pushInsteadOf rule is a rewrite too");
        run(&repo, &["config", "--unset", &push_rule]);
        // A rule whose target has a space in it is still read as a rule.
        let spaced = dir.path().join("other repo.git");
        run(
            dir.path(),
            &["init", "-q", "--bare", spaced.to_str().unwrap()],
        );
        let spaced_rule = format!("url.{}.pushInsteadOf", spaced.display());
        run(
            &repo,
            &["config", &spaced_rule, &remote_dir.display().to_string()],
        );
        let spaced_preview = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert!(!spaced_preview.enabled, "a rule into a folder with a space");
        run(&repo, &["config", "--unset", &spaced_rule]);
        run(
            &repo,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                remote_dir.to_str().unwrap(),
            ],
        );
        // Two push URLs: no single destination to name.
        run(
            &repo,
            &[
                "remote",
                "set-url",
                "--add",
                "--push",
                "origin",
                "/elsewhere.git",
            ],
        );
        let two = pr_preview_with(&client, &identity, &tools).await.unwrap();
        assert!(!two.enabled);
        assert!(two.reason.unwrap().contains("pushes to 2 URLs"));
        let _ = shutdown.send(());
        handle.await.unwrap();
    }

    #[test]
    fn credentials_never_leave_a_url() {
        assert_eq!(
            redact("https://me:ghp_secret@github.com/me/app.git"),
            "https://github.com/me/app.git"
        );
        assert_eq!(
            redact("https://ghp_secret@github.com/me/app"),
            "https://github.com/me/app"
        );
        assert_eq!(
            redact("ssh://git@github.com/me/app.git"),
            "ssh://git@github.com/me/app.git"
        );
        assert_eq!(
            redact("git@github.com:me/app.git"),
            "git@github.com:me/app.git"
        );
        let error = scrub(
            "fatal: https://me:tok@ghe.example/x.git denied",
            "https://me:tok@ghe.example/x.git",
        );
        assert!(!error.contains("tok"), "{error}");
    }

    /// Clean up is offered only while the task's newest result is the one
    /// accepted and the task is still done: never after a reopen or a newer
    /// result, whatever an older preview said.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one task walked through the fence and the hold
    async fn clean_up_needs_the_current_accepted_result() {
        use tend::review::{ActorKind, DispositionKind, NewReview, ReviewActor, ReviewTarget};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("tend.sock");
        let works = std::sync::Arc::new(tokio::sync::Mutex::new(
            tend::dashboard::work_store::WorkStore::memory(),
        ));
        let server = tend::ipc::Server::new(socket.clone(), tend::Store::shared())
            .with_work_store(works.clone());
        let (shutdown, rx) = tokio::sync::broadcast::channel(1);
        let handle = tokio::spawn(async move { server.run(rx).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let client = Client::new(socket);
        let identity = WorkIdentity::new("app", "TASK-8");
        let edit = |stage| tend::work::WorkEdit {
            title: Some("Fix the login".into()),
            stage: Some(stage),
            ..tend::work::WorkEdit::default()
        };
        client
            .work_edit(&identity, &edit(tend::work::WorkStage::Review))
            .await
            .unwrap();
        let result = NewReview {
            target: ReviewTarget::Work {
                workspace: "app".into(),
                work: "TASK-8".into(),
                alias: None,
                pipeline_generation: None,
            },
            summary: "fixed".into(),
            anchor: None,
            idempotency_key: None,
            requested_by: ReviewActor {
                kind: ActorKind::Agent,
                label: None,
            },
            decision: None,
        };
        let item = client.review_create(&result).await.unwrap();
        let blocked = cleanup_preview(&client, &identity).await.unwrap();
        assert!(
            blocked.reason.is_some() && blocked.nothing,
            "nothing accepted yet"
        );
        let person = ReviewActor {
            kind: ActorKind::User,
            label: None,
        };
        client
            .review_dispose(&item.id, DispositionKind::Accepted, &person, None)
            .await
            .unwrap();
        // tendd holds the task for Clean up: no reopen meanwhile.
        let hold = client
            .work_hold(&identity, &item.id, std::time::Duration::from_secs(30))
            .await
            .unwrap();
        assert!(
            client
                .work_hold(&identity, &item.id, std::time::Duration::from_secs(30))
                .await
                .is_err(),
            "one hold at a time"
        );
        let refused = client
            .work_edit(&identity, &edit(tend::work::WorkStage::InProgress))
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("Clean up is running"),
            "{refused}"
        );
        let no_result = client.review_create(&result).await.unwrap_err();
        assert!(
            no_result.to_string().contains("Clean up is running"),
            "{no_result}"
        );
        client.work_hold_check(&identity, &hold).await.unwrap();
        client.work_release(&identity, &hold).await.unwrap();
        // A hold that lapses while Clean up is between steps: the next renew
        // (right before a kill or a removal) is refused.
        let brief = client
            .work_hold(&identity, &item.id, std::time::Duration::from_secs(1))
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        assert!(
            client.work_hold_check(&identity, &brief).await.is_err(),
            "lapsed"
        );
        assert!(
            client.work_hold_check(&identity, &hold).await.is_err(),
            "a released hold authorizes nothing"
        );
        // Reopened after the Accept: refused, and the old token with it.
        client
            .work_edit(&identity, &edit(tend::work::WorkStage::InProgress))
            .await
            .unwrap();
        let reopened = cleanup_preview(&client, &identity).await.unwrap();
        assert!(reopened.reason.unwrap().contains("reopened"));
        assert!(cleanup(&client, &identity, &reopened.token).await.is_err());
        // A newer result than the accepted one: refused too.
        client
            .work_edit(&identity, &edit(tend::work::WorkStage::Done))
            .await
            .unwrap();
        client.review_create(&result).await.unwrap();
        let newer = cleanup_preview(&client, &identity).await.unwrap();
        assert!(newer.reason.unwrap().contains("newest result"));
        assert!(
            client
                .work_hold(&identity, &item.id, std::time::Duration::from_secs(30))
                .await
                .is_err(),
            "tendd refuses a hold on a result that is not the newest"
        );
        let _ = shutdown.send(());
        handle.await.unwrap();
    }

    #[test]
    fn tokens_change_with_the_plan() {
        assert_eq!(token(&["a", "b"]), token(&["a", "b"]));
        assert_ne!(token(&["a", "b"]), token(&["ab", ""]));
        assert_ne!(token(&["%1"]), token(&["%1,%2"]));
    }
}
