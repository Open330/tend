//! Start a task: one Work, one agent, in the checkout the person picked or in
//! its own worktree (docs/proposals/APPROACHABLE.md, Task contract). The CLI
//! (`tend new`), tendd (`task_start_v1`) and the dashboard call these; none
//! of them re-implements a step.

use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use tend::config::Config;
use tend::ipc::Client;
use tend::work::{CheckoutMode, WorkCheckout, WorkEdit, WorkIdentity, WorkRecord, WorkStage};

use crate::agent_launch::{
    self, AgentProgram, NotStarted, Placement, SplitDirection, StartRequest, StartResult,
};
use crate::task_checkout::{self as git, Inspect};
use crate::tmux_work;

/// Where the task runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutChoice {
    /// "Use this checkout": the folder the person picked.
    #[default]
    Here,
    /// "Use a separate worktree": a new branch from the checkout's `HEAD`.
    Worktree,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskStartRequest {
    pub prompt: String,
    /// The folder the person picked.
    pub selected: PathBuf,
    /// Explicit agent; else the configured default, else the only one
    /// installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentProgram>,
    #[serde(default)]
    pub checkout: CheckoutChoice,
    /// The person's yes to starting in a checkout another task is using.
    #[serde(default)]
    pub shared_checkout: bool,
    /// The person's yes to starting without the provider's permission
    /// prompts. Never on by itself.
    #[serde(default)]
    pub bypass_permissions: bool,
    /// A task id minted earlier ([`mint_id`]); the idempotency key. A retry
    /// with the same id and prompt returns the same task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    /// The preview's `head_commit`: refuse when the checkout moved since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_head: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BusyTask {
    pub workspace_id: String,
    pub work_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreePreview {
    /// Provisional: the id is minted at start.
    pub path: PathBuf,
    pub branch: String,
    pub base: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeBlocked {
    NotGit,
    Unborn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    Route,
    Fleet,
    /// No tmux on the host: a task's agent runs in a tmux pane.
    NoTmux,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocked {
    pub reason: BlockReason,
    pub message: String,
}

/// What a start would do. Reading it changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskPreview {
    pub selected: PathBuf,
    pub source: Option<PathBuf>,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub dirty: bool,
    pub busy_with: Vec<BusyTask>,
    pub recommend_worktree: bool,
    pub worktree: Option<WorktreePreview>,
    pub worktree_blocked: Option<WorktreeBlocked>,
    pub blocked: Option<Blocked>,
    pub agent: Option<AgentProgram>,
    /// What the agent's provider may ask on its first start in a folder,
    /// with the safe answer for each ("what you'll see next"). Tend never
    /// answers these itself.
    pub first_run: &'static [tend::worker_startup::FirstRunStep],
    /// The workspace the task would be in.
    pub workspace_id: String,
    /// The id this preview minted (or was given). Start with it
    /// (`work_id`) so routes match exactly what was previewed, and a retry
    /// after a failed launch resumes the same task.
    pub work_id: String,
}

#[derive(Debug, Serialize)]
pub struct TaskStartResult {
    pub identity: WorkIdentity,
    pub checkout: WorkCheckout,
    /// The launch, when this call started the agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<StartResult>,
    /// The task's agent pane: the new one, a kept one waiting for the
    /// person, or the one a retry found already running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// The agent stopped at startup for the person (a provider prompt).
    pub needs_you: bool,
    /// A retry found this task's agent already running; nothing started.
    pub reused: bool,
}

/// A start that failed after the task was saved: enough to open, retry or
/// clean up that exact task.
#[derive(Debug, Clone, Serialize)]
pub struct TaskStartFailure {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<WorkIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout: Option<WorkCheckout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    pub message: String,
    /// A fenced start ([`AttemptFence`]) found its attempt replaced before
    /// it admitted anything: nothing was started or reported.
    #[serde(skip)]
    pub superseded: bool,
}

/// What a Retry from a "did not start" item carries into the start: the
/// attempt's generation, and whether that attempt is still current. Checked
/// again once the checkout's start lock is held, and every report the start
/// makes names that generation, so a start that waited behind another one
/// never acts or reports for an attempt that has moved on.
#[derive(Clone)]
pub struct AttemptFence {
    pub generation: u64,
    pub current: std::sync::Arc<
        dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>> + Send + Sync,
    >,
}

impl std::fmt::Display for TaskStartFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TaskStartFailure {}

impl TaskStartFailure {
    fn plain(error: &anyhow::Error) -> Box<Self> {
        Box::new(Self {
            identity: None,
            checkout: None,
            pane: None,
            message: format!("{error:#}"),
            superseded: false,
        })
    }
}

/// What a start would do, without doing any of it.
pub async fn preview(
    request: &TaskStartRequest,
    client: &Client,
    config: &Config,
) -> Result<TaskPreview> {
    let found = git::inspect(&request.selected)?;
    let records = records(client).await;
    let probe = request
        .work_id
        .clone()
        .unwrap_or_else(|| mint_id(&request.prompt));
    let (workspace, blocked) = match resolve_workspace(config, &found, &probe, &records) {
        Ok(workspace) => (workspace, None),
        Err(blocked) => (String::new(), Some(blocked)),
    };
    // Said before Start, with the exact fix, rather than as a failed launch.
    // Windows starts in rmux, which the native-tmux lookup rejects by
    // design; only a native-tmux host is checked.
    let blocked =
        blocked.or_else(|| no_tmux_blocked(NATIVE_TMUX_HOST && !tend::tmux::tmux_installed()));
    let busy = busy_with(&found, &records, None)?;
    let worktree_blocked = worktree_blocked(&found);
    let worktree = match (&found.source, &found.head, worktree_blocked) {
        (Some(source), Some(_), None) => Some(WorktreePreview {
            path: found.within(&git::worktree_root(source, &probe)),
            branch: git::task_branch(&probe),
            base: found.base().unwrap_or_default(),
        }),
        _ => None,
    };
    let agent = resolve_agent(request.agent, config).ok();
    Ok(TaskPreview {
        recommend_worktree: !busy.is_empty() && worktree.is_some(),
        selected: found.selected.clone(),
        source: found.source.clone(),
        branch: found.branch.clone(),
        head_commit: found.head.clone(),
        dirty: found.dirty,
        busy_with: busy,
        worktree,
        worktree_blocked,
        blocked,
        agent,
        first_run: agent.map_or(&[], first_run_guide),
        workspace_id: workspace,
        work_id: probe,
    })
}

/// Where `tend new` runs when the person did not say: a separate worktree
/// when the folder is a clean checkout of the repository's default branch
/// (the agent's edits then land on a branch of their own, which Create PR
/// can open), else this checkout, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultCheckout {
    Worktree { base: String },
    Here { why: Option<String> },
}

/// [`DefaultCheckout`] for `selected`. Reads only.
///
/// # Errors
/// The folder cannot be read.
pub fn default_checkout(selected: &Path) -> Result<DefaultCheckout> {
    let found = git::inspect(selected)?;
    Ok(default_checkout_for(&found, |source, branch| {
        git::is_default_branch(source, branch)
    }))
}

fn default_checkout_for(
    found: &Inspect,
    is_default: impl FnOnce(&Path, &str) -> bool,
) -> DefaultCheckout {
    let (Some(source), Some(branch), None) =
        (&found.source, &found.branch, worktree_blocked(found))
    else {
        return DefaultCheckout::Here { why: None };
    };
    if !is_default(source, branch) {
        return DefaultCheckout::Here { why: None };
    }
    if found.dirty {
        return DefaultCheckout::Here {
            why: Some(format!(
                "Starting in this checkout on {branch}: it has uncommitted changes the agent may need. \
                 Pass --worktree to leave them behind."
            )),
        };
    }
    DefaultCheckout::Worktree {
        base: branch.clone(),
    }
}

/// The provider dialogs a first start of `agent` may show.
#[must_use]
pub fn first_run_guide(agent: AgentProgram) -> &'static [tend::worker_startup::FirstRunStep] {
    match agent {
        AgentProgram::Claude => {
            tend::worker_startup::first_run_guide(tend::event::AgentKind::ClaudeCode)
        }
        AgentProgram::Codex => tend::worker_startup::first_run_guide(tend::event::AgentKind::Codex),
        AgentProgram::Antigravity => {
            tend::worker_startup::first_run_guide(tend::event::AgentKind::Antigravity)
        }
        AgentProgram::Opencode => &[],
    }
}

