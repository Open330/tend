//! `POST /api/tasks/{workspace}/{work}/pr|commit|cleanup` (the operator) and
//! the same under `/api/device/` (a phone paired with `operate`): Create PR,
//! its "Commit them as <title>" step, and Clean up on an accepted task
//! (C2-C, C5-D). `{"dry_run": true}` answers the preview with its `token`
//! (the PR preview's `commit.token` is the commit's; `commit` has no preview
//! of its own); `{"token": "…"}` does what that preview said,
//! re-checked when it runs (`tend_work::task_finish`). Fleet tasks are relayed to the owning daemon.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

use super::server::AppState;
use crate::task_control::{self, FinishAction, FinishRequest};
use crate::work::WorkIdentity;

/// Runs one finish action; tests replace the real one.
pub(in crate::dashboard) type FinishRunner = std::sync::Arc<
    dyn Fn(
            FinishAction,
            WorkIdentity,
            Option<String>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>,
        > + Send
        + Sync,
>;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::dashboard) struct FinishBody {
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    host: Option<String>,
}

#[derive(Clone, Copy)]
pub(in crate::dashboard) enum Kind {
    Pr,
    Commit,
    Cleanup,
}

pub(in crate::dashboard) async fn pr(
    state: State<AppState>,
    path: Path<(String, String)>,
    headers: HeaderMap,
    device: Option<Extension<super::devices::DeviceAuth>>,
    Json(body): Json<FinishBody>,
) -> Response {
    handle(state, path, &headers, device, body, Kind::Pr).await
}

pub(in crate::dashboard) async fn commit(
    state: State<AppState>,
    path: Path<(String, String)>,
    headers: HeaderMap,
    device: Option<Extension<super::devices::DeviceAuth>>,
    Json(body): Json<FinishBody>,
) -> Response {
    handle(state, path, &headers, device, body, Kind::Commit).await
}

pub(in crate::dashboard) async fn cleanup(
    state: State<AppState>,
    path: Path<(String, String)>,
    headers: HeaderMap,
    device: Option<Extension<super::devices::DeviceAuth>>,
    Json(body): Json<FinishBody>,
) -> Response {
    handle(state, path, &headers, device, body, Kind::Cleanup).await
}

async fn handle(
    State(state): State<AppState>,
    Path((workspace, work)): Path<(String, String)>,
    headers: &HeaderMap,
    device: Option<Extension<super::devices::DeviceAuth>>,
    body: FinishBody,
    kind: Kind,
) -> Response {
    let (by, account) = super::decisions::operator_identity(&state, headers, device.as_deref());
    let action = match (kind, body.dry_run) {
        (Kind::Pr | Kind::Commit, true) => FinishAction::PrPreview,
        (Kind::Pr, false) => FinishAction::Pr,
        (Kind::Commit, false) => FinishAction::Commit,
        (Kind::Cleanup, true) => FinishAction::CleanupPreview,
        (Kind::Cleanup, false) => FinishAction::Cleanup,
    };
    let request = FinishRequest {
        action,
        identity: WorkIdentity::new(workspace, work),
        token: body.token.filter(|_| !body.dry_run),
    };
    let host = body.host.as_deref();
    let result = match (host, &state.task_finish) {
        (Some(host), _) => {
            task_control::finish_remote(state.fleet.as_ref(), host, request.clone()).await
        }
        (None, Some(run)) => {
            match run(action, request.identity.clone(), request.token.clone()).await {
                Ok(value) => value,
                Err(error) => task_control::finish_failure(&request, "local", "refused", error),
            }
        }
        (None, None) => {
            let socket = state
                .tend_socket
                .clone()
                .unwrap_or_else(crate::paths::default_socket);
            match crate::ipc::Client::new(socket)
                .task_finish(&request, None)
                .await
            {
                Ok(answer) => answer,
                Err(error) => task_control::finish_failure(
                    &request,
                    "local",
                    "unknown",
                    format!("{error}. Check the task before trying again."),
                ),
            }
        }
    };
    if !body.dry_run {
        super::decisions::audit(
            state.decision_audit.as_ref(),
            json!({
                "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
                "by": by, "account": account, "action": match kind { Kind::Pr => "task_pr", Kind::Commit => "task_commit", Kind::Cleanup => "task_cleanup" },
                "workspace": request.identity.workspace_id, "work": request.identity.work_id, "host": host,
                "outcome": result["receipt"]["state"].as_str().unwrap_or("done"),
                "error": result.get("error"),
            }),
        )
        .await;
    }
    let status = match result["receipt"]["state"].as_str() {
        Some("pending" | "unknown") => StatusCode::SERVICE_UNAVAILABLE,
        _ if result["error"]
            .as_str()
            .is_some_and(|error| error.contains("changed since you looked")) =>
        {
            StatusCode::CONFLICT
        }
        _ if result.get("error").is_some() => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::OK,
    };
    (status, Json(result)).into_response()
}
