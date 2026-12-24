//! Browser and operate-device adapters for the daemon's local task launcher.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, LazyLock},
};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{devices, server::AppState};

#[derive(Clone, Serialize)]
pub struct TaskAgent {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Serialize)]
pub struct TaskAgents {
    pub agents: Vec<TaskAgent>,
    pub default_agent: Option<String>,
}

/// Local task launch is supplied by tendd, which links the shared Tend
/// Work launcher. The dashboard only authorizes and records the request.
pub type RunTask = Arc<
    dyn Fn(
            TaskInput,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = Result<Value, TaskRunError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct TaskReceipt {
    pub workspace_id: String,
    pub needs_you: bool,
}

pub struct TaskRunError {
    pub message: String,
    pub saved: Option<TaskReceipt>,
}

impl TaskRunError {
    pub fn refused(message: String) -> Self {
        Self {
            message,
            saved: None,
        }
    }
}

#[derive(Clone)]
pub struct TaskLauncher {
    pub agents: Arc<dyn Fn() -> TaskAgents + Send + Sync>,
    pub mint_id: fn(&str) -> String,
    /// Pass a reserved ID to start a task, or no ID to preview it.
    pub run: RunTask,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    pub host: Option<String>,
    pub project: String,
    pub agent: String,
    pub request: String,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub shared_checkout: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bypass_permissions: bool,
    pub expect_head: Option<String>,
    preview_receipt: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartBody {
    idempotency_key: uuid::Uuid,
    task: TaskInput,
    #[serde(default)]
    retry: bool,
}

// A preview ID can select an existing task on replay. Only accept IDs
// issued here, bound to the inputs that determine the task and its checkout.
static PREVIEW_KEY: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut key = [0; 32];
    key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key
});

fn preview_mac(task: &TaskInput, id: &str, head: Option<&str>) -> Hmac<sha2::Sha256> {
    let mut mac = Hmac::new_from_slice(&*PREVIEW_KEY).expect("HMAC accepts a 32-byte key");
    let fields = (
        &task.host,
        &task.project,
        &task.agent,
        task.request.trim(),
        id,
        head,
    );
    mac.update(&serde_json::to_vec(&fields).expect("task preview fields serialize"));
    mac
}

fn checked_preview_id(task: &TaskInput) -> Option<&str> {
    let (id, signature) = task.preview_receipt.as_deref()?.split_once('.')?;
    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    preview_mac(task, id, task.expect_head.as_deref())
        .verify_slice(&signature)
        .ok()?;
    Some(id)
}

fn work_id_for_start(launcher: &TaskLauncher, task: &TaskInput) -> Result<String, ()> {
    if task.preview_receipt.is_some() {
        checked_preview_id(task).map(str::to_owned).ok_or(())
    } else {
        Ok((launcher.mint_id)(task.request.trim()))
    }
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn launcher(state: &AppState) -> Result<&TaskLauncher, (StatusCode, &'static str)> {
    if !state.config.allow_work_start {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "Starting tasks is turned off on this dashboard.",
        ));
    }
    state.task_launcher.as_ref().ok_or((
        StatusCode::NOT_IMPLEMENTED,
        "Single-agent tasks are unavailable on this dashboard.",
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OptionsQuery {
    /// Find folders by name among all of this host's folders.
    #[serde(default)]
    q: Option<String>,
}

pub(super) async fn options(
    State(state): State<AppState>,
    Query(query): Query<OptionsQuery>,
) -> Response {
    let launcher = match launcher(&state) {
        Ok(launcher) => launcher,
        Err((status, message)) => return error(status, message),
    };
    let search = match devices::folder_search(query.q.as_deref()) {
        Ok(search) => search,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let Some((host, projects)) = devices::local_projects(&state, false).await else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The dashboard host is unavailable.",
        );
    };
    let agents = (launcher.agents)();
    let mut answer = json!({
        "host": host, "agents": agents.agents, "default_agent": agents.default_agent,
    });
    devices::list_projects(&mut answer, projects, search);
    Json(answer).into_response()
}

/// The launcher, once `task` may start: for a paired device (`device`), only
/// in a folder it may see.
async fn allowed<'a>(
    state: &'a AppState,
    task: &TaskInput,
    device: bool,
) -> Result<&'a TaskLauncher, (StatusCode, &'static str)> {
    let launcher = launcher(state)?;
    if task.request.trim().is_empty() || task.request.len() > 8192 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a task prompt up to 8192 bytes.",
        ));
    }
    let Some((host, projects)) = devices::local_projects(state, device).await else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "The dashboard host is unavailable.",
        ));
    };
    if task
        .host
        .as_ref()
        .is_some_and(|requested| *requested != host)
    {
        return Err((
            StatusCode::CONFLICT,
            "Choose the dashboard host for a single-agent task.",
        ));
    }
    if !projects.contains(&task.project) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a project listed on the dashboard host.",
        ));
    }
    if !(launcher.agents)()
        .agents
        .iter()
        .any(|agent| agent.id == task.agent)
    {
        return Err((StatusCode::BAD_REQUEST, "Choose an installed agent."));
    }
    Ok(launcher)
}