/// Mint (or reuse) the task, provision its checkout, and start its agent.
/// A failure after the task is saved names it ([`TaskStartFailure`]).
///
/// The per-checkout lock is held from the busy check through the launch, so
/// a second start in the same checkout (or a retry of the same id) sees the
/// first one's agent.
///
/// A saved task whose agent never got a pane is put in the person's turn
/// (Retry, Edit draft, Discard: `start_failed_card_v1`); a start that runs
/// its agent closes that item.
pub async fn start(
    request: TaskStartRequest,
    client: &Client,
    config: &Config,
) -> Result<TaskStartResult, Box<TaskStartFailure>> {
    start_fenced(request, client, config, None).await
}

/// [`start`] for one attempt of a "did not start" item ([`AttemptFence`]).
pub async fn start_fenced(
    request: TaskStartRequest,
    client: &Client,
    config: &Config,
    fence: Option<AttemptFence>,
) -> Result<TaskStartResult, Box<TaskStartFailure>> {
    let replay = request.clone();
    let attempt = fence.as_ref().map(|fence| fence.generation);
    // The checkout's start lock, once admission takes it, is held until the
    // outcome is reported: starts of one checkout report in the order they
    // were admitted, so an older start's outcome never lands after a newer
    // one's.
    let mut held = None;
    let result = admit(request, client, config, fence.as_ref(), &mut held).await;
    match &result {
        Ok(started) => {
            let _ = client.start_settled(&started.identity, attempt).await;
        }
        Err(failed) if failed.superseded => {}
        Err(failed) => {
            if let (Some(identity), None) = (&failed.identity, &failed.pane) {
                let mut report = failure_report(identity, &replay, &failed.message);
                report.attempt = attempt;
                if let Err(error) = client.start_failed(&report).await {
                    tracing::debug!(%error, "could not put the failed start in the person's turn");
                }
            }
        }
    }
    drop(held);
    result
}

/// What tendd keeps to offer Retry: the same request, pinned to the saved
/// task's id, with nothing that would refuse a replay later.
fn failure_report(
    identity: &WorkIdentity,
    request: &TaskStartRequest,
    message: &str,
) -> tend::collaboration::start_failed::StartFailureReport {
    let replay = TaskStartRequest {
        work_id: Some(identity.work_id.clone()),
        expect_head: None,
        ..request.clone()
    };
    let title = clean_prompt(&request.prompt)
        .lines()
        .next()
        .map(|line| line.chars().take(60).collect::<String>());
    tend::collaboration::start_failed::StartFailureReport {
        identity: identity.clone(),
        title,
        message: message.to_owned(),
        request: serde_json::to_value(replay).unwrap_or_default(),
        attempt: None,
    }
}

