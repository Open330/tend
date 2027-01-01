//! `task_preview` / `task_start` over IPC (`task_start_v1`): tendd runs the
//! canonical `tend new --json` (docs/proposals/APPROACHABLE.md, Task
//! contract) as a child with its own socket pinned. This crate cannot link
//! `tend-work`, so the request is mirrored here field for field; the child
//! parses it back with the CLI's own flags.

use serde::{Deserialize, Serialize};

use crate::work::{WorkCheckout, WorkIdentity};
use crate::work_control::{self, WorkCommandLimits, WorkCommandOutput};

/// Daemons that serve `task_preview` and `task_start`.
pub const CAPABILITY: &str = "task_start_v1";
pub const FINISH_CAPABILITY: &str = "task_finish_v1";
pub const CHECKOUT_DECLARER_CAPABILITY: &str = "task_checkout_declarer_v1";

const TASK_CHILD_PARENT: &str = "TEND_TASK_START_PARENT_PID";

/// A daemon-launched `tend new` implements the task-start request locally.
/// This marker only prevents forwarding it again. It grants no IPC authority.
#[must_use]
pub fn is_task_start_child() -> bool {
    std::env::var(TASK_CHILD_PARENT)
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .is_some_and(|pid| {
            crate::adapters::proc_ancestry::parent_pid(std::process::id()) == Some(pid)
        })
}

pub(crate) async fn execute_local(
    args: &[String],
    socket: &std::path::Path,
) -> Result<WorkCommandOutput, work_control::WorkCommandError> {
    let mut command = tokio::process::Command::new(work_control::resolve_tend_binary());
    command
        .args(args)
        .env("TEND_SOCKET", socket)
        .env(TASK_CHILD_PARENT, std::process::id().to_string());
    work_control::run_bounded(command, args, None, LIMITS).await
}

/// A task start waits for the worktree and the agent's readiness: the same
/// bound as `work up`, which provisions worktrees too.
pub const LIMITS: WorkCommandLimits = WorkCommandLimits {
    timeout: work_control::WORK_UP_TIMEOUT,
    max_output_bytes: work_control::MAX_WORK_COMMAND_OUTPUT_BYTES,
};

/// The agents `tend new --agent` accepts.
const AGENTS: &[&str] = &["claude", "codex", "agy", "antigravity", "opencode"];
const MAX_PROMPT: usize = 16_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutChoice {
    #[default]
    Here,
    Worktree,
}

/// `tend_work::task_start::TaskStartRequest`, the same JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskStartRequest {
    pub prompt: String,
    pub selected: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default)]
    pub checkout: CheckoutChoice,
    #[serde(default)]
    pub shared_checkout: bool,
    #[serde(default)]
    pub bypass_permissions: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_head: Option<String>,
}

/// A start that failed, as `tend new --json` reported it: enough to open,
/// retry or clean up the exact task when it was saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct TaskStartFailure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<WorkIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<Box<WorkCheckout>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    pub message: String,
}

impl TaskStartFailure {
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            identity: None,
            checkout: None,
            pane: None,
            message: message.into(),
        }
    }
}

impl TaskStartRequest {
    /// Refuse what the child would refuse, before running it.
    pub fn validate(&self) -> Result<(), TaskStartFailure> {
        let bad = |message: &str| Err(TaskStartFailure::message(message));
        let prompt = self.prompt.trim();
        if prompt.is_empty() {
            return bad("enter a task prompt");
        }
        if prompt.len() > MAX_PROMPT {
            return bad("the task prompt is longer than 16000 bytes");
        }
        if !std::path::Path::new(&self.selected).is_absolute() || self.selected.contains('\0') {
            return bad("the project folder must be an absolute path");
        }
        if let Some(agent) = &self.agent {
            if !AGENTS.contains(&agent.as_str()) {
                return bad("unknown agent; use claude, codex, agy or opencode");
            }
        }
        if self.checkout == CheckoutChoice::Worktree && self.shared_checkout {
            return bad("a separate worktree and a shared checkout contradict");
        }
        if let Some(work) = &self.work_id {
            if work.is_empty()
                || work.len() > 64
                || work.starts_with('-')
                || !work
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
            {
                return bad("the task id is not a valid work id");
            }
        }
        if let Some(head) = &self.expect_head {
            if head.is_empty() || head.len() > 64 || !head.chars().all(|ch| ch.is_ascii_hexdigit())
            {
                return bad("expect_head must be a commit id");
            }
        }
        Ok(())
    }

