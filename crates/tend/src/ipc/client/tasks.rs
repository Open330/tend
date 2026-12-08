//! `task_preview` / `task_start` (`task_start_v1`, Task contract).

use super::{Client, RuntimeError, PROTOCOL_VERSION};
use crate::task_control::{TaskStartFailure, TaskStartRequest};

/// A task start waits for the worktree and the agent; the daemon bounds the
/// child at 90 s.
/// Past the daemon's own bound (`task_control::LIMITS`), so its answer,
/// not ours, ends the wait.
const TASK_CLIENT_TIMEOUT: std::time::Duration =
    crate::work_control::WORK_UP_TIMEOUT.saturating_add(std::time::Duration::from_secs(10));

impl Client {
    /// Check caller authority without provisioning a checkout or creating a Work.
    pub async fn task_start_needs_daemon(&self) -> Result<bool, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "task_start_needs_daemon",
        });
        let response = self.call_checked(&req).await?;
        serde_json::from_value(response["task_start_needs_daemon"].clone())
            .map_err(RuntimeError::Json)
    }

    /// What `tend new` would do, read on the daemon's host. The outer error
    /// is the transport; the inner one the daemon's refusal.
    pub async fn task_preview(
        &self,
        request: &TaskStartRequest,
    ) -> Result<Result<serde_json::Value, TaskStartFailure>, RuntimeError> {
        self.task_call("task_preview", request).await
    }

    /// Start a task with one agent on the daemon's host. A refusal after the
    /// task was saved carries its identity and checkout.
    pub async fn task_start(
        &self,
        request: &TaskStartRequest,
    ) -> Result<Result<serde_json::Value, TaskStartFailure>, RuntimeError> {
        self.task_call("task_start", request).await
    }

    /// Run a finish action through this daemon. The relay pins its node.
    pub async fn task_finish(
        &self,
        request: &crate::task_control::FinishRequest,
        target: Option<&crate::NodeId>,
    ) -> Result<serde_json::Value, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": "task_finish",
            "request": request,
            "target": target,
        });
        let response = self
            .call_with_timeout(&req, crate::task_control::FINISH_CLIENT_TIMEOUT)
            .await?;
        serde_json::from_value::<serde_json::Map<String, serde_json::Value>>(
            response["task_finish"].clone(),
        )
        .map(serde_json::Value::Object)
        .map_err(RuntimeError::Json)
    }

    async fn task_call(
        &self,
        kind: &str,
        request: &TaskStartRequest,
    ) -> Result<Result<serde_json::Value, TaskStartFailure>, RuntimeError> {
        let req = serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "kind": kind,
            "request": request,
        });
        let response = self.call_with_timeout(&req, TASK_CLIENT_TIMEOUT).await?;
        Ok(decode(kind, &response))
    }
}

fn decode(kind: &str, response: &serde_json::Value) -> Result<serde_json::Value, TaskStartFailure> {
    if response["ok"].as_bool().unwrap_or(false) {
        let value = &response[kind];
        // A success must carry its result; a bare `ok` is not one.
        return if value.is_object() {
            Ok(value.clone())
        } else {
            Err(TaskStartFailure::message(format!(
                "the daemon answered {kind} without a result"
            )))
        };
    }
    Err(
        serde_json::from_value(response["task_start_error"].clone()).unwrap_or_else(|_| {
            TaskStartFailure::message(response["error"].as_str().unwrap_or("task start failed"))
        }),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_bare_ok_without_its_result_is_not_a_success() {
        let bare = super::decode("task_start", &serde_json::json!({"ok": true}));
        assert!(bare.unwrap_err().message.contains("without a result"));
    }

    #[test]
    fn decode_reads_the_value_the_structured_failure_or_the_error() {
        let ok = super::decode(
            "task_start",
            &serde_json::json!({"ok": true, "task_start": {"pane": "%1"}}),
        );
        assert_eq!(ok.unwrap()["pane"], "%1");
        let saved = super::decode(
            "task_start",
            &serde_json::json!({"ok": false, "error": "launch failed", "task_start_error": {"pane": "%2", "message": "launch failed"}}),
        )
        .unwrap_err();
        assert_eq!(saved.pane.as_deref(), Some("%2"));
        // An older daemon answers with only an error string.
        let old = super::decode(
            "task_preview",
            &serde_json::json!({"ok": false, "error": "unknown request"}),
        )
        .unwrap_err();
        assert_eq!(old.message, "unknown request");
    }
}