#[allow(clippy::too_many_lines)] // lock, replay, busy check, provision, save, launch: one admission
async fn admit(
    request: TaskStartRequest,
    client: &Client,
    config: &Config,
    fence: Option<&AttemptFence>,
    held: &mut Option<git::StartLock>,
) -> Result<TaskStartResult, Box<TaskStartFailure>> {
    let plain = |error: anyhow::Error| TaskStartFailure::plain(&error);
    let prompt = clean_prompt(&request.prompt);
    if prompt.is_empty() {
        return Err(plain(anyhow::anyhow!("enter a task prompt")));
    }
    let requested_id = request
        .work_id
        .as_deref()
        .map(task_id)
        .transpose()
        .map_err(plain)?;
    let found = git::inspect(&request.selected).map_err(plain)?;
    *held = Some({
        let found = found.clone();
        tokio::task::spawn_blocking(move || git::lock(&found))
            .await
            .context("the start lock was interrupted")
            .and_then(|result| result)
            .map_err(plain)?
    });
    // Waited behind another start of this checkout: the attempt this one is
    // for may have started, or failed again, meanwhile.
    if let Some(fence) = fence {
        if !(fence.current)().await {
            let mut superseded = plain(anyhow::anyhow!(
                "this attempt was replaced by a newer start of the task; nothing was started"
            ));
            superseded.superseded = true;
            return Err(superseded);
        }
    }
    let records = client
        .work_backlog(None)
        .await
        .map_err(|error| plain(anyhow::Error::new(error).context("read the task list")))?;

    // A replay finds its saved task first, before anything is resolved
    // again: a moved HEAD or a changed route must not fork it.
    if let Some(work) = &requested_id {
        let saved: Vec<_> = records
            .iter()
            .filter(|record| record.identity.work_id == *work)
            .collect();
        match saved.as_slice() {
            [] => {}
            [record] => {
                return replay(
                    record, &records, prompt, &found, &request, held, client, config,
                )
                .await
            }
            _ => {
                return Err(plain(anyhow::anyhow!(
                    "task id {work} is used in more than one workspace; it cannot be resumed by id"
                )))
            }
        }
    }

    let agent = resolve_agent(request.agent, config).map_err(plain)?;
    if let Some(expected) = &request.expect_head {
        if found.head.as_deref() != Some(expected.as_str()) {
            return Err(plain(anyhow::anyhow!(
                "The checkout changed since you looked; check again"
            )));
        }
    }
    if request.checkout == CheckoutChoice::Worktree {
        match worktree_blocked(&found) {
            Some(WorktreeBlocked::NotGit) => {
                return Err(plain(anyhow::anyhow!(
                    "a separate worktree needs a Git checkout; {} is not one",
                    found.selected.display()
                )))
            }
            Some(WorktreeBlocked::Unborn) => {
                return Err(plain(anyhow::anyhow!(
                    "a separate worktree needs a first commit in {}",
                    found.selected.display()
                )))
            }
            None => {}
        }
    }
    let taken = |work: &str| records.iter().any(|record| record.identity.work_id == work);
    let work = match requested_id {
        Some(work) => work,
        // A fresh id that is somehow taken is minted again, never joined.
        None => std::iter::repeat_with(|| mint_id(prompt))
            .take(4)
            .find(|work| !taken(work))
            .ok_or_else(|| plain(anyhow::anyhow!("could not mint a free task id")))?,
    };
    let workspace = resolve_workspace(config, &found, &work, &records)
        .map_err(|blocked| plain(anyhow::anyhow!(blocked.message)))?;
    let identity = WorkIdentity::new(workspace.clone(), work.clone());

    if request.checkout == CheckoutChoice::Here && !request.shared_checkout {
        let busy = busy_with(&found, &records, Some(&identity)).map_err(plain)?;
        if let Some(other) = busy.first() {
            return Err(plain(anyhow::anyhow!(
                "another task ({}) is working in this checkout; use a separate worktree, or confirm starting here (--shared-checkout)",
                other.title.as_deref().unwrap_or(&other.work_id)
            )));
        }
    }

    let checkout = provision(&found, request.checkout, &workspace, &work).map_err(plain)?;
    let title: String = prompt
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(60)
        .collect();
    client
        .work_edit(
            &identity,
            &WorkEdit {
                title: Some(title),
                stage: Some(WorkStage::InProgress),
                cwd: Some(checkout.path.clone()),
                prompt: Some(prompt.to_owned()),
                checkout: Some(checkout.clone()),
                create_only: true,
                ..WorkEdit::default()
            },
        )
        .await
        .map_err(|error| {
            failure(
                &identity,
                &checkout,
                &anyhow::Error::new(error).context(format!("save task {}", identity.key())),
            )
        })?;
    // Only the creator pins the baseline: create-only succeeded, so a ref
    // already at this name is a leftover of an attempt that saved nothing.
    if let (Some(root), Some(snapshot)) = (&found.source, &checkout.start_snapshot) {
        git::pin(root, &git::snapshot_ref(&workspace, &work), snapshot)
            .map_err(|e| failure(&identity, &checkout, &e))?;
    }
    launch(identity, checkout, agent, &request, held, client, config).await
}

/// The same id again: the same prompt, folder and checkout mode, or a
/// refusal. A running agent is returned as it is; a saved task whose agent
/// never started (or has gone) is started again in its recorded place.
#[allow(clippy::too_many_arguments)] // one admission's inputs, passed through
async fn replay(
    record: &WorkRecord,
    records: &[WorkRecord],
    prompt: &str,
    found: &Inspect,
    request: &TaskStartRequest,
    held: &mut Option<git::StartLock>,
    client: &Client,
    config: &Config,
) -> Result<TaskStartResult, Box<TaskStartFailure>> {
    let refuse = |error: anyhow::Error| TaskStartFailure::plain(&error);
    let identity = record.identity.clone();
    let plan = record.plan.as_ref();
    let checkout = plan.and_then(|plan| plan.checkout.clone());
    let wanted = match request.checkout {
        CheckoutChoice::Here => CheckoutMode::Checkout,
        CheckoutChoice::Worktree => CheckoutMode::Worktree,
    };
    let same = plan.and_then(|plan| plan.prompt.as_deref()) == Some(prompt)
        && checkout.as_ref().is_some_and(|checkout| {
            Path::new(&checkout.selected) == found.selected
                && checkout.mode == wanted
                && checkout.source.as_deref().map(Path::new) == found.source.as_deref()
        });
    let Some(checkout) = checkout.filter(|_| same) else {
        return Err(refuse(anyhow::anyhow!(
            "task {} already exists with a different prompt, folder or checkout",
            identity.work_id
        )));
    };
    reconcile_pending(&identity, &checkout)?;
    if let Some(pane) = live_pane(&identity).map_err(|e| failure(&identity, &checkout, &e))? {
        let needs_you = waiting_on_you(client, &pane).await;
        return Ok(TaskStartResult {
            identity,
            checkout,
            execution: None,
            pane: Some(pane),
            needs_you,
            reused: true,
        });
    }
    // Starting it again is a new start: the same admission as the first.
    let fail = |error: anyhow::Error| failure(&identity, &checkout, &error);
    if let Err(blocked) = resolve_workspace(config, found, &identity.work_id, records) {
        return Err(fail(anyhow::anyhow!(blocked.message)));
    }
    // It launches in the workspace it was saved in: that one's policy too.
    if let Some(blocked) = fleet_blocked(config, &[&identity.workspace_id]) {
        return Err(fail(anyhow::anyhow!(blocked.message)));
    }
    if checkout.mode == CheckoutMode::Checkout && !request.shared_checkout {
        let busy = busy_with(found, records, Some(&identity)).map_err(fail)?;
        if let Some(other) = busy.first() {
            return Err(fail(anyhow::anyhow!(
                "another task ({}) is working in this checkout; confirm starting here (--shared-checkout)",
                other.title.as_deref().unwrap_or(&other.work_id)
            )));
        }
    }
    let agent = resolve_agent(request.agent, config).map_err(fail)?;
    // In a worktree the agent runs in the directory verified inside it,
    // resolved once, so a symlink changed afterwards cannot move it.
    let run_in = if checkout.mode == CheckoutMode::Worktree {
        let dir = retry_worktree(found, &checkout, &identity.workspace_id, &identity.work_id)
            .map_err(fail)?;
        Some(utf8(&dir).map_err(fail)?)
    } else {
        None
    };
    // A save whose pin did not land (a crash, a Git error) is repaired.
    if let (Some(root), Some(snapshot)) = (&found.source, &checkout.start_snapshot) {
        git::pin(
            root,
            &git::snapshot_ref(&identity.workspace_id, &identity.work_id),
            snapshot,
        )
        .map_err(fail)?;
    }
    let checkout = match run_in {
        Some(path) => WorkCheckout { path, ..checkout },
        None => checkout,
    };
    launch(identity, checkout, agent, request, held, client, config).await
}