    /// The `tend new` argv. The prompt follows `--`, so a flag-shaped prompt
    /// stays text.
    #[must_use]
    pub fn arguments(&self, dry_run: bool) -> Vec<String> {
        let mut args: Vec<String> = vec!["new".into(), "--json".into()];
        if dry_run {
            args.push("--dry-run".into());
        }
        args.extend(["--cwd".into(), self.selected.clone()]);
        if let Some(agent) = &self.agent {
            args.extend(["--agent".into(), agent.clone()]);
        }
        if self.checkout == CheckoutChoice::Worktree {
            args.push("--worktree".into());
        }
        if self.shared_checkout {
            args.push("--shared-checkout".into());
        }
        if self.bypass_permissions {
            args.push("--yes".into());
        }
        if let Some(work) = &self.work_id {
            args.extend(["--work-id".into(), work.clone()]);
        }
        if let Some(head) = &self.expect_head {
            args.extend(["--expect-head".into(), head.clone()]);
        }
        args.extend(["--".into(), self.prompt.clone()]);
        args
    }
}

/// Read a finished `tend new --json` child: the preview or result JSON, or
/// the structured failure it printed (else its last stderr line).
pub fn parse_output(output: &WorkCommandOutput) -> Result<serde_json::Value, TaskStartFailure> {
    let stdout: Option<serde_json::Value> = serde_json::from_str(output.stdout.trim()).ok();
    if output.exit_code == 0 {
        return stdout
            .filter(serde_json::Value::is_object)
            .ok_or_else(|| TaskStartFailure::message("tend new printed no JSON"));
    }
    if let Some(failure) = stdout
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(|error| serde_json::from_value::<TaskStartFailure>(error.clone()).ok())
    {
        return Err(failure);
    }
    let detail = output
        .stderr
        .trim()
        .lines()
        .next_back()
        .unwrap_or("tend new failed");
    Err(TaskStartFailure::message(
        detail.strip_prefix("Error: ").unwrap_or(detail),
    ))
}

/// What a person does with a task after accepting its result (C2-C), run
/// as `tend work pr|cleanup <workspace>/<work> --json` like a start is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishAction {
    /// Whether this host holds the task's Work record (`owner`) and the
    /// accepted result that closed it (`accepted`).
    Status,
    /// `tend work pr --dry-run`.
    PrPreview,
    /// `tend work pr --expect TOKEN`: push and `gh pr create`.
    Pr,
    /// `tend work pr --commit --expect TOKEN`: commit the task's
    /// uncommitted changes the PR preview listed.
    Commit,
    /// `tend work cleanup --dry-run`.
    CleanupPreview,
    /// `tend work cleanup --expect TOKEN`.
    Cleanup,
}

/// Bounds a push and `gh pr create` too.
pub const FINISH_LIMITS: WorkCommandLimits = WorkCommandLimits {
    timeout: std::time::Duration::from_secs(120),
    max_output_bytes: work_control::MAX_WORK_COMMAND_OUTPUT_BYTES,
};