pub(super) async fn preview(
    State(state): State<AppState>,
    Json(task): Json<TaskInput>,
) -> Response {
    preview_task(&state, task, false).await
}

pub(super) async fn device_preview(
    State(state): State<AppState>,
    Json(task): Json<TaskInput>,
) -> Response {
    preview_task(&state, task, true).await
}

async fn preview_task(state: &AppState, task: TaskInput, device: bool) -> Response {
    let launcher = match allowed(state, &task, device).await {
        Ok(launcher) => launcher,
        Err((status, message)) => return error(status, message),
    };
    let result = (launcher.run)(task.clone(), None).await;
    match result {
        Ok(info) => Json(json!({
            "preview_receipt": info["work_id"].as_str().map(|id| {
                let mac = preview_mac(&task, id, info["head_commit"].as_str());
                format!("{id}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
            }),
            "base": info["worktree"]["base"], "source": info["source"],
            "blocked": info["blocked"], "head_commit": info["head_commit"],
            "recommend_worktree": info["recommend_worktree"], "dirty": info["dirty"],
            "busy": info["busy_with"].as_array().is_some_and(|tasks| !tasks.is_empty()),
            "busy_titles": info["busy_with"].as_array().into_iter().flatten()
                .filter_map(|task| task["title"].as_str()).take(3).collect::<Vec<_>>(),
            "worktree_blocked": info["worktree_blocked"],
            "first_run": info["first_run"],
        }))
        .into_response(),
        Err(failure) => error(StatusCode::BAD_REQUEST, failure.message),
    }
}

pub(super) async fn operator_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<StartBody>,
) -> Response {
    let (actor, credential) = super::decisions::operator_identity(&state, &headers, None);
    let audit = json!({ "actor": actor, "credential": credential });
    let person = super::turn_people::viewer(&state, &headers, None);
    start(
        state,
        devices::OPERATOR_START_ID,
        audit,
        body,
        person,
        false,
    )
    .await
}

pub(super) async fn device_start(
    State(state): State<AppState>,
    Extension(device): Extension<devices::DeviceAuth>,
    Json(body): Json<StartBody>,
) -> Response {
    let audit =
        json!({ "device": device.id, "name": device.name, "approved_by": device.approved_by });
    let person = super::turn_people::paired(&device.approved_by);
    start(state, &device.id, audit, body, person, true).await
}

async fn start(
    state: AppState,
    actor: &str,
    audit: Value,
    body: StartBody,
    person: Option<String>,
    device: bool,
) -> Response {
    use devices::Reservation;
    use sha2::{Digest, Sha256};

    let key = body.idempotency_key.to_string();
    // A typed domain prefix keeps quick tasks distinct from legacy teams,
    // which use an older fingerprint format in the same durable store.
    let mut hash = Sha256::new();
    hash.update(b"dashboard-task-v1");
    hash.update(serde_json::to_vec(&body.task).expect("TaskInput serializes"));
    let fingerprint = hash.finalize();
    let retry = match state.devices.find_start(actor, &key) {
        Some(start) if start.fingerprint != fingerprint.as_slice() => {
            return error(
                StatusCode::CONFLICT,
                "This request key was used for another task.",
            );
        }
        Some(start) if body.retry && start.state == "launch_failed" => Some(start),
        Some(start) => return devices::start_answer(&start),
        None if body.retry => {
            return error(
                StatusCode::CONFLICT,
                "This task start no longer has a receipt.",
            )
        }
        None => None,
    };
    let launcher = match allowed(&state, &body.task, device).await {
        Ok(launcher) => launcher.clone(),
        Err((status, message)) => return error(status, message),
    };
    let reserved = if let Some(original) = retry {
        state.devices.retry_task_start(&original)
    } else {
        let Ok(work) = work_id_for_start(&launcher, &body.task) else {
            return error(
                StatusCode::PRECONDITION_FAILED,
                "The task preview expired. Check the checkout and try again.",
            );
        };
        state
            .devices
            .reserve_start(actor, &key, &fingerprint, &work)
    };
    let reservation = match reserved {
        Ok(Reservation::New(start)) => start,
        Ok(Reservation::Replay(start)) => return devices::start_answer(&start),
        Ok(Reservation::Conflict) => {
            return error(
                StatusCode::CONFLICT,
                "This request key was used for another task.",
            )
        }
        Ok(Reservation::Busy) => {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "A task is already starting. Try again in a moment.",
            )
        }
        Err(err) => {
            tracing::warn!(%err, "task start could not be reserved");
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "The task start could not be recorded.",
            );
        }
    };

    // The durable reservation belongs to the server, even if the HTTP
    // client leaves before receiving the answer.
    let job = tokio::spawn(run_reserved(
        state.clone(),
        launcher,
        reservation,
        body.task,
        audit,
        person,
    ));
    match job.await {
        Ok(response) => response,
        Err(err) => {
            tracing::warn!(%err, "task launch interrupted");
            if let Some(start) = state
                .devices
                .find_start(actor, &key)
                .filter(|s| s.state == "reserved")
            {
                state.devices.finish_start_with_receipt(
                    actor,
                    &key,
                    "unknown",
                    Some("The launch was interrupted."),
                    start.task_receipt.as_ref(),
                );
            }
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Check Home for the task before trying again.",
            )
        }
    }
}