/// A start that died between marking its pane and recording its provider
/// left the pane pending. The caller holds the checkout's lock, so none of
/// them is in flight. Only positive evidence acts:
/// - still the placeholder: no agent ran; it is closed;
/// - running its own launch's line: that is the agent, recorded (and then
///   found as the live agent), never a second one;
/// - exited: nothing runs there; it is left as it is;
/// - anything else: left as it is, and this start starts nothing.
fn reconcile_pending(
    identity: &WorkIdentity,
    checkout: &WorkCheckout,
) -> Result<(), Box<TaskStartFailure>> {
    for pending in tmux_work::pending_panes(&identity.workspace_id, &identity.work_id)
        .map_err(|e| failure(identity, checkout, &e))?
    {
        match pending.state {
            tmux_work::PendingState::Placeholder => {
                tracing::info!(
                    pane = pending.pane,
                    work = identity.key(),
                    "closing a placeholder its start left behind"
                );
                tmux_work::cleanup_pane(&pending.pane);
            }
            tmux_work::PendingState::Provider => {
                tracing::info!(
                    pane = pending.pane,
                    work = identity.key(),
                    "recording an agent its start did not finish recording"
                );
                tmux_work::clear_pending(&pending.pane)
                    .map_err(|e| failure(identity, checkout, &e))?;
            }
            tmux_work::PendingState::Dead => {}
            tmux_work::PendingState::Unknown => {
                let mut unknown = failure(
                    identity,
                    checkout,
                    &anyhow::anyhow!(
                        "an earlier start of this task left pane {} in a state tend cannot verify; look at it before starting the task again",
                        pending.pane
                    ),
                );
                // Named, so the person is sent to that pane rather than
                // offered a Retry that could start a second agent.
                unknown.pane = Some(pending.pane);
                return Err(unknown);
            }
        }
    }
    Ok(())
}

/// Whether the agent on `pane` is waiting for the person right now.
async fn waiting_on_you(client: &Client, pane: &str) -> bool {
    use tend::event::AgentState;
    client.snapshot().await.is_ok_and(|agents| {
        agents.iter().any(|agent| {
            agent.pane.as_deref() == Some(pane)
                && matches!(
                    agent.state,
                    AgentState::WaitingInput | AgentState::WaitingChoice
                )
        })
    })
}

/// A caller-minted id: the `TASK-…` shape [`mint_id`] makes, nothing else.
fn task_id(raw: &str) -> Result<String> {
    let work = tmux_work::normalize_work_id(raw)?;
    let rest = work.strip_prefix("TASK-").unwrap_or_default();
    ensure!(
        !rest.is_empty()
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'-'),
        "a task id looks like TASK-FIX-LOGIN-1A2B3C4D, not {raw:?}"
    );
    Ok(work)
}

async fn launch(
    identity: WorkIdentity,
    checkout: WorkCheckout,
    agent: AgentProgram,
    request: &TaskStartRequest,
    held: &mut Option<git::StartLock>,
    client: &Client,
    config: &Config,
) -> Result<TaskStartResult, Box<TaskStartFailure>> {
    let prompt = clean_prompt(&request.prompt);
    let mut options = config.launch_options(agent.label(), None);
    if matches!(agent, AgentProgram::Claude | AgentProgram::Codex)
        && !options.iter().any(|arg| arg == "--")
    {
        // Treat the task as text even if it happens to be a flag or subcommand.
        options.push("--".into());
    }
    let start = StartRequest {
        creator: None,
        worker_spawn: None,
        bypass_permissions: request.bypass_permissions,
        purpose: tend::collaboration::LaunchPurpose::Primary,
        agent,
        options,
        placement: Placement::Pane,
        target: None,
        cwd: Some(PathBuf::from(&checkout.path)),
        prompt: Some(prompt.to_owned()),
        name: None,
        workspace: Some(identity.workspace_id.clone()),
        work: Some(identity.work_id.clone()),
        role: None,
        task: None,
        alias: None,
        generation: None,
        direction: SplitDirection::Auto,
        socket: client.socket().to_path_buf(),
        account: config.account_route(agent.label()),
    };
    // The lock goes with the launch: a caller that stops waiting does not
    // free the checkout while a pane may still be created. It comes back
    // for the outcome to be reported under it.
    let lock = held.take();
    let launched = tokio::task::spawn_blocking(move || {
        let launched = agent_launch::start(start);
        (launched, lock)
    })
    .await
    .context("task launch was interrupted")
    .and_then(|(launched, lock)| {
        *held = lock;
        launched
    });
    match launched {
        Ok(execution) => Ok(TaskStartResult {
            pane: Some(execution.pane.clone()),
            needs_you: execution
                .input_readiness
                .as_ref()
                .is_some_and(|report| report.state == tend::worker_startup::State::Blocked),
            execution: Some(execution),
            identity,
            checkout,
            reused: false,
        }),
        Err(error) => {
            let kept = agent_launch::not_started_in(&error).cloned();
            // Stopped at a startup prompt for the person: not a failure, the
            // task row opens there.
            if let Some(NotStarted {
                pane: Some(pane),
                waits_for_you: true,
                ..
            }) = &kept
            {
                return Ok(TaskStartResult {
                    identity,
                    checkout,
                    execution: None,
                    pane: Some(pane.clone()),
                    needs_you: true,
                    reused: false,
                });
            }
            let key = identity.key();
            let work = identity.work_id.clone();
            let mut failed = failure(
                &identity,
                &checkout,
                &error.context(format!(
                    "launch of saved task {key} failed; retry it with the same id, or inspect it with `tend work show {work}`"
                )),
            );
            failed.pane = kept.and_then(|kept| kept.pane);
            Err(failed)
        }
    }
}