impl FinishAction {
    /// The argv, or why the request is refused before anything runs.
    pub fn arguments(
        self,
        identity: &WorkIdentity,
        token: Option<&str>,
    ) -> Result<Vec<String>, String> {
        crate::work::validate_identity(identity)?;
        if identity.workspace_id.starts_with('-') {
            return Err("workspace id cannot start with '-'".into());
        }
        let command = match self {
            Self::Status => return Err("status does not run a finish command".into()),
            Self::PrPreview | Self::Pr | Self::Commit => "pr",
            Self::CleanupPreview | Self::Cleanup => "cleanup",
        };
        let mut args = vec![
            "work".to_owned(),
            command.to_owned(),
            format!("{}/{}", identity.workspace_id, identity.work_id),
            "--json".to_owned(),
        ];
        match (self, token) {
            (Self::PrPreview | Self::CleanupPreview, _) => args.push("--dry-run".into()),
            (Self::Pr | Self::Cleanup | Self::Commit, Some(token))
                if !token.is_empty()
                    && token.len() <= 64
                    && token.chars().all(|ch| ch.is_ascii_hexdigit()) =>
            {
                if self == Self::Commit {
                    args.push("--commit".into());
                }
                args.extend(["--expect".into(), token.to_owned()]);
            }
            (Self::Status, _) => unreachable!("status has no command"),
            (Self::Pr | Self::Cleanup | Self::Commit, _) => {
                return Err("pass the token the preview gave".into());
            }
        }
        Ok(args)
    }
}

impl FinishAction {
    #[must_use]
    pub fn confirms(self) -> bool {
        matches!(self, Self::Pr | Self::Cleanup | Self::Commit)
    }

    fn operation(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::PrPreview | Self::Pr => "pr",
            Self::Commit => "commit",
            Self::CleanupPreview | Self::Cleanup => "cleanup",
        }
    }
}

/// The Work is resolved by its owner. Relay callers also pin that owner's
/// node identity, which cannot be substituted by a different SSH endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishRequest {
    pub action: FinishAction,
    pub identity: WorkIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

pub const FINISH_RELAY_TIMEOUT: std::time::Duration = FINISH_LIMITS
    .timeout
    .saturating_add(std::time::Duration::from_secs(15));
pub const FINISH_CLIENT_TIMEOUT: std::time::Duration =
    FINISH_RELAY_TIMEOUT.saturating_add(std::time::Duration::from_secs(5));

/// Keep the underlying command's JSON shape. A confirmation always carries
/// a receipt, including when it could not be sent or the outcome is unknown.
#[must_use]
pub fn finish_failure(
    request: &FinishRequest,
    host: &str,
    state: &'static str,
    message: impl Into<String>,
) -> serde_json::Value {
    let mut answer = serde_json::json!({ "error": message.into() });
    if request.action.confirms() || request.action == FinishAction::Status {
        answer["receipt"] = finish_receipt(request, host, state);
    }
    answer
}

fn finish_receipt(request: &FinishRequest, host: &str, state: &str) -> serde_json::Value {
    serde_json::json!({
        "state": state, "host": host, "action": request.action.operation(),
        "workspace": request.identity.workspace_id, "work": request.identity.work_id,
    })
}

fn valid_inner_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

// This binds a preview to its destination. Authority comes from operate
// scope, and the owning command still checks its inner run/checkout token.
fn scoped_finish_token(
    request: &FinishRequest,
    node: &crate::NodeId,
    boot: &str,
    inner: &str,
) -> String {
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    for field in [
        node.as_str(),
        boot,
        &request.identity.workspace_id,
        &request.identity.work_id,
        request.action.operation(),
        inner,
    ] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field.as_bytes());
    }
    format!("{inner}.{:x}", digest.finalize())
}

fn unwrap_finish_token<'a>(
    request: &'a FinishRequest,
    node: &crate::NodeId,
    boot: &str,
) -> Option<&'a str> {
    let token = request.token.as_deref()?;
    let (inner, _) = token.split_once('.')?;
    (valid_inner_token(inner) && scoped_finish_token(request, node, boot, inner) == token)
        .then_some(inner)
}