async fn run_reserved(
    state: AppState,
    launcher: TaskLauncher,
    reservation: devices::Start,
    task: TaskInput,
    audit: Value,
    person: Option<String>,
) -> Response {
    let actor = &reservation.device;
    let key = &reservation.key;
    let work = &reservation.work;
    let intent = json!({
        "action": "task_start_requested", "by": audit, "idempotency_key": key,
        "work": work, "project": task.project, "agent": task.agent, "worktree": task.worktree,
        "request_bytes": task.request.len(),
    });
    if !super::decisions::try_audit(state.decision_audit.as_ref(), intent).await {
        let detail = "The task start could not be audited.";
        if reservation.task_receipt.is_some() {
            state.devices.finish_start_with_receipt(
                actor,
                key,
                "launch_failed",
                Some(detail),
                reservation.task_receipt.as_ref(),
            );
            return devices::start_answer(&devices::Start {
                state: "launch_failed".into(),
                detail: Some(detail.into()),
                ..reservation
            });
        }
        state
            .devices
            .finish_start(actor, key, "refused", Some(detail));
        return error(StatusCode::SERVICE_UNAVAILABLE, detail);
    }

    let (end, detail, task_receipt) = match (launcher.run)(task, Some(work.clone())).await {
        Ok(result) if result["identity"]["work_id"].as_str() == Some(work) => {
            match result["identity"]["workspace_id"].as_str() {
                Some(workspace_id) => (
                    "started",
                    None,
                    Some(TaskReceipt {
                        workspace_id: workspace_id.into(),
                        needs_you: result["needs_you"] == true,
                    }),
                ),
                None => (
                    "unknown",
                    Some("The launch did not return a project identity.".into()),
                    None,
                ),
            }
        }
        Ok(_) => (
            "unknown",
            Some("The launch returned an unexpected task ID.".into()),
            None,
        ),
        Err(failure) if failure.saved.is_some() => {
            ("launch_failed", Some(failure.message), failure.saved)
        }
        Err(failure) => ("failed", Some(failure.message), None),
    };
    let task_receipt = task_receipt.or_else(|| reservation.task_receipt.clone());
    if let (Some(person), Some(receipt)) = (person, &task_receipt) {
        let identity = crate::work::WorkIdentity::new(&receipt.workspace_id, work);
        if let Err(error) = state
            .home_sources
            .people
            .record("", &identity, &person, true)
            .await
        {
            tracing::warn!(%error, "could not save task starter");
        }
    }
    let end = if end == "failed" && task_receipt.is_some() {
        "launch_failed"
    } else {
        end
    };
    state.devices.finish_start_with_receipt(
        actor,
        key,
        end,
        detail.as_deref(),
        task_receipt.as_ref(),
    );
    super::decisions::audit(
        state.decision_audit.as_ref(),
        json!({
            "action": "task_start_finished", "by": audit, "idempotency_key": key,
            "work": work, "state": end, "detail": detail, "task": task_receipt,
        }),
    )
    .await;
    devices::start_answer(&devices::Start {
        state: end.into(),
        detail,
        task_receipt,
        ..reservation
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_receipt_binds_the_task_id_prompt_and_head() {
        let mut task = TaskInput {
            host: Some("mini".into()),
            project: "/w/tend".into(),
            agent: "claude".into(),
            request: "Check the greeting".into(),
            worktree: false,
            shared_checkout: false,
            bypass_permissions: false,
            expect_head: Some("abc".into()),
            preview_receipt: None,
        };
        let id = "TASK-CHECK-THE-GREETING-12345678";
        let signature = preview_mac(&task, id, task.expect_head.as_deref())
            .finalize()
            .into_bytes();
        let encoded = URL_SAFE_NO_PAD.encode(signature);
        task.preview_receipt = Some(format!("{id}.{encoded}"));
        assert_eq!(checked_preview_id(&task), Some(id));
        task.worktree = true; // The person can choose either checkout after preview.
        assert_eq!(checked_preview_id(&task), Some(id));
        task.expect_head = Some("moved".into());
        assert_eq!(checked_preview_id(&task), None);
        task.expect_head = Some("abc".into());
        task.request.push('!');
        assert_eq!(checked_preview_id(&task), None);
        task.request.pop();
        task.preview_receipt = Some(format!("TASK-OTHER-12345678.{encoded}"));
        assert_eq!(checked_preview_id(&task), None);
    }
}