fn failure(
    identity: &WorkIdentity,
    checkout: &WorkCheckout,
    error: &anyhow::Error,
) -> Box<TaskStartFailure> {
    Box::new(TaskStartFailure {
        identity: Some(identity.clone()),
        checkout: Some(checkout.clone()),
        pane: None,
        message: format!("{error:#}"),
        superseded: false,
    })
}

fn clean_prompt(prompt: &str) -> &str {
    prompt.trim()
}

/// Explicit, then `[mcp.guide] agent`, then the only installed provider.
pub fn resolve_agent(explicit: Option<AgentProgram>, config: &Config) -> Result<AgentProgram> {
    let agent = if let Some(agent) = explicit {
        agent
    } else if let Some(agent) = config.mcp.guide.agent.as_deref() {
        AgentProgram::parse(agent).map_err(anyhow::Error::msg)?
    } else {
        use clap::ValueEnum as _;
        let installed: Vec<_> = AgentProgram::value_variants()
            .iter()
            .copied()
            .filter(|agent| which::which(agent.label()).is_ok())
            .collect();
        match installed.as_slice() {
            [agent] => *agent,
            [] => bail!("no supported agent CLI is installed"),
            _ => bail!("several agent CLIs are installed; choose one with --agent"),
        }
    };
    ensure!(
        which::which(agent.label()).is_ok(),
        "{} was not found on PATH",
        agent.label()
    );
    Ok(agent)
}

/// `TASK-<STEM>-<8 hex>`: up to four ASCII words of the prompt.
#[must_use]
pub fn mint_id(prompt: &str) -> String {
    let words: Vec<_> = prompt
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(4)
        .collect();
    let stem = words.join("-").to_ascii_uppercase();
    let stem = stem.get(..25).unwrap_or(&stem).trim_end_matches('-');
    let random = uuid::Uuid::new_v4().simple().to_string()[..8].to_ascii_uppercase();
    if stem.is_empty() {
        format!("TASK-{random}")
    } else {
        format!("TASK-{stem}-{random}")
    }
}

fn worktree_blocked(found: &Inspect) -> Option<WorktreeBlocked> {
    match (&found.source, &found.head) {
        (None, _) => Some(WorktreeBlocked::NotGit),
        (Some(_), None) => Some(WorktreeBlocked::Unborn),
        _ => None,
    }
}

fn provision(
    found: &Inspect,
    choice: CheckoutChoice,
    workspace: &str,
    work: &str,
) -> Result<WorkCheckout> {
    let selected = utf8(&found.selected)?;
    let source = found.source.as_deref().map(utf8).transpose()?;
    match choice {
        CheckoutChoice::Here => {
            let start_snapshot = match &found.source {
                Some(root) => Some(git::snapshot(root, found.head.as_deref())?),
                None => None,
            };
            Ok(WorkCheckout {
                mode: CheckoutMode::Checkout,
                selected: selected.clone(),
                source,
                path: selected,
                branch: found.branch.clone(),
                base: found.branch.clone(),
                base_commit: found.head.clone(),
                start_snapshot,
            })
        }
        CheckoutChoice::Worktree => {
            let (Some(root), Some(head)) = (&found.source, &found.head) else {
                bail!("a separate worktree needs a Git checkout with a commit");
            };
            let made = git::ensure_worktree(
                root,
                &git::worktree_root(root, work),
                &git::task_branch(work),
                head,
                workspace,
                work,
            )?;
            Ok(WorkCheckout {
                mode: CheckoutMode::Worktree,
                selected,
                source,
                path: utf8(&found.within(&made.root))?,
                branch: Some(made.branch),
                base: found.base(),
                base_commit: Some(head.clone()),
                start_snapshot: Some(head.clone()),
            })
        }
    }
}

/// A retry of a worktree task whose agent never started: its worktree must
/// still be the one this task made.
fn retry_worktree(
    found: &Inspect,
    checkout: &WorkCheckout,
    workspace: &str,
    work: &str,
) -> Result<PathBuf> {
    let (Some(root), Some(base), Some(branch)) =
        (&found.source, &checkout.base_commit, &checkout.branch)
    else {
        bail!("this task's source checkout is gone or not a Git checkout any more");
    };
    // The worktree is this task's own (receipt, branch, base), and the
    // directory the agent will run in resolves, symlinks and all, inside it.
    let made = git::ensure_worktree(
        root,
        &git::worktree_root(root, work),
        branch,
        base,
        workspace,
        work,
    )?;
    let run_in = tend::paths::canonicalize(Path::new(&checkout.path))
        .with_context(|| format!("this task's folder {} is gone", checkout.path))?;
    ensure!(
        run_in.starts_with(&made.root)
            && git::toplevel(&run_in).as_deref() == Some(made.root.as_path()),
        "this task's folder {} is not inside its worktree {}",
        checkout.path,
        made.root.display()
    );
    Ok(run_in)
}

fn utf8(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .with_context(|| format!("{} must be UTF-8", path.display()))
}

async fn records(client: &Client) -> Vec<WorkRecord> {
    client.work_backlog(None).await.unwrap_or_default()
}

/// The pane of this task's agent, when one is running. A failed lookup is
/// an error, not "none": that would start a second agent.
fn live_pane(identity: &WorkIdentity) -> Result<Option<String>> {
    Ok(
        tmux_work::find_work_in(&identity.work_id, Some(&identity.workspace_id))?
            .and_then(|work| work.agents.first().map(|agent| agent.pane.clone())),
    )
}