/// Execute against the pinned owning daemon and bind previews to its node,
/// process, task, operation, and the command's run/checkout token.
pub(crate) async fn finish_owned(
    request: &FinishRequest,
    target: Option<&crate::NodeId>,
    socket: &std::path::Path,
) -> serde_json::Value {
    if let Err(error) = crate::work::validate_identity(&request.identity) {
        return finish_failure(request, "local", "refused", error);
    }
    let boot = crate::ipc::daemon_boot_id();
    let Some(path) = crate::paths::default_node_id_file() else {
        return finish_failure(
            request,
            "local",
            "refused",
            "This daemon has no node identity.",
        );
    };
    let node = match crate::fleet::load_or_create_node_id(&path) {
        Ok(node) => node,
        Err(err) => return finish_failure(request, "local", "refused", err.to_string()),
    };
    let host = node.as_str();
    if target.is_some_and(|target| *target != node) {
        return finish_failure(
            request,
            host,
            "refused",
            "This is not the task's owning host.",
        );
    }
    if request.action == FinishAction::Status {
        return finish_status(request, host, socket).await;
    }
    let inner = if request.action.confirms() {
        let Some(inner) = unwrap_finish_token(request, &node, boot) else {
            return finish_failure(
                request,
                host,
                "refused",
                "The task or owning host changed since you looked; check again.",
            );
        };
        Some(inner)
    } else {
        None
    };
    let args = match request.action.arguments(&request.identity, inner) {
        Ok(args) => args,
        Err(error) => return finish_failure(request, host, "refused", error),
    };
    let output = match work_control::execute_work_command(
        &work_control::resolve_tend_binary(),
        &args,
        None,
        Some(socket),
        FINISH_LIMITS,
    )
    .await
    {
        Ok(output) => output,
        Err(error @ work_control::WorkCommandError::Spawn(_)) => {
            return finish_failure(request, host, "refused", error.to_string());
        }
        Err(error) => {
            return finish_failure(
                request,
                host,
                "unknown",
                format!("{error}. Check the task on its owning host before trying again."),
            );
        }
    };
    if request.action == FinishAction::Pr {
        if let Some(error) = partial_pr_error(&output) {
            return finish_failure(request, host, "partial", error);
        }
    }
    match parse_output(&output) {
        Ok(mut answer) => {
            if request.action.confirms() {
                let partial = answer["worktree_kept"].is_string()
                    || answer["index_warning"].is_string()
                    || answer["skipped"]
                        .as_array()
                        .is_some_and(|skipped| !skipped.is_empty());
                answer["receipt"] =
                    finish_receipt(request, host, if partial { "partial" } else { "done" });
            } else {
                scope_preview(&mut answer, request, &node, boot, host);
            }
            answer
        }
        Err(error) => finish_failure(request, host, "refused", error.message),
    }
}

/// Bind a preview's tokens to this node, process, task and action.
fn scope_preview(
    answer: &mut serde_json::Value,
    request: &FinishRequest,
    node: &crate::NodeId,
    boot: &str,
    host: &str,
) {
    let Some(inner) = answer["token"]
        .as_str()
        .filter(|inner| valid_inner_token(inner))
        .map(str::to_owned)
    else {
        return;
    };
    answer["token"] = scoped_finish_token(request, node, boot, &inner).into();
    answer["host"] = host.into();
    // The commit Create PR offers is its own action, bound the same way: a
    // PR token never commits, nor the reverse.
    if let Some(inner) = answer["commit"]["token"]
        .as_str()
        .filter(|inner| valid_inner_token(inner))
        .map(str::to_owned)
    {
        let commit = FinishRequest {
            action: FinishAction::Commit,
            ..request.clone()
        };
        answer["commit"]["token"] = scoped_finish_token(&commit, node, boot, &inner).into();
    }
}

async fn finish_status(
    request: &FinishRequest,
    host: &str,
    socket: &std::path::Path,
) -> serde_json::Value {
    let show = match crate::ipc::Client::new(socket.to_path_buf())
        .work_record_show_newest(&request.identity, Some(1))
        .await
    {
        Ok(show) => show,
        Err(error) => return finish_failure(request, host, "refused", error.to_string()),
    };
    status_answer(&show)
}

