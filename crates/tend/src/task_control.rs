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
    /// `tend work pr --dry-run`.
    PrPreview,
    /// `tend work pr --expect TOKEN`: push and `gh pr create`.
    Pr,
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
            Self::PrPreview | Self::Pr => "pr",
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
            (Self::Pr | Self::Cleanup, Some(token))
                if !token.is_empty()
                    && token.len() <= 64
                    && token.chars().all(|ch| ch.is_ascii_hexdigit()) =>
            {
                args.extend(["--expect".into(), token.to_owned()]);
            }
            (Self::Pr | Self::Cleanup, _) => {
                return Err("pass the token the preview gave".into());
            }
        }
        Ok(args)
    }
}

/// Run one [`FinishAction`] on this host with the `tend` next to tendd.
///
/// # Errors
/// The refusal or failure, in the child's words.
pub async fn finish(
    action: FinishAction,
    identity: &WorkIdentity,
    token: Option<&str>,
    socket: Option<&std::path::Path>,
) -> Result<serde_json::Value, String> {
    let args = action.arguments(identity, token)?;
    let output = work_control::execute_work_command(
        &work_control::resolve_tend_binary(),
        &args,
        None,
        socket,
        FINISH_LIMITS,
    )
    .await
    .map_err(|error| error.to_string())?;
    parse_output(&output).map_err(|failure| failure.message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> TaskStartRequest {
        TaskStartRequest {
            prompt: "--flag-shaped prompt".into(),
            selected: "/src/app".into(),
            ..TaskStartRequest::default()
        }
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
                "/src/app",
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
                "/src/app",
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