/// Other Work with a live agent whose execution directory is in the same
/// Git checkout as `found`.
fn busy_with(
    found: &Inspect,
    records: &[WorkRecord],
    exclude: Option<&WorkIdentity>,
) -> Result<Vec<BusyTask>> {
    let Some(root) = &found.source else {
        return Ok(Vec::new());
    };
    let live = tmux_work::list_works()?;
    let mut busy = Vec::new();
    for work in live.into_iter().filter(|work| !work.agents.is_empty()) {
        let identity = WorkIdentity::new(work.workspace.clone(), work.work.clone());
        if exclude == Some(&identity) {
            continue;
        }
        let record = records.iter().find(|record| record.identity == identity);
        if record.is_some_and(|record| record.metadata.stage == WorkStage::Done) {
            continue;
        }
        let dir = record
            .and_then(|record| record.plan.as_ref())
            .and_then(|plan| {
                plan.checkout
                    .as_ref()
                    .map(|checkout| checkout.path.clone())
                    .or_else(|| plan.cwd.clone())
            })
            .map_or_else(|| work.cwd.clone(), PathBuf::from);
        if git::toplevel(&dir).as_ref() == Some(root) {
            busy.push(BusyTask {
                workspace_id: work.workspace,
                work_id: work.work,
                title: record.and_then(|record| record.metadata.title.clone()),
            });
        }
    }
    Ok(busy)
}

/// The task's workspace, or why a quick start may not place it.
fn resolve_workspace(
    config: &Config,
    found: &Inspect,
    work: &str,
    records: &[WorkRecord],
) -> Result<String, Blocked> {
    let root = found.source.as_deref().unwrap_or(&found.selected);
    let route_block = |message: &str| Blocked {
        reason: BlockReason::Route,
        message: message.to_owned(),
    };
    let route = tend::pipeline::select_route(&config.route, work)
        .map_err(|error| route_block(&error.to_string()))?;
    if route.is_some_and(|route| {
        route.cwd.is_some() || route.prepare.is_some() || route.worktree.is_some()
    }) {
        return Err(route_block(
            "a route assigns or provisions this task's checkout; use tend work up",
        ));
    }
    // A route that runs agents in, or makes worktrees of, a folder that
    // overlaps this checkout owns it, whatever ids it matches. Templates
    // are rendered for this id, as `work up` would.
    let vars = tend::pipeline::Vars::new()
        .set("id", work.to_ascii_lowercase())
        .set("work", work);
    let claims = |value: &str| {
        let rendered = vars.render(value);
        if rendered.trim().is_empty() || rendered.contains("{{") {
            return false;
        }
        let path = PathBuf::from(crate::work_up::expand_tilde(&rendered));
        // A folder that does not exist yet still names where it would be.
        let path = tend::paths::canonicalize(&path).unwrap_or(path);
        path.is_absolute() && (path.starts_with(root) || root.starts_with(&path))
    };
    if config.route.iter().any(|route| {
        route.cwd.as_deref().is_some_and(claims)
            || route
                .worktree
                .as_ref()
                .is_some_and(|tree| claims(&tree.repo))
    }) {
        return Err(route_block(
            "a route manages this checkout; use tend work up",
        ));
    }
    let derived = tmux_work::workspace_id_for_cwd(root).map_err(|e| route_block(&e.to_string()))?;
    let workspace = match route.and_then(|route| route.workspace.as_deref()) {
        // A templated workspace is rendered for this id, as `work up` does.
        Some(mapped) => {
            let rendered = vars.render(mapped);
            if rendered.contains("{{") || rendered.trim().is_empty() {
                return Err(route_block(
                    "this task's route names its workspace with values only tend work up has; use tend work up",
                ));
            }
            tmux_work::normalize_workspace_id(&rendered).map_err(|e| route_block(&e.to_string()))?
        }
        None => disambiguate(&derived, root, records),
    };
    if let Some(blocked) = fleet_blocked(config, &[&workspace, &derived]) {
        return Err(blocked);
    }
    Ok(workspace)
}

/// A Fleet orchestration policy for any of `workspaces` (by name, or by
/// the `repo` it places).
/// Hosts whose task agents run in native tmux (Windows uses rmux).
const NATIVE_TMUX_HOST: bool = !cfg!(windows);

/// What the Start box shows on a native-tmux host without tmux.
fn no_tmux_blocked(missing: bool) -> Option<Blocked> {
    missing.then(|| Blocked {
        reason: BlockReason::NoTmux,
        message: if cfg!(target_os = "macos") {
            "tmux is not installed on this host. Install it with `brew install tmux`, then look again."
        } else {
            "tmux is not installed on this host. Install tmux 3.x with the system package manager (for example `sudo apt install tmux`), then look again."
        }
        .to_owned(),
    })
}

fn fleet_blocked(config: &Config, workspaces: &[&str]) -> Option<Blocked> {
    let placed = config.orchestration.enabled
        && config
            .orchestration
            .workspaces
            .iter()
            .any(|(name, policy)| {
                workspaces.iter().any(|workspace| {
                    name.eq_ignore_ascii_case(workspace)
                        || policy.repo.eq_ignore_ascii_case(workspace)
                })
            });
    placed.then(|| Blocked {
        reason: BlockReason::Fleet,
        message: "this project has a Fleet placement policy; use tend work dispatch".into(),
    })
}

