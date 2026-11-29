//! `POST /api/tasks/{workspace}/{work}/pr|cleanup` (the operator) and the
//! same under `/api/device/` (a phone paired with `operate`): Create PR and
//! Clean up on an accepted task (C2-C). `{"dry_run": true}` answers the
//! preview with its `token`; `{"token": "…"}` does what that preview said,
//! re-checked when it runs (`tend_work::task_finish`). This host's tasks
//! only.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

use super::server::AppState;
use crate::task_control::FinishAction;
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
}

#[derive(Clone, Copy)]
pub(in crate::dashboard) enum Kind {
    Pr,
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
        (Kind::Pr, true) => FinishAction::PrPreview,
        (Kind::Pr, false) => FinishAction::Pr,
        (Kind::Cleanup, true) => FinishAction::CleanupPreview,
        (Kind::Cleanup, false) => FinishAction::Cleanup,
    };
    let identity = WorkIdentity::new(workspace, work);
    let token = if body.dry_run { None } else { body.token };
    let result = match &state.task_finish {
        Some(run) => run(action, identity.clone(), token).await,
        None => {
            crate::task_control::finish(
                action,
                &identity,
                token.as_deref(),
                state.tend_socket.as_deref(),
            )
            .await
        }
    };
    // A preview changes nothing and is not worth a ledger line; a push, a
    // PR and closed panes are.
    if !body.dry_run {
        super::decisions::audit(
            state.decision_audit.as_ref(),
            json!({
                "at": time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).ok(),
                "by": by, "account": account, "action": match kind { Kind::Pr => "task_pr", Kind::Cleanup => "task_cleanup" },
                "workspace": identity.workspace_id, "work": identity.work_id,
                "outcome": result.as_ref().map_or_else(Clone::clone, |_| "done".to_owned()),
            }),
        )
        .await;
    }
    match result {
        Ok(value) => Json(value).into_response(),
        Err(message) => {
            let status = if message.contains("changed since you looked") {
                StatusCode::CONFLICT
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            };
            (status, Json(json!({ "error": message }))).into_response()
        }
    }
}