/// `status`'s answer from the task's record: whether this daemon holds the
/// Work record (`owner`: the owning host a client may send Create PR and
/// Clean up to), and whether its newest result was accepted and closed it.
fn status_answer(show: &crate::ipc::WorkShow) -> serde_json::Value {
    use crate::review::{DispositionKind, ReviewTarget, WorkCloseState};

    let run = show.run.as_ref().map(|run| run.generation);
    let owner = show.record.is_some();
    let newest = show.reviews.last();
    let accepted = show.record.as_ref().is_some_and(|record| record.metadata.stage == crate::work::WorkStage::Done)
        && newest.is_some_and(|item| {
            matches!(&item.target, ReviewTarget::Work { pipeline_generation, .. } if *pipeline_generation == run)
                && item.disposition.as_ref().is_some_and(|disposition| disposition.kind == DispositionKind::Accepted)
                && item.work_close.as_ref().is_some_and(|close| close.state == WorkCloseState::Done)
        });
    let mut answer = serde_json::json!({ "accepted": accepted, "owner": owner });
    // The patch Accept bound (its digest and result generation), so the
    // finish row can name what Create PR will verify against.
    if let Some(bound) = newest
        .filter(|_| accepted)
        .and_then(|item| item.disposition.as_ref()?.accepted_patch.as_ref())
    {
        answer["accepted_patch"] = serde_json::json!(bound);
    }
    answer
}

// The CLI returns a structured error when the branch reached its remote
// before the subsequent GitHub operation failed.
fn partial_pr_error(output: &WorkCommandOutput) -> Option<String> {
    if output.exit_code == 0 {
        return None;
    }
    let reply: serde_json::Value = serde_json::from_str(output.stdout.trim()).ok()?;
    if reply["receipt"]["state"] != "partial" {
        return None;
    }
    reply["error"].as_str().map(str::to_owned)
}

/// The controller knows the action never reached the owning daemon.
#[must_use]
pub fn finish_offline(request: &FinishRequest, host: &str) -> serde_json::Value {
    finish_failure(
        request,
        host,
        "pending",
        format!("{host} is offline. Reconnect to finish this task."),
    )
}