/// Another repo's tasks already use this name: add a short hash of the root.
fn disambiguate(derived: &str, root: &Path, records: &[WorkRecord]) -> String {
    let foreign = records.iter().any(|record| {
        record.identity.workspace_id == derived
            && record
                .plan
                .as_ref()
                .and_then(|plan| plan.checkout.as_ref())
                .and_then(|checkout| {
                    checkout
                        .source
                        .as_deref()
                        .or(Some(checkout.selected.as_str()))
                })
                .is_some_and(|source| Path::new(source) != root)
    });
    if !foreign {
        return derived.to_owned();
    }
    // FNV-1a: stable across Rust releases, so a root keeps its name.
    let hash = root
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{derived}-{:04x}", hash & 0xffff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tend::config::{RouteConfig, WorktreeConfig};

    fn plain(dir: &Path) -> Inspect {
        Inspect {
            selected: dir.to_path_buf(),
            ..Inspect::default()
        }
    }

    #[test]
    fn tend_new_defaults_to_a_worktree_only_on_a_clean_default_branch() {
        let found = |branch: Option<&str>, dirty: bool| Inspect {
            selected: PathBuf::from("/r"),
            source: Some(PathBuf::from("/r")),
            branch: branch.map(str::to_owned),
            head: Some("a".repeat(40)),
            dirty,
        };
        let main = |_: &Path, branch: &str| branch == "main";
        assert_eq!(
            default_checkout_for(&found(Some("main"), false), main),
            DefaultCheckout::Worktree {
                base: "main".into()
            }
        );
        // Another branch, a detached checkout: here, nothing to say.
        assert_eq!(
            default_checkout_for(&found(Some("feature"), false), main),
            DefaultCheckout::Here { why: None }
        );
        assert_eq!(
            default_checkout_for(&found(None, false), main),
            DefaultCheckout::Here { why: None }
        );
        // Uncommitted edits the agent may need: here, and why.
        let DefaultCheckout::Here { why: Some(why) } =
            default_checkout_for(&found(Some("main"), true), main)
        else {
            panic!("a dirty default branch stays here");
        };
        assert!(why.contains("--worktree"), "{why}");
        // No commit yet, or not Git: no worktree can be made.
        let unborn = Inspect {
            head: None,
            ..found(Some("main"), false)
        };
        assert_eq!(
            default_checkout_for(&unborn, main),
            DefaultCheckout::Here { why: None }
        );
        assert_eq!(
            default_checkout_for(&plain(Path::new("/r")), main),
            DefaultCheckout::Here { why: None }
        );
    }

    #[test]
    fn task_ids_are_readable_unique_and_safe_for_work_routes() {
        let one = mint_id("Fix the login redirect and add tests");
        let two = mint_id("Fix the login redirect and add tests");
        assert!(one.starts_with("TASK-FIX-THE-LOGIN-REDIRECT-"));
        assert_eq!(one.len(), "TASK-FIX-THE-LOGIN-REDIRECT-".len() + 8);
        assert_ne!(one, two);
        assert!(mint_id("배포 확인").starts_with("TASK-") && mint_id("배포 확인").len() == 13);
        for prompt in ["배포 확인", "Q task", &"a".repeat(100)] {
            let work = mint_id(prompt);
            assert!(work.len() <= 64);
            assert_eq!(tmux_work::normalize_work_id(&work).unwrap(), work);
            assert!(!tend::pipeline_run::is_queue_work_id(&work));
        }
    }

    #[test]
    fn a_matching_route_cannot_be_bypassed_by_a_local_checkout() {
        let cwd = Path::new("/src/project");
        for route in [
            RouteConfig {
                cwd: Some("/assigned/project".into()),
                ..Default::default()
            },
            RouteConfig {
                prepare: Some("prepare".into()),
                ..Default::default()
            },
            RouteConfig {
                worktree: Some(WorktreeConfig::default()),
                ..Default::default()
            },
        ] {
            let mut config = Config::default();
            config.route.push(RouteConfig {
                pattern: "^TASK-".into(),
                ..route
            });
            let blocked = resolve_workspace(&config, &plain(cwd), "TASK-ID", &[]).unwrap_err();
            assert_eq!(blocked.reason, BlockReason::Route);
            assert_eq!(
                resolve_workspace(&config, &plain(cwd), "OTHER-ID", &[]).unwrap(),
                "project"
            );
        }
    }

    #[test]
    fn a_route_that_manages_this_checkout_refuses_even_for_other_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = tend::paths::canonicalize(dir.path()).unwrap();
        let mut config = Config::default();
        config.route.push(RouteConfig {
            pattern: "^ENG-".into(),
            cwd: Some(root.display().to_string()),
            ..Default::default()
        });
        assert!(resolve_workspace(&config, &plain(&root), "TASK-ID", &[]).is_err());
    }

    #[test]
    fn a_route_owning_a_subfolder_or_a_templated_path_still_owns_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = tend::paths::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("svc")).unwrap();
        for cwd in [
            root.join("svc").display().to_string(),
            format!("{}/{{{{id}}}}", root.display()),
            format!("{}/new/{{{{work}}}}", root.display()),
        ] {
            let mut config = Config::default();
            config.route.push(RouteConfig {
                pattern: "^ENG-".into(),
                cwd: Some(cwd.clone()),
                ..Default::default()
            });
            assert!(
                resolve_workspace(&config, &plain(&root), "TASK-ID", &[]).is_err(),
                "{cwd}"
            );
        }
    }

    #[test]
    fn a_templated_route_workspace_is_rendered_and_its_fleet_policy_applies() {
        let cwd = Path::new("/src/project");
        let mut config = Config::default();
        config.route.push(RouteConfig {
            pattern: ".*".into(),
            workspace: Some("team-{{id}}".into()),
            ..Default::default()
        });
        let workspace = resolve_workspace(&config, &plain(cwd), "TASK-ID", &[]).unwrap();
        assert_eq!(
            workspace,
            tmux_work::normalize_workspace_id("team-task-id").unwrap()
        );
        config.orchestration.enabled = true;
        config
            .orchestration
            .workspaces
            .insert(workspace, tend::orchestration::WorkspacePolicy::default());
        assert!(resolve_workspace(&config, &plain(cwd), "TASK-ID", &[]).is_err());
    }

    #[test]
    fn caller_ids_must_have_the_task_shape() {
        assert_eq!(task_id("TASK-FIX-1A2B3C4D").unwrap(), "TASK-FIX-1A2B3C4D");
        for bad in ["ENG-12", "TASK-", "TASK-../x", "TASK-a b"] {
            assert!(task_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn local_start_respects_workspace_mapping_and_refuses_fleet_projects() {
        let cwd = Path::new("/src/project");
        let mut config = Config::default();
        config.route.push(RouteConfig {
            pattern: ".*".into(),
            workspace: Some("mapped".into()),
            ..Default::default()
        });
        assert_eq!(
            resolve_workspace(&config, &plain(cwd), "TASK-ID", &[]).unwrap(),
            "mapped"
        );
        config.orchestration.enabled = true;
        for workspace in ["mapped", "Project"] {
            config.orchestration.workspaces.insert(
                workspace.into(),
                tend::orchestration::WorkspacePolicy::default(),
            );
            let blocked = resolve_workspace(&config, &plain(cwd), "TASK-ID", &[]).unwrap_err();
            assert_eq!(blocked.reason, BlockReason::Fleet);
            config.orchestration.workspaces.clear();
        }
        config.orchestration.workspaces.insert(
            "remote".into(),
            tend::orchestration::WorkspacePolicy {
                repo: "project".into(),
                ..Default::default()
            },
        );
        assert!(resolve_workspace(&config, &plain(cwd), "TASK-ID", &[]).is_err());
    }

    #[test]
    fn a_workspace_name_taken_by_another_repo_gets_a_suffix() {
        let identity = WorkIdentity::new("project", "TASK-A");
        let other = std::env::temp_dir()
            .join("other/project")
            .display()
            .to_string();
        let record = WorkEdit {
            checkout: Some(WorkCheckout {
                selected: other.clone(),
                source: Some(other.clone()),
                path: other.clone(),
                ..WorkCheckout::default()
            }),
            ..WorkEdit::default()
        }
        .apply_as(
            &identity,
            None,
            time::OffsetDateTime::now_utc(),
            &tend::work_verify::Declarer::Operator,
        )
        .unwrap();
        let mine = disambiguate(
            "project",
            Path::new("/src/project"),
            std::slice::from_ref(&record),
        );
        assert!(mine.starts_with("project-") && mine.len() == "project-".len() + 4);
        assert_eq!(
            disambiguate("project", Path::new(&other), &[record]),
            "project"
        );
    }

    #[test]
    fn the_request_reads_the_contract_json() {
        let request: TaskStartRequest = serde_json::from_str(
            r#"{"prompt":"p","selected":"/x","agent":"codex","checkout":"worktree","shared_checkout":true,"bypass_permissions":true,"work_id":"TASK-P-1A2B3C4D","expect_head":"abc"}"#,
        )
        .unwrap();
        assert_eq!(request.checkout, CheckoutChoice::Worktree);
        assert_eq!(request.agent, Some(AgentProgram::Codex));
        let minimal: TaskStartRequest =
            serde_json::from_str(r#"{"prompt":"p","selected":"/x"}"#).unwrap();
        assert_eq!(minimal.checkout, CheckoutChoice::Here);
        assert!(!minimal.bypass_permissions && !minimal.shared_checkout);
    }

    #[test]
    fn a_host_without_tmux_is_blocked_before_start_with_the_fix() {
        assert_eq!(no_tmux_blocked(false), None);
        let blocked = no_tmux_blocked(true).unwrap();
        assert_eq!(blocked.reason, BlockReason::NoTmux);
        assert!(
            blocked.message.contains("install tmux")
                || blocked.message.contains("brew install tmux")
        );
        assert_eq!(serde_json::to_value(&blocked).unwrap()["reason"], "no_tmux");
    }

    /// Windows starts tasks in rmux, which the native-tmux lookup rejects:
    /// its preview never says tmux is missing.
    #[test]
    fn only_native_tmux_hosts_are_checked_for_tmux() {
        assert_eq!(NATIVE_TMUX_HOST, !cfg!(windows));
        if cfg!(windows) {
            assert_eq!(no_tmux_blocked(NATIVE_TMUX_HOST), None);
        }
    }

    /// A start reports its outcome while it still holds the checkout's start
    /// lock: starts of one checkout report in the order they were admitted,
    /// so an older start's failure can never land after a newer start of
    /// the task settled it (and reopen a false Your turn card), nor an older
    /// success close a newer failure's card.
    #[cfg(unix)]
    #[test]
    #[allow(clippy::too_many_lines)] // a stub tendd and the child that talks to it
    fn a_start_reports_its_outcome_before_it_frees_the_checkout() {
        use std::io::{BufRead, Write};
        use std::os::unix::net::UnixListener;
        const PROBE: &str = "TEND_TEST_REPORT_UNDER_LOCK";
        if let Some(root) = std::env::var_os(PROBE) {
            let root = PathBuf::from(root);
            // As the start resolves it (macOS: /var is /private/var).
            let selected = std::fs::canonicalize(root.join("project")).unwrap();
            let socket = root.join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let identity = WorkIdentity::new("project", "TASK-REPORT-1A2B3C4D");
            let checkout = WorkCheckout {
                mode: CheckoutMode::Checkout,
                selected: selected.to_string_lossy().into_owned(),
                source: None,
                path: selected.to_string_lossy().into_owned(),
                branch: None,
                base: None,
                base_commit: None,
                start_snapshot: None,
            };
            let record = serde_json::json!({
                "identity": identity,
                "metadata": {"stage": "in_progress", "updated_at": "2026-12-01T00:00:00Z"},
                "plan": {"prompt": "report it", "checkout": checkout},
                "created_at": "2026-12-01T00:00:00Z",
            });
            let observed = root.join("observed");
            let lock_dir = selected.clone();
            let seen = observed.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    // Each call says hello first, on the same connection.
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    writeln!(stream, "{}", serde_json::json!({"ok": true})).unwrap();
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        continue;
                    }
                    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let response = match request["kind"].as_str() {
                        Some("work_backlog") => {
                            serde_json::json!({"ok": true, "work_records": [record.clone()]})
                        }
                        Some(kind @ ("start_failed" | "start_settled")) => {
                            // Is the checkout still held by the start reporting?
                            let probe = std::fs::File::options()
                                .create(true)
                                .truncate(false)
                                .write(true)
                                .open(lock_dir.join("tend-task-start.lock"))
                                .unwrap();
                            let free = probe.try_lock().is_ok();
                            std::fs::write(&seen, format!("{kind} free={free}")).unwrap();
                            serde_json::json!({"ok": true})
                        }
                        _ => serde_json::json!({"ok": true}),
                    };
                    writeln!(stream, "{response}").unwrap();
                }
            });
            let request = TaskStartRequest {
                prompt: "report it".into(),
                selected: selected.clone(),
                agent: Some(AgentProgram::Claude),
                work_id: Some(identity.work_id.clone()),
                ..TaskStartRequest::default()
            };
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let outcome =
                runtime.block_on(start(request, &Client::new(socket), &Config::default()));
            // No agent CLI on PATH here: the saved task did not start.
            let failed = outcome.expect_err("no agent installed");
            assert!(
                failed.identity.is_some() && failed.pane.is_none(),
                "{}",
                failed.message
            );
            assert_eq!(
                std::fs::read_to_string(&observed).unwrap(),
                "start_failed free=false",
                "the failure was reported while the checkout was still held"
            );
            return;
        }
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("project")).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "task_start::tests::a_start_reports_its_outcome_before_it_frees_the_checkout",
                "--nocapture",
            ])
            .env(PROBE, root.path())
            .env("HOME", root.path())
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_STATE_HOME", root.path().join("state"))
            .env("TEND_CONFIG", root.path().join("config.toml"))
            // No tmux server answers here, and no agent CLI is on PATH.
            .env("TEND_TMUX_SOCKET", root.path().join("no-tmux.sock"))
            .env("PATH", "/usr/bin:/bin");
        for key in [
            "TMUX",
            "TMUX_PANE",
            "RMUX",
            "RMUX_PANE",
            "TEND_HOST",
            "TEND_HOSTS",
        ] {
            child.env_remove(key);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