/// Route to the owning host through Fleet. No other host is a fallback.
pub(crate) async fn finish_remote(
    fleet: Option<&crate::fleet::FleetRuntime>,
    host: &str,
    request: FinishRequest,
) -> serde_json::Value {
    use crate::fleet::{FleetHostState, FleetOperation, HostAccessMode};

    let Some(fleet) = fleet else {
        return finish_failure(&request, host, "refused", "Fleet is not enabled here.");
    };
    let Some(snapshot) = fleet
        .store
        .host_snapshot(host)
        .await
        .filter(|host| !host.local)
    else {
        return finish_failure(&request, host, "refused", format!("No Fleet host {host}."));
    };
    if request.action != FinishAction::Status && snapshot.mode != HostAccessMode::Control {
        return finish_failure(
            &request,
            host,
            "refused",
            format!("Ask an operator on {host}."),
        );
    }
    if !matches!(
        snapshot.state,
        FleetHostState::Online | FleetHostState::Degraded
    ) {
        return finish_offline(&request, host);
    }
    let Some(target) = snapshot.node_id.filter(|_| {
        snapshot
            .capabilities
            .iter()
            .any(|cap| cap == FINISH_CAPABILITY)
    }) else {
        return finish_failure(
            &request,
            host,
            "refused",
            format!("Update Tend on {host} to finish tasks from here."),
        );
    };
    match fleet.execute(host, FleetOperation::TaskFinish { request: request.clone(), target }, FINISH_RELAY_TIMEOUT).await {
        Ok(result) => match result.task_finish {
            Some(mut answer) => {
                if let Some(receipt) = answer.get_mut("receipt") {
                    receipt["host"] = host.into();
                }
                if let Some(destination) = answer.get_mut("host") {
                    *destination = host.into();
                }
                answer
            }
            None => finish_failure(&request, host, "unknown", format!("{host} returned no finish receipt. Check the task on {host} before trying again.")),
        },
        Err(error) => finish_failure(&request, host, "unknown", format!("Could not confirm the outcome on {host}: {error}. Check the task there before trying again.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_names_the_owner_only_where_the_work_record_is() {
        let show = |record: Option<serde_json::Value>| crate::ipc::WorkShow {
            record: record.map(|record| serde_json::from_value(record).unwrap()),
            run: None,
            reviews: Vec::new(),
            reviews_more: false,
            reviews_error: None,
        };
        // Another host that only runs a pane of the task holds no record.
        assert_eq!(
            status_answer(&show(None)),
            serde_json::json!({"accepted": false, "owner": false})
        );
        let record = serde_json::json!({
            "identity": {"workspace_id": "app", "work_id": "TASK-1"},
            "metadata": {"updated_at": "2026-12-01T00:00:00Z"},
            "created_at": "2026-12-01T00:00:00Z",
        });
        assert_eq!(
            status_answer(&show(Some(record))),
            serde_json::json!({"accepted": false, "owner": true})
        );
    }

    /// An accepted task names the patch Accept bound, for the finish row;
    /// a task not accepted names none.
    #[test]
    fn status_names_the_bound_patch_of_an_accepted_task() {
        let record = |stage: &str| {
            serde_json::from_value(serde_json::json!({
                "identity": {"workspace_id": "app", "work_id": "TASK-1"},
                "metadata": {"updated_at": "2026-12-01T00:00:00Z", "stage": stage},
                "created_at": "2026-12-01T00:00:00Z",
            }))
            .unwrap()
        };
        let item = |accepted: bool| {
            let mut item = serde_json::json!({
                "id": "rev-1",
                "target": {"kind": "work", "workspace": "app", "work": "TASK-1"},
                "generation": 2,
                "summary": "greeting.txt says hello",
                "requested_at": "2026-12-01T00:00:00Z",
                "requested_by": {"kind": "agent"},
            });
            if accepted {
                item["disposition"] = serde_json::json!({
                    "kind": "accepted",
                    "by": {"kind": "user"},
                    "at": "2026-12-01T00:01:00Z",
                    "accepted_patch": {"digest": "ab12cd34ef56ab12", "generation": 2, "checkout_digest": "ff00"},
                });
                item["work_close"] =
                    serde_json::json!({"state": "done", "at": "2026-12-01T00:01:00Z"});
            }
            serde_json::from_value(item).unwrap()
        };
        let show = |stage: &str, accepted: bool| crate::ipc::WorkShow {
            record: Some(record(stage)),
            run: None,
            reviews: vec![item(accepted)],
            reviews_more: false,
            reviews_error: None,
        };
        let answer = status_answer(&show("done", true));
        assert_eq!(answer["accepted"], true);
        assert_eq!(answer["accepted_patch"]["digest"], "ab12cd34ef56ab12");
        assert_eq!(answer["accepted_patch"]["generation"], 2);
        let open = status_answer(&show("review", false));
        assert_eq!(open, serde_json::json!({"accepted": false, "owner": true}));
    }

    fn request() -> TaskStartRequest {
        TaskStartRequest {
            prompt: "--flag-shaped prompt".into(),
            selected: crate::test_paths::abs("/src/app"),
            ..TaskStartRequest::default()
        }
    }

    /// A PR preview's commit token is bound to the commit action: it never
    /// opens a PR, and the PR token never commits.
    #[test]
    fn the_commit_token_is_its_own_action() {
        let node = crate::NodeId::generate();
        let task = WorkIdentity::new("app", "TASK-1");
        let request = |action| FinishRequest {
            action,
            identity: task.clone(),
            token: None,
        };
        let commit = scoped_finish_token(&request(FinishAction::Commit), &node, "boot", "00ff");
        let pr = scoped_finish_token(&request(FinishAction::Pr), &node, "boot", "00ff");
        assert_ne!(commit, pr);
        let sent = |action, token: &str| FinishRequest {
            token: Some(token.to_owned()),
            ..request(action)
        };
        assert_eq!(
            unwrap_finish_token(&sent(FinishAction::Commit, &commit), &node, "boot"),
            Some("00ff")
        );
        assert_eq!(
            unwrap_finish_token(&sent(FinishAction::Pr, &commit), &node, "boot"),
            None
        );
        assert_eq!(
            unwrap_finish_token(&sent(FinishAction::Commit, &pr), &node, "boot"),
            None
        );
    }

    #[test]
    fn finish_arguments_preview_or_carry_a_checked_token() {
        let task = WorkIdentity::new("app", "TASK-1");
        assert_eq!(
            FinishAction::PrPreview.arguments(&task, None).unwrap(),
            ["work", "pr", "app/TASK-1", "--json", "--dry-run"]
        );
        assert_eq!(
            FinishAction::Cleanup
                .arguments(&task, Some("00ff"))
                .unwrap(),
            [
                "work",
                "cleanup",
                "app/TASK-1",
                "--json",
                "--expect",
                "00ff"
            ]
        );
        assert_eq!(
            FinishAction::Commit.arguments(&task, Some("00ff")).unwrap(),
            [
                "work",
                "pr",
                "app/TASK-1",
                "--json",
                "--commit",
                "--expect",
                "00ff"
            ]
        );
        assert!(FinishAction::Commit.confirms());
        assert!(FinishAction::Commit.arguments(&task, None).is_err());
        assert!(FinishAction::Pr.arguments(&task, None).is_err());
        assert!(FinishAction::Pr.arguments(&task, Some("--force")).is_err());
        assert!(FinishAction::PrPreview
            .arguments(&WorkIdentity::new("-app", "TASK-1"), None)
            .is_err());
    }

    #[test]
    fn the_argv_keeps_the_prompt_literal_and_maps_every_field() {
        assert_eq!(
            request().arguments(true),
            [
                "new",
                "--json",
                "--dry-run",
                "--cwd",
                &crate::test_paths::abs("/src/app"),
                "--",
                "--flag-shaped prompt"
            ]
        );
        let full = TaskStartRequest {
            agent: Some("codex".into()),
            checkout: CheckoutChoice::Worktree,
            bypass_permissions: true,
            work_id: Some("TASK-FIX-1A2B3C4D".into()),
            expect_head: Some("abc123".into()),
            ..request()
        };
        assert_eq!(
            full.arguments(false),
            [
                "new",
                "--json",
                "--cwd",
                &crate::test_paths::abs("/src/app"),
                "--agent",
                "codex",
                "--worktree",
                "--yes",
                "--work-id",
                "TASK-FIX-1A2B3C4D",
                "--expect-head",
                "abc123",
                "--",
                "--flag-shaped prompt"
            ]
        );
    }

    #[test]
    fn validation_refuses_before_running_anything() {
        assert!(request().validate().is_ok());
        for bad in [
            TaskStartRequest {
                prompt: "  ".into(),
                ..request()
            },
            TaskStartRequest {
                selected: "relative".into(),
                ..request()
            },
            TaskStartRequest {
                agent: Some("bash".into()),
                ..request()
            },
            TaskStartRequest {
                work_id: Some("--rm".into()),
                ..request()
            },
            TaskStartRequest {
                expect_head: Some("HEAD~1".into()),
                ..request()
            },
            TaskStartRequest {
                checkout: CheckoutChoice::Worktree,
                shared_checkout: true,
                ..request()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn output_reads_the_result_the_structured_failure_or_stderr() {
        let out = |code, stdout: &str, stderr: &str| WorkCommandOutput {
            exit_code: code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        };
        let ok = parse_output(&out(
            0,
            r#"{"identity":{"workspace_id":"app","work_id":"T"}}"#,
            "",
        ))
        .unwrap();
        assert_eq!(ok["identity"]["work_id"], "T");
        let failure = parse_output(&out(
            1,
            r#"{"error":{"identity":{"workspace_id":"app","work_id":"T"},"pane":"%3","message":"launch failed"}}"#,
            "Error: launch failed",
        ))
        .unwrap_err();
        assert_eq!(failure.identity.unwrap().work_id, "T");
        assert_eq!(failure.pane.as_deref(), Some("%3"));
        let plain = parse_output(&out(2, "", "Error: enter a task prompt")).unwrap_err();
        assert_eq!(plain.message, "enter a task prompt");
        assert!(plain.identity.is_none());
    }
}
