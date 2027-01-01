//! What an `operate` device adds: device-only routes, each with its own
//! minimal answer. The operator routes they resemble stay as they are and
//! never accept a device token.
//!
//! `GET /api/device/fleet` is `/api/fleet` cut down to what the app shows:
//! the same JSON shape, so one decoder reads both, without SSH targets,
//! labels, annotations, capabilities, backends or panes without an agent.
//!
//! `POST /api/device/capture {host, session_id}` is the recent output of the
//! pane of one agent in the current snapshot. The server resolves the pane
//! from the snapshot (a pane without an agent cannot be named) and runs
//! exactly `FleetOperation::Capture` through the Fleet manager, so the host
//! lookup and `[fleet] capture_policy` are the operators' own. The answer is
//! the sanitized text only, bounded; one capture per device at a time; each
//! one, refused or not, is an audit line.
mod chat_cursor;

use super::DeviceAuth;
use crate::config::MAX_KNOWN_PROJECTS;
use crate::dashboard::audit_names::AuditNames;
use crate::dashboard::server::AppState;
use crate::fleet::FleetOperation;
use crate::work_control::{WorkUpError, WorkUpRequest};
use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    Extension,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::time::Duration;

/// Most lines and bytes of output a capture answers with.
const CAPTURE_LINES: usize = 400;
const CAPTURE_BYTES: usize = 64 * 1024;
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// A host's fields the app reads.
const HOST_FIELDS: &[&str] = &[
    "alias",
    "local",
    "mode",
    "state",
    "tend_version",
    "error",
    "last_seen_at",
];

/// An agent's fields the app reads.
const AGENT_FIELDS: &[&str] = &[
    "kind",
    "agent_session_id",
    "pane",
    "tmux_session",
    "cwd",
    "state",
    "awaiting_reply",
    "last_prompt",
    "last_response",
    // When that response landed: tells a repeated answer ("Done.") from
    // the one already shown, and orders it in the chat.
    "last_response_at",
    "last_notification",
    "recap",
    "ai_title",
    "model",
    "last_input",
    "background",
    "started_at",
    "state_entered_at",
    "last_activity_at",
];

/// Longest text field passed on, in bytes; the app shows less.
const MAX_TEXT_BYTES: usize = 16 * 1024;

/// `awaiting_reply`'s fields the app reads.
const AWAITING_FIELDS: &[&str] = &["question", "since"];

/// A selected value: a string capped at [`MAX_TEXT_BYTES`]; an object only
/// through its own field list (`awaiting_reply`); anything else as is
/// when it is a scalar, dropped when it is a structure nobody listed. A
/// string that is one of tend's external wake prompts is classified whole
/// and dropped before any cap, since a capped copy may no longer show its
/// marker.
fn bounded(field: &str, value: &Value) -> Option<Value> {
    match value {
        Value::String(text) if crate::collaboration::holds_external_wake(text) => None,
        Value::String(text) if text.len() > MAX_TEXT_BYTES => {
            let mut end = MAX_TEXT_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            Some(Value::String(format!("{}…", &text[..end])))
        }
        Value::Object(inner) if field == "awaiting_reply" => {
            Some(Value::Object(pick(inner, AWAITING_FIELDS)))
        }
        Value::Object(inner) if field == "background" => {
            Some(Value::Object(pick(inner, crate::state::BACKGROUND_FIELDS)))
        }
        Value::Object(inner) if field == "last_input" => {
            Some(Value::Object(pick(inner, crate::state::LAST_INPUT_FIELDS)))
        }
        Value::Object(_) | Value::Array(_) => None,
        other => Some(other.clone()),
    }
}

fn pick(source: &Map<String, Value>, fields: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for field in fields {
        if let Some(value) = source.get(*field).and_then(|value| bounded(field, value)) {
            out.insert((*field).to_owned(), value);
        }
    }
    out
}

/// The snapshot as a device sees it.
pub(super) fn cut(snapshot: &Value) -> Value {
    let hosts = snapshot
        .get("hosts")
        .and_then(Value::as_array)
        .map(|hosts| {
            hosts
                .iter()
                .filter_map(Value::as_object)
                .map(|host| {
                    // A field naming an external row or identity goes whole,
                    // before any field is capped: a cap may leave only part
                    // of a generated id glued to letters, which no rule
                    // reads as one.
                    let mut own = host.clone();
                    own.remove("remote");
                    let mut own = Value::Object(own);
                    crate::collaboration::omit_external_mentions(&mut own);
                    let mut out = own
                        .as_object()
                        .map(|own| pick(own, HOST_FIELDS))
                        .unwrap_or_default();
                    let agents: Vec<Value> = host
                        .get("remote")
                        .and_then(|remote| remote.get("agents"))
                        .and_then(Value::as_array)
                        .map(|agents| {
                            agents
                                .iter()
                                .filter_map(Value::as_object)
                                .map(|agent| {
                                    // No external wake prompt reaches a device:
                                    // the whole row is classified before
                                    // any field is selected or capped.
                                    let mut whole = Value::Object(agent.clone());
                                    crate::collaboration::omit_external_wake(&mut whole);
                                    // Nor any field naming an external row
                                    // or identity, read whole before the cap.
                                    crate::collaboration::omit_external_mentions(&mut whole);
                                    let picked = whole
                                        .as_object()
                                        .map(|row| pick(row, AGENT_FIELDS))
                                        .unwrap_or_default();
                                    Value::Object(picked)
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    out.insert("remote".into(), json!({ "agents": agents }));
                    Value::Object(out)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({ "generated_at": snapshot.get("generated_at"), "hosts": hosts })
}

/// A host's fields any device may read (the read-safe summary).
const SUMMARY_FIELDS: &[&str] = &[
    "alias",
    "local",
    "mode",
    "state",
    "tend_version",
    "last_seen_at",
];

/// The snapshot cut to what any paired device may read: each host's name,
/// reachability and version, and how many agents it has in each state. No
/// agent, pane, session, folder, prompt or output.
pub(super) fn summary(snapshot: &Value) -> Value {
    let hosts = snapshot
        .get("hosts")
        .and_then(Value::as_array)
        .map(|hosts| {
            hosts
                .iter()
                .filter_map(Value::as_object)
                .map(|host| {
                    let mut out = pick(host, SUMMARY_FIELDS);
                    // A disconnected host may carry yesterday's version.
                    let version = match (
                        host.get("state").and_then(Value::as_str),
                        host.get("tend_version").and_then(Value::as_str),
                    ) {
                        (Some("online"), Some(env!("CARGO_PKG_VERSION"))) => "matches_hub",
                        (Some("online"), Some(v)) if !v.is_empty() => "differs_from_hub",
                        _ => "unverified",
                    };
                    out.insert("version_status".into(), json!(version));
                    out.insert("hub_version".into(), json!(env!("CARGO_PKG_VERSION")));
                    let agents = host
                        .get("remote")
                        .and_then(|remote| remote.get("agents"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let mut states = std::collections::BTreeMap::<String, u64>::new();
                    for agent in &agents {
                        let state = agent
                            .get("state")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        *states.entry(state.to_owned()).or_default() += 1;
                    }
                    out.insert("agent_count".into(), json!(agents.len()));
                    out.insert("agents_by_state".into(), json!(states));
                    Value::Object(out)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({ "generated_at": snapshot.get("generated_at"), "hosts": hosts })
}

/// `GET /api/device/hosts`: [`summary`], for every device scope.
pub(super) async fn hosts(State(state): State<AppState>) -> Response {
    let Some(fleet) = &state.fleet else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "fleet manager is not enabled" })),
        )
            .into_response();
    };
    let snapshot = fleet.store.snapshot_selected(None).await;
    match serde_json::to_value(&snapshot) {
        Ok(value) => Json(summary(&value)).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct FleetQuery {
    /// `start`, or the `chat_cursor` of the last answer: opts into the chat
    /// journal (`FleetStore::snapshot_with_chat`). Absent: the plain cut.
    chat_since: Option<String>,
}

/// Each chat event as `{seq, host, agent}`, the agent projected exactly as
/// the snapshot's ([`device_fleet`]), under a host trusted only as far as
/// both the event (as recorded) and `snapshot` (the serialized snapshot read
/// with the journal) agree: an alias may since name another host, or a host
/// may since have gained the public view, and neither may open an earlier
/// record. So an event's own row's scrub only when it was and is this
/// host's; its own `public_omit` only when it was recorded from, and is
/// still, another host that classifies its own
/// ([`crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY`]); otherwise (a host
/// the snapshot no longer has included) structure only, no free text. An
/// event that does not serialize fails the whole answer: dropping it would
/// hide a missed answer behind a cursor that has moved past it.
pub(super) fn chat_events(
    events: &[crate::fleet::ChatEvent],
    snapshot: &Value,
) -> Result<Vec<Value>, String> {
    let hosts = snapshot
        .get("hosts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    events
        .iter()
        .map(|event| {
            let agent = serde_json::to_value(&event.agent).map_err(|error| error.to_string())?;
            if !agent.is_object() {
                return Err(format!("chat event {} is not an object", event.seq));
            }
            let current = hosts
                .iter()
                .find(|host| host.get("alias").and_then(Value::as_str) == Some(&event.host));
            let now_local =
                current.is_some_and(|host| host.get("local") == Some(&Value::Bool(true)));
            let now_public_view = current
                .and_then(|host| host.get("capabilities"))
                .and_then(Value::as_array)
                .is_some_and(|capabilities| {
                    capabilities.iter().any(|capability| {
                        capability.as_str()
                            == Some(crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY)
                    })
                });
            let local = event.local && now_local;
            let public_view = !event.local && event.public_view && !now_local && now_public_view;
            let capabilities: &[&str] = if public_view {
                &[crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY]
            } else {
                &[]
            };
            let host = json!({
                "alias": event.host,
                "local": local,
                "capabilities": capabilities,
                "remote": { "agents": [agent] },
            });
            let projected = device_fleet(json!({ "hosts": [host] }));
            let agent = projected
                .pointer("/hosts/0/remote/agents/0")
                .cloned()
                .ok_or_else(|| format!("chat event {} has no projected agent", event.seq))?;
            Ok(json!({ "seq": event.seq, "host": event.host, "agent": agent }))
        })
        .collect()
}

/// The journal cursor a device's `chat_since` stands for: `None` for
/// `start`, else the cursor sealed for this device, or, when it does not
/// open (edited, another device's, from before a restart), `""`, which the
/// journal reads as unknown: `chat_gap` and a fresh baseline, no events.
fn journal_since(device_id: &str, chat_since: &str) -> Option<String> {
    if chat_since == "start" {
        return None;
    }
    Some(chat_cursor::open(device_id, chat_since).unwrap_or_default())
}

pub(super) async fn fleet(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    query: axum::extract::Query<FleetQuery>,
) -> Response {
    let Some(fleet) = &state.fleet else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "fleet manager is not enabled" })),
        )
            .into_response();
    };
    let (snapshot, chat) = match query.0.chat_since.as_deref() {
        None => (fleet.store.snapshot_selected(None).await, None),
        Some(since) => {
            let since = journal_since(&device.id, since);
            let (snapshot, chat) = fleet.store.snapshot_with_chat(since.as_deref()).await;
            (snapshot, Some(chat))
        }
    };
    match serde_json::to_value(&snapshot) {
        Ok(value) => {
            // Chat events are projected under their hosts as this snapshot
            // has them, before it is consumed.
            let events = match chat.as_ref().map(|chat| chat_events(&chat.events, &value)) {
                Some(Err(error)) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, &error),
                Some(Ok(events)) => Some(events),
                None => None,
            };
            let mut out = device_fleet(value);
            if let (Some(chat), Some(events)) = (chat, events) {
                out["chat_cursor"] = json!(chat_cursor::seal(&device.id, &chat.cursor));
                out["chat_events"] = Value::Array(events);
                out["chat_gap"] = json!(chat.gap);
            }
            // Every host's agents combined: projected here, never read back
            // by the redactor (whose read-back limit would refuse a large one).
            crate::dashboard::server::projected_json(out)
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// `GET /api/device/fleet`'s answer from a serialized Fleet snapshot.
pub(super) fn device_fleet(mut value: Value) -> Value {
    // An agent whose row a device's projection changes shows no moment of
    // it, as on Home ([`crate::home_board::device_row`]): classified on the
    // row as it is, before any field goes.
    hide_hidden_moments(&mut value);
    // Another Fleet host's agents as that host classifies them, or without
    // free text ([`crate::fleet::public_remote_agents`]).
    crate::fleet::public_remote_agents(&mut value);
    // Nor any field naming an external row of this host.
    let mut cut = cut(&value);
    crate::collaboration::omit_external_mentions(&mut cut);
    // A waiting question left with nothing in it is no question.
    for agent in cut
        .get_mut("hosts")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|host| host.pointer_mut("/remote/agents"))
        .filter_map(Value::as_array_mut)
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        if agent
            .get("awaiting_reply")
            .and_then(Value::as_object)
            .is_some_and(|awaiting| !awaiting.contains_key("question"))
        {
            agent.remove("awaiting_reply");
        }
    }
    cut
}

/// The moments a device's Fleet answer never shows of an agent whose row
/// its projection changes (an external wake prompt, or a field naming an
/// external row): those an external participant's activity moves.
const HIDDEN_AGENT_MOMENTS: &[&str] = &["state_entered_at", "last_activity_at"];

/// Every agent of a serialized Fleet snapshot whose row a paired device's
/// projection changes ([`crate::home_board::device_row`], Home's rule for
/// [`HIDDEN_AGENT_MOMENTS`]) loses those moments.
fn hide_hidden_moments(snapshot: &mut Value) {
    let agents = snapshot
        .get_mut("hosts")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|host| host.pointer_mut("/remote/agents"))
        .filter_map(Value::as_array_mut)
        .flatten();
    for agent in agents {
        let mut shown = agent.clone();
        crate::home_board::device_row(&mut shown);
        if shown != *agent {
            if let Some(row) = agent.as_object_mut() {
                for field in HIDDEN_AGENT_MOMENTS {
                    row.remove(*field);
                }
                // Nor when its waiting question was asked (the question
                // may be the field the projection drops).
                if let Some(awaiting) = row.get_mut("awaiting_reply").and_then(Value::as_object_mut)
                {
                    awaiting.remove("since");
                }
            }
        }
    }
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureBody {
    host: String,
    session_id: String,
}

/// The last lines of `text`, at most [`CAPTURE_LINES`] and
/// [`CAPTURE_BYTES`], cut at a line or character boundary.
pub(super) fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end_matches('\n').lines().collect();
    let mut out = lines[lines.len().saturating_sub(CAPTURE_LINES)..].join("\n");
    if out.len() > CAPTURE_BYTES {
        let mut start = out.len() - CAPTURE_BYTES;
        while !out.is_char_boundary(start) {
            start += 1;
        }
        out = out[start..].to_owned();
        if let Some(newline) = out.find('\n') {
            out = out[newline + 1..].to_owned();
        }
    }
    out
}

/// The one pane that is this agent's. With a socket, the pane on that
/// endpoint (compared as the backend identifies endpoints: a tmux short
/// name and its full path are one server; rmux and cmux keep full paths).
/// Without one, a pane id that exists once. Anything else is ambiguous.
pub(super) fn agent_pane<'a>(
    panes: &'a [crate::tmux::PaneInfo],
    pane_id: &str,
    socket: Option<&str>,
) -> Option<&'a crate::tmux::PaneInfo> {
    let mut candidates = panes.iter().filter(|pane| {
        pane.pane_id == pane_id
            && match socket {
                Some(socket) => pane.socket.as_deref().is_some_and(|observed| {
                    crate::backend::pane_endpoints_match(Some(pane_id), socket, observed)
                }),
                None => true,
            }
    });
    let pane = candidates.next()?;
    candidates.next().is_none().then_some(pane)
}

/// Releases a device's capture slot when the capture ends.
struct Slot<'a>(&'a super::Devices, String);

/// How long a read waits for the same device's earlier ones. An assistant
/// asks about several agents at once; refusing all but one made it read
/// nothing of the rest.
const CAPTURE_TURN_WAIT: Duration = Duration::from_secs(15);

/// This device's capture slot, once its earlier reads are done.
async fn capture_slot<'a>(devices: &'a super::Devices, device: &str) -> Option<Slot<'a>> {
    let until = tokio::time::Instant::now() + CAPTURE_TURN_WAIT;
    while !devices.begin_capture(device) {
        if tokio::time::Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Some(Slot(devices, device.to_owned()))
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.end_capture(&self.1);
    }
}

/// Who a device line names: the label, the device and who approved it.
pub(super) fn device_actor(device: &DeviceAuth) -> Value {
    json!({
        "by": super::Device::label(&device.name, &device.id),
        "account": { "credential": "device", "device": device.id, "approved_by": device.approved_by },
        "scope": device.scope,
    })
}

pub(super) async fn capture(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    // A body refused before it was read (too large) is an attempt too.
    let parsed = match &body {
        Ok(bytes) => {
            serde_json::from_slice::<CaptureBody>(bytes).map_err(|_| StatusCode::BAD_REQUEST)
        }
        Err(rejection) => Err(rejection.status()),
    };
    let outcome = match &parsed {
        Ok(body) => capture_for(&state, &device, body).await,
        Err(status) => Err((
            *status,
            "expected {\"host\": \"...\", \"session_id\": \"...\"}".to_owned(),
        )),
    };
    let (host, session) = parsed.as_ref().map_or((None, None), |body| {
        (Some(&body.host), Some(&body.session_id))
    });
    let status = match &outcome {
        Ok(_) => StatusCode::OK,
        Err((status, _)) => *status,
    };
    let names = AuditNames::read(&state, status).await;
    let mut entry = device_actor(&device);
    entry["action"] = json!("device_capture");
    entry["host"] = Value::Null;
    entry["session_id"] = Value::Null;
    if let (Some(host), Some(session)) = (host, session) {
        entry["host"] = json!(names.shown("host", host).await);
        entry["session_id"] = json!(names.shown("session_id", session).await);
    }
    entry["status"] = json!(status.as_u16());
    super::routes::audit_entry(&state, entry).await;
    match outcome {
        Ok(text) => Json(json!({ "capture": text })).into_response(),
        Err((status, message)) => refuse(status, &message),
    }
}

async fn capture_for(
    state: &AppState,
    device: &DeviceAuth,
    body: &CaptureBody,
) -> Result<String, (StatusCode, String)> {
    let Some(fleet) = &state.fleet else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "fleet manager is not enabled".into(),
        ));
    };
    let Some(_slot) = capture_slot(&state.devices, &device.id).await else {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "this device is already reading output; try again in a moment".into(),
        ));
    };
    // After the wait: the device may have been limited meanwhile, and the
    // session's pane may have gone to another.
    if state
        .devices
        .attest_operate(&device.id, |_| Some(()))
        .is_none()
    {
        return Err((
            StatusCode::FORBIDDEN,
            "this device may no longer read output".into(),
        ));
    }
    let snapshot = fleet.store.snapshot_selected(None).await;
    let not_found = || {
        (
            StatusCode::NOT_FOUND,
            "no agent with that session on that host".to_owned(),
        )
    };
    let host = snapshot
        .hosts
        .iter()
        .find(|host| host.alias == body.host)
        .ok_or_else(not_found)?;
    let remote = host.remote.as_ref().ok_or_else(not_found)?;
    let agent = remote
        .agents
        .iter()
        .find(|agent| !body.session_id.is_empty() && agent.session_id == body.session_id)
        .ok_or_else(not_found)?;
    let pane_id = agent.pane.as_deref().ok_or_else(not_found)?;
    let pane = agent_pane(&remote.panes, pane_id, agent.tmux_socket.as_deref()).ok_or((
        StatusCode::CONFLICT,
        "this agent's pane is not in the host's latest snapshot, or cannot be told apart from another; try again shortly, or read it on a computer".to_owned(),
    ))?;
    let kind = crate::backend::pane_id_host_kind(&pane.pane_id).ok_or_else(not_found)?;
    let key = crate::topology::PaneKey::from_pane(kind, pane);
    // Recorded before the host is asked, so an interrupted capture still
    // leaves a line naming the device and the agent.
    let mut intent = device_actor(device);
    intent["action"] = json!("device_capture_requested");
    intent["host"] = json!(host.alias);
    intent["session_id"] = json!(body.session_id);
    intent["pane"] = json!(pane.pane_id);
    super::routes::audit_entry(state, intent).await;
    let result = fleet
        .execute(
            host.alias.clone(),
            FleetOperation::Capture {
                pane: key,
                device: true,
            },
            CAPTURE_TIMEOUT,
        )
        .await
        .map_err(|error| (StatusCode::CONFLICT, error))?;
    if !result.accepted {
        return Err((
            StatusCode::CONFLICT,
            result
                .message
                .unwrap_or_else(|| "the host refused the capture".into()),
        ));
    }
    Ok(tail(result.capture.as_deref().unwrap_or("")))
}

// ---------------------------------------------------------------------------
// Starting new work.
//
// `GET /api/device/work-options?host=` and `POST /api/device/work`. The
// device names a host, one of the projects listed for it, one of its
// pipelines, and what to do. The server mints the Work id (`phone-…`), so a
// device can never reach an existing Work, and also launches with
// `new_only`, which tendd refuses atomically for an id that exists. The
// `WorkUpRequest` is built here with nothing the device did not choose
// from a list: no workspace, skill, context, ticket or dry run. A start is
// reserved durably before dispatch, audited before and after, and never
// dispatched twice for one key.

/// Longest request text a device may send, in bytes.
const MAX_REQUEST_BYTES: usize = 8 * 1024;
/// Most project folders one work-options answer lists; `projects_truncated`
/// says when the host has more, and `q` finds one among all of them. A
/// start is checked against all [`MAX_KNOWN_PROJECTS`], not only the ones
/// one answer listed, so a folder past the first page is never refused for
/// being listed late.
const MAX_PROJECTS: usize = 12;
/// Longest folder search a device may send, in bytes.
const MAX_QUERY_BYTES: usize = 200;
const OPTIONS_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OptionsQuery {
    host: String,
    /// Find folders by name among all of the host's folders.
    #[serde(default)]
    q: Option<String>,
}

/// What `tend work options --json` says, as far as a device start reads it.
#[derive(Deserialize, Default)]
struct HostOptions {
    #[serde(default)]
    pipelines: Vec<OptionPipeline>,
    #[serde(default)]
    routes: Vec<OptionRoute>,
    #[serde(default)]
    work_projects: Vec<String>,
}

#[derive(Deserialize)]
struct OptionPipeline {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    agents: Vec<Value>,
}

#[derive(Deserialize)]
struct OptionRoute {
    #[serde(rename = "match", default)]
    pattern: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    worktree: Value,
    #[serde(default)]
    prepare: Value,
}

impl OptionRoute {
    /// A route that would choose the agents' folder itself.
    fn moves_the_agents(&self) -> bool {
        let set = |value: &Value| !matches!(value, Value::Null | Value::Bool(false));
        self.cwd.as_deref().is_some_and(|cwd| !cwd.is_empty())
            || set(&self.worktree)
            || set(&self.prepare)
    }

    fn matches(&self, work: &str) -> bool {
        regex::RegexBuilder::new(&self.pattern)
            .case_insensitive(true)
            .build()
            // A pattern tend could not use matches nothing there either.
            .is_ok_and(|pattern| pattern.is_match(work))
    }
}

/// A host a device may start work on: in the snapshot, this one or a
/// control-mode Fleet host, online.
struct Target {
    node: Option<crate::fleet::NodeId>,
    alias: String,
    local: bool,
    projects: Vec<String>,
}

/// The moment a device's Fleet answer shows of an agent's activity: an
/// agent whose row its projection changes shows none
/// ([`HIDDEN_AGENT_MOMENTS`]), so its start.
fn shown_activity(agent: &crate::state::Agent) -> time::OffsetDateTime {
    let Ok(row) = serde_json::to_value(agent) else {
        return agent.started_at;
    };
    let mut shown = row.clone();
    crate::home_board::device_row(&mut shown);
    if shown == row {
        agent.last_activity_at
    } else {
        agent.started_at
    }
}

/// The host `alias` names, with its agents' folders newest first: for a
/// paired device (`device`) by the activity its Fleet answer shows
/// ([`shown_activity`]), so a moment it hides never orders or cuts the
/// list.
fn target(
    snapshot: &crate::fleet::FleetSnapshot,
    alias: &str,
    device: bool,
) -> Result<Target, (StatusCode, String)> {
    let host = snapshot
        .hosts
        .iter()
        .find(|host| host.alias == alias)
        .ok_or((StatusCode::NOT_FOUND, "no such host".to_owned()))?;
    if !host.local
        && (host.mode != crate::fleet::HostAccessMode::Control
            || host.state != crate::fleet::FleetHostState::Online)
    {
        return Err((
            StatusCode::CONFLICT,
            "work can start only on a control-mode host that is online".into(),
        ));
    }
    // Folders agents on that host work in, newest first.
    let mut agents: Vec<_> = host
        .remote
        .as_ref()
        .map(|remote| remote.agents.iter().filter(|a| a.pane.is_some()).collect())
        .unwrap_or_default();
    if device {
        agents.sort_by_key(|agent| std::cmp::Reverse(shown_activity(agent)));
    } else {
        agents.sort_by_key(|agent| std::cmp::Reverse(agent.last_activity_at));
    }
    let hidden = |path: &str| device && hidden_folder(path);
    let mut projects = Vec::new();
    for cwd in agents.iter().filter_map(|agent| agent.cwd.as_deref()) {
        let absolute = cwd.starts_with('/') || cwd.get(1..3) == Some(":\\");
        if absolute
            && !cwd.contains("..")
            && !hidden(cwd)
            && !projects.iter().any(|p: &String| p == cwd)
        {
            projects.push(cwd.to_owned());
        }
        if projects.len() == MAX_KNOWN_PROJECTS {
            break;
        }
    }
    Ok(Target {
        node: host.node_id.clone(),
        alias: host.alias.clone(),
        local: host.local,
        projects,
    })
}

/// This host and every folder a task may start in on it: what a start is
/// checked against. An answer lists them with [`list_projects`]. For a
/// paired device (`device`), none it may not see ([`hidden_folder`]).
pub(in crate::dashboard) async fn local_projects(
    state: &AppState,
    device: bool,
) -> Option<(String, Vec<String>)> {
    let snapshot = state.fleet.as_ref()?.store.snapshot_selected(None).await;
    let host = snapshot.hosts.iter().find(|host| host.local)?;
    let mut resolved = target(&snapshot, &host.alias, device).ok()?;
    include_approved_projects(state, &mut resolved, Vec::new(), device);
    Some((resolved.alias, resolved.projects))
}

/// Whether a folder's path names an external participant's request, which a
/// device's Fleet answer leaves out ([`device_fleet`]): a device can neither
/// find, be offered nor start work in it.
fn hidden_folder(path: &str) -> bool {
    crate::collaboration::redact::redact_text(path).is_some()
        || crate::collaboration::holds_external_wake(path)
}

/// Put explicitly registered folders first while preserving discovered
/// folders for existing installs. Remote registration comes from that host.
/// For a paired device (`device`), none it may not see ([`hidden_folder`]).
fn include_approved_projects(
    state: &AppState,
    target: &mut Target,
    remote: Vec<String>,
    device: bool,
) {
    let approved: Vec<_> = if target.local {
        crate::config::DashboardTomlConfig::approved_work_projects(&state.config.work_projects)
            .take(MAX_KNOWN_PROJECTS)
            .collect()
    } else {
        remote
    };
    let hidden = |path: &str| device && hidden_folder(path);
    let mut projects = Vec::new();
    for path in approved
        .into_iter()
        .chain(std::mem::take(&mut target.projects))
    {
        if !projects.contains(&path) && !hidden(&path) {
            projects.push(path);
        }
        if projects.len() == MAX_KNOWN_PROJECTS {
            break;
        }
    }
    target.projects = projects;
}

/// `tend work options --json` on that host, exactly: no stdin, no other
/// argument.
async fn host_options(
    fleet: &crate::fleet::FleetRuntime,
    alias: &str,
) -> Result<HostOptions, (StatusCode, String)> {
    let result = fleet
        .execute(
            alias.to_owned(),
            FleetOperation::WorkCommand {
                args: vec!["work".into(), "options".into(), "--json".into()],
                stdin: None,
            },
            OPTIONS_TIMEOUT,
        )
        .await
        .map_err(|error| (StatusCode::BAD_GATEWAY, error))?;
    if result.command_exit_code != Some(0) {
        return Err((
            StatusCode::BAD_GATEWAY,
            "the host could not list its work options".into(),
        ));
    }
    serde_json::from_str(result.command_stdout.as_deref().unwrap_or("")).map_err(|_| {
        (
            StatusCode::BAD_GATEWAY,
            "the host's work options could not be read".into(),
        )
    })
}

pub(super) async fn work_options(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<OptionsQuery>,
) -> Response {
    let Some(fleet) = &state.fleet else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "fleet manager is not enabled",
        );
    };
    let search = match folder_search(query.q.as_deref()) {
        Ok(search) => search,
        Err(message) => return refuse(StatusCode::BAD_REQUEST, &message),
    };
    let snapshot = fleet.store.snapshot_selected(None).await;
    let mut target = match target(&snapshot, &query.host, true) {
        Ok(target) => target,
        Err((status, message)) => return refuse(status, &message),
    };
    let quick = state
        .task_launcher
        .as_ref()
        .filter(|_| target.local && state.config.allow_work_start)
        .map(|launcher| (launcher.agents)());
    let mut options = match host_options(fleet, &target.alias).await {
        Ok(options) => options,
        Err(_) if quick.is_some() => HostOptions::default(),
        Err((status, message)) => return refuse(status, &message),
    };
    include_approved_projects(
        &state,
        &mut target,
        std::mem::take(&mut options.work_projects),
        true,
    );
    let mut answer = json!({
        "allow_work_start": state.config.allow_work_start,
        "pipelines": options.pipelines.iter().map(|p| json!({
            "name": p.name, "description": p.description, "agents": p.agents.len(),
        })).collect::<Vec<_>>(),
        "task": quick,
    });
    list_projects(&mut answer, target.projects, search);
    Json(answer).into_response()
}

/// The folder search a request asked for: none when blank.
pub(in crate::dashboard) fn folder_search(q: Option<&str>) -> Result<Option<&str>, String> {
    match q.map(str::trim) {
        Some(q) if q.len() > MAX_QUERY_BYTES || q.chars().any(char::is_control) => Err(format!(
            "q must be at most {MAX_QUERY_BYTES} bytes of plain text"
        )),
        q => Ok(q.filter(|q| !q.is_empty())),
    }
}

/// Put one page of `projects` into `answer`: the first [`MAX_PROJECTS`], or
/// of those `search` finds among all of them, and how many there are.
pub(in crate::dashboard) fn list_projects(
    answer: &mut Value,
    projects: Vec<String>,
    search: Option<&str>,
) {
    let total = projects.len();
    let mut listed = match search {
        Some(q) => find_projects(&projects, q),
        None => projects,
    };
    let matched = listed.len();
    listed.truncate(MAX_PROJECTS);
    answer["projects"] = json!(listed);
    answer["projects_total"] = json!(total);
    answer["projects_truncated"] = json!(matched > MAX_PROJECTS);
    if let Some(q) = search {
        answer["projects_query"] = json!(q);
        answer["projects_matched"] = json!(matched);
    }
}

/// `text` as folder names are compared: case ignored, and in one Unicode
/// form, so a name macOS keeps decomposed (NFD) matches the same name typed
/// composed (NFC). Only for comparing; an answer keeps the path as it is.
fn folded(text: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(&text.to_lowercase())
        .into_owned()
}

/// The folders whose name matches `query` ([`folded`]), best first: the
/// folder itself (a full path), then a last component equal to it, starting
/// with it, containing it, then any path containing it. Within one rank
/// the host's order (registered, then newest) stays.
pub(in crate::dashboard) fn find_projects(projects: &[String], query: &str) -> Vec<String> {
    let wanted = folded(query.trim().trim_end_matches(['/', '\\']));
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, &String)> = projects
        .iter()
        .filter_map(|path| {
            let lower = folded(path.trim_end_matches(['/', '\\']));
            let name = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
            let rank = if lower == wanted {
                0
            } else if name == wanted {
                1
            } else if name.starts_with(&wanted) {
                2
            } else if name.contains(&wanted) {
                3
            } else if lower.contains(&wanted) {
                4
            } else {
                return None;
            };
            Some((rank, path))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, path)| path.clone()).collect()
}

/// The folders named like `asked` (by its last part, then, when nothing
/// matches, by that name's first word of three or more letters), at most
/// [`MAX_PROJECTS`]: only by folder name, never by a path that merely
/// contains the word.
fn similar_projects(projects: &[String], asked: &str) -> Vec<String> {
    // Folded first: a decomposed name's letters would be counted twice over.
    let asked = folded(asked);
    let trimmed = asked.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let named_like = |query: &str| -> Vec<String> {
        find_projects(projects, query)
            .into_iter()
            .filter(|path| {
                let lower = folded(path.trim_end_matches(['/', '\\']));
                lower
                    .rsplit(['/', '\\'])
                    .next()
                    .is_some_and(|last| last.contains(query))
            })
            .take(MAX_PROJECTS)
            .collect()
    };
    if name.is_empty() {
        return Vec::new();
    }
    let found = named_like(name);
    if !found.is_empty() {
        return found;
    }
    match name.split(['-', '_', '.', ' ']).next() {
        Some(word) if word != name && word.chars().count() >= 3 => named_like(word),
        _ => Vec::new(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkBody {
    idempotency_key: String,
    host: String,
    project: String,
    pipeline: String,
    request: String,
}

/// The Work id a device start gets: never one the device chose.
fn mint_work_id() -> String {
    let date = time::OffsetDateTime::now_utc();
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "phone-{:02}{:02}-{}",
        u8::from(date.month()),
        date.day(),
        &random[..12]
    )
}

fn fingerprint(body: &WorkBody) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [&body.host, &body.project, &body.pipeline, &body.request] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

pub(in crate::dashboard) fn start_answer(start: &super::Start) -> Response {
    let status = match start.state.as_str() {
        "reserved" => StatusCode::ACCEPTED,
        _ => StatusCode::OK,
    };
    (
        status,
        Json(json!({ "state": start.state, "work": start.work, "detail": start.detail, "task": start.task_receipt })),
    )
        .into_response()
}

pub(super) async fn work(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    let who = device_actor(&device);
    let audit_refusal = |status: StatusCode, message: &str, host: Option<&str>| {
        let mut entry = who.clone();
        entry["action"] = json!("device_work_refused");
        entry["host"] = json!(host);
        entry["reason"] = json!(message);
        entry["status"] = json!(status.as_u16());
        entry
    };
    let parsed = match &body {
        Ok(bytes) => serde_json::from_slice::<WorkBody>(bytes).map_err(|_| StatusCode::BAD_REQUEST),
        Err(rejection) => Err(rejection.status()),
    };
    let body = match parsed {
        Ok(body) => body,
        Err(status) => {
            let message = "expected {idempotency_key, host, project, pipeline, request}";
            super::routes::audit_entry(&state, audit_refusal(status, message, None)).await;
            return refuse(status, message);
        }
    };

    // A key already used answers with what happened then, whatever today's
    // settings are: the caller needs the outcome most when it is unsure.
    let print = fingerprint(&body);
    if uuid::Uuid::parse_str(&body.idempotency_key).is_ok() {
        match state.devices.find_start(&device.id, &body.idempotency_key) {
            Some(start) if start.fingerprint == print => return start_answer(&start),
            Some(_) => {
                return refuse(
                    StatusCode::CONFLICT,
                    "this idempotency_key was used for another request",
                )
            }
            None => {}
        }
    }
    // The one id this start can launch, checked against the routes as is.
    let work = mint_work_id();
    let mut similar = Vec::new();
    match prepare(&state, &body, &work, &mut similar).await {
        Err((status, message)) => {
            let names = AuditNames::read(&state, status).await;
            let host = names.shown("host", &body.host).await;
            super::routes::audit_entry(&state, audit_refusal(status, &message, Some(&host))).await;
            if similar.is_empty() {
                refuse(status, &message)
            } else {
                (
                    status,
                    Json(json!({ "error": message, "similar_projects": similar })),
                )
                    .into_response()
            }
        }
        Ok((fleet_target, pipeline)) => {
            dispatch(
                &state,
                &device,
                who,
                body,
                fleet_target,
                pipeline,
                work,
                print,
            )
            .await
        }
    }
}

/// Every check before a reservation: the gate, the body, the host, the
/// pipeline, the project and the routes.
/// A refused project fills `similar` with the host's folders named like it.
async fn prepare(
    state: &AppState,
    body: &WorkBody,
    work: &str,
    similar: &mut Vec<String>,
) -> Result<(Target, String), (StatusCode, String)> {
    if !state.config.allow_work_start {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "starting work is disabled; set [dashboard] allow_work_start = true to enable it"
                .into(),
        ));
    }
    if uuid::Uuid::parse_str(&body.idempotency_key).is_err() {
        return Err((
            StatusCode::BAD_REQUEST,
            "idempotency_key must be a UUID".into(),
        ));
    }
    let request = body.request.trim();
    if request.is_empty() || body.request.len() > MAX_REQUEST_BYTES {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("request must be 1 to {MAX_REQUEST_BYTES} bytes"),
        ));
    }
    let Some(fleet) = &state.fleet else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "fleet manager is not enabled".into(),
        ));
    };
    let snapshot = fleet.store.snapshot_selected(None).await;
    let mut target = target(&snapshot, &body.host, true)?;
    let mut options = host_options(fleet, &target.alias).await?;
    include_approved_projects(
        state,
        &mut target,
        std::mem::take(&mut options.work_projects),
        true,
    );
    if !target.projects.contains(&body.project) {
        *similar = similar_projects(&target.projects, &body.project);
        return Err((
            StatusCode::BAD_REQUEST,
            "project must be one of the folders listed for this host".into(),
        ));
    }
    if !options.pipelines.iter().any(|p| p.name == body.pipeline) {
        return Err((
            StatusCode::BAD_REQUEST,
            "pipeline must be one of the host's pipelines".into(),
        ));
    }
    // A route that would match this start's own id and choose the folder
    // itself refuses the start.
    if options
        .routes
        .iter()
        .any(|route| route.moves_the_agents() && route.matches(work))
    {
        return Err((
            StatusCode::CONFLICT,
            "a [[route]] on this host would choose the agents' folder for phone starts; start this one from a computer".into(),
        ));
    }
    Ok((target, body.pipeline.clone()))
}

#[allow(clippy::too_many_arguments)] // one start, every part named
async fn dispatch(
    state: &AppState,
    device: &DeviceAuth,
    who: Value,
    body: WorkBody,
    target: Target,
    pipeline: String,
    work: String,
    print: Vec<u8>,
) -> Response {
    let reservation =
        match state
            .devices
            .reserve_start(&device.id, &body.idempotency_key, &print, &work)
        {
            Ok(reservation) => reservation,
            Err(error) => {
                tracing::warn!(%error, "device start could not be reserved");
                return refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the device store is unavailable; nothing was started",
                );
            }
        };
    let start = match reservation {
        super::Reservation::New(start) => start,
        super::Reservation::Replay(start) => return start_answer(&start),
        super::Reservation::Conflict => {
            return refuse(
                StatusCode::CONFLICT,
                "this idempotency_key was used for another request",
            )
        }
        super::Reservation::Busy => {
            return refuse(
                StatusCode::TOO_MANY_REQUESTS,
                "this device is already starting work",
            )
        }
    };
    let mut intent = who.clone();
    intent["action"] = json!("device_work_requested");
    intent["idempotency_key"] = json!(body.idempotency_key);
    intent["fingerprint"] = json!(hex(&print));
    intent["host"] = json!(target.alias);
    intent["project"] = json!(body.project);
    intent["pipeline"] = json!(pipeline);
    intent["work"] = json!(work);
    intent["request_bytes"] = json!(body.request.len());
    intent["at"] = json!(time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok());
    if !crate::dashboard::decisions::try_audit(state.decision_audit.as_ref(), intent).await {
        state.devices.finish_start(
            &device.id,
            &body.idempotency_key,
            "refused",
            Some("audit unavailable"),
        );
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "the audit could not be written; nothing was started",
        );
    }
    state
        .devices
        .note_folder_start(&start, &target.alias, &body.project);
    run_and_record(state, device, who, &body, &target, pipeline, start).await
}

/// Run the reserved start and record how it ended, in the store and the
/// audit.
async fn run_and_record(
    state: &AppState,
    device: &DeviceAuth,
    who: Value,
    body: &WorkBody,
    target: &Target,
    pipeline: String,
    start: super::Start,
) -> Response {
    let work = start.work.clone();
    // Every field, so a new one is a decision here, not a default.
    let request = WorkUpRequest {
        work: work.clone(),
        external: None,
        pipeline: Some(pipeline),
        workspace: None,
        cwd: Some(std::path::PathBuf::from(&body.project)),
        skill: None,
        body: Some(body.request.trim().to_owned()),
        context: None,
        no_ticket: true,
        dry_run: false,
        new_only: true,
        queue_lease: None,
        route_key: None,
        plan_config_revision: None,
        plan_directory_revision: None,
        plan_route: None,
        host: (!target.local).then(|| target.alias.clone()),
    };
    let outcome = match &state.device_work_up {
        Some(run) => run(request).await,
        None => {
            crate::dashboard::server::dashboard_work_up(state, &request, target.node.as_ref()).await
        }
    };
    if let Ok(report) = &outcome {
        if report["work"] == work {
            let person = crate::dashboard::turn_people::paired(&device.approved_by);
            crate::dashboard::turn_people::record_start(
                state,
                !target.local,
                target.node.as_ref(),
                report,
                person.as_deref(),
            )
            .await;
        }
    }
    // Only a request refused before anything ran is "failed". Any other
    // error can come after the Run was registered or an agent launched (a
    // nonzero exit, a lost answer): it may have started.
    let (end, detail) = match &outcome {
        Ok(_) => ("started", None),
        Err(WorkUpError::Invalid(message)) => ("failed", Some(message.clone())),
        Err(error) => ("unknown", Some(error.to_string())),
    };
    state
        .devices
        .finish_start(&device.id, &body.idempotency_key, end, detail.as_deref());
    if end == "failed" {
        state
            .devices
            .forget_folder_start(&device.id, &body.idempotency_key);
    }
    let mut result = who;
    result["action"] = json!("device_work_finished");
    result["idempotency_key"] = json!(body.idempotency_key);
    result["host"] = json!(target.alias);
    result["work"] = json!(work);
    result["state"] = json!(end);
    result["detail"] = json!(detail);
    super::routes::audit_entry(state, result).await;
    start_answer(&super::Start {
        state: end.into(),
        detail,
        ..start
    })
}

/// A unit's fields an `operate` device reads: no pane ids or sockets (a
/// capture names the agent by host and session).
const UNIT_FIELDS: &[&str] = &[
    "snooze_wake",
    "stale",
    "triage",
    "authority",
    "later_revision",
    "deferred_until",
    "id",
    "source",
    "runs",
    "title",
    "repo",
    "lane",
    "stages",
    "headline",
    "since",
    "last_change",
    "shown_time",
    "host_aliases",
    "agent_kinds",
    "handled_limit",
    "has_provider_approval",
    "orphan_helper",
    "probable_helper",
    "empty_session",
    "recent",
    "reviewed",
    // Its Looks Good key (a digest of id and revision): the app sends it
    // back so a mark never accepts a result that changed since.
    "review_key",
    "requested_by_person",
    "mine",
];

/// An agent reference's fields a device reads: the ones a unit's revisions
/// cover ([`crate::home_board::AGENT_REF_FIELDS`]).
use crate::home_board::AGENT_REF_FIELDS;

/// A backlog record's fields a device reads (no ticket reference).
const BACKLOG_FIELDS: &[&str] = &[
    "workspace",
    "work",
    "title",
    "line",
    "priority",
    "pipeline",
    "project",
];

/// A Text (a string, or `{key, …}` the app words) or a list of stages:
/// passed through when small, strings capped like every other field.
fn bounded_tree(value: &Value) -> Value {
    match value {
        Value::String(_) => bounded("", value).unwrap_or(Value::Null),
        Value::Array(items) => Value::Array(items.iter().map(bounded_tree).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), bounded_tree(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn agent_ref(value: &Value) -> Value {
    value.as_object().map_or(Value::Null, |agent| {
        let mut out = Map::new();
        for field in AGENT_REF_FIELDS {
            if let Some(v) = agent.get(*field) {
                out.insert((*field).to_owned(), bounded_tree(v));
            }
        }
        Value::Object(out)
    })
}

fn device_unit(item: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("kind".into(), json!("unit"));
    for field in UNIT_FIELDS {
        if let Some(v) = item.get(*field) {
            out.insert((*field).to_owned(), bounded_tree(v));
        }
    }
    for list in ["agents", "helpers"] {
        let refs: Vec<Value> = item
            .get(list)
            .and_then(Value::as_array)
            .map(|agents| agents.iter().map(agent_ref).collect())
            .unwrap_or_default();
        out.insert(list.into(), Value::Array(refs));
    }
    out.insert(
        "focus".into(),
        item.get("focus").map_or(Value::Null, agent_ref),
    );
    Value::Object(out)
}

/// A decision exactly as the queue lists it (the shared decoder reads it,
/// and the device decides what it read, never a cut copy; the queue bounds
/// its own entries as `/api/decisions` serves them), plus the host it is
/// on, whether it can be decided from here, and its project.
fn device_decision(item: &Map<String, Value>) -> Value {
    let mut entry = item
        .get("entry")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    entry.remove("from_socket");
    entry.remove("source_wait_since");
    for field in [
        "host",
        "actionable",
        "mine",
        "attention",
        "repo",
        "system",
        "authority",
        "triage",
        "snooze_wake",
        "later_revision",
        "older",
        "stale",
        "stale_close",
        "overdue",
        "deferred_until",
    ] {
        if let Some(v) = item.get(field) {
            entry.insert(field.to_owned(), bounded_tree(v));
        }
    }
    Value::Object(entry)
}

const TRIAGE_FIELDS: &[&str] = &[
    "batch_triage",
    "scheduled",
    "turn_targeting",
    "person_targeting",
    "bulk_older",
    "older_suggestions",
];

fn device_group(group: &Value) -> Value {
    let items: Vec<_> = group["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .map(|item| match item.get("type").and_then(Value::as_str) {
            Some("decision") => device_decision(item),
            _ => device_unit(item),
        })
        .collect();
    let mut projected = json!({
        "project": group.get("project"),
        "system": group.get("system"),
        "items": items,
    });
    if let Some(id) = group.get("project_id").and_then(Value::as_str) {
        projected["project_id"] = json!(id);
    }
    projected
}

/// The board's queue coverage per host, each with how many external cards
/// wait there for this device (a number only; absent where it is unknown).
fn decision_hosts(
    hosts: &Value,
    external_waiting: Option<&std::collections::HashMap<String, usize>>,
) -> Value {
    let mut hosts = bounded_tree(hosts);
    let Some(external_waiting) = external_waiting else {
        return hosts;
    };
    for host in hosts.as_array_mut().into_iter().flatten() {
        let Some(host) = host.as_object_mut() else {
            continue;
        };
        let alias = host
            .get("alias")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // A host whose count could not be read in full gets none.
        if let Some(count) = external_waiting.get(alias).copied() {
            host.insert("external_waiting".into(), json!(count));
        }
    }
    hosts
}

/// The board as an `operate` device sees it: units with only the fields
/// the app shows and no pane ids or sockets in their agent references, decisions as the queue lists
/// them (`kind` `human_request` / `review`), units as `kind: unit`, and the
/// decided items from the history for Finished.
pub(super) fn device_board(board: &Value, history: Option<&Value>) -> Value {
    project_board(board, history, true)
}

/// [`device_board`], or with `device: false` the same projection for the
/// operator's own `/api/decisions/turn`, exactly as before external counts:
/// external cards are dropped by the plain strip and nothing is recounted or
/// added.
pub(super) fn project_board(board: &Value, history: Option<&Value>, device: bool) -> Value {
    // A paired device never receives an external participant's card: its payload
    // (objectives, excerpts, private-repo grants, an external question's text) is
    // for the local owner only. Strip them from the lane groups before
    // projecting, matching the `/api/decisions` device filter — this covers the
    // `/api/decisions/turn` and `/api/device/home` routes, which project here.
    // The HISTORY (decided items) is stripped the same way, so a declined or
    // answered external card never reaches a device's "decided" list either.
    let mut owned = board.clone();
    // How many external cards wait for this device, per host: only that
    // number goes out (`decision_hosts[].external_waiting`), as counted by
    // `home::device_board_source` (unknown: absent).
    let external_waiting: Option<std::collections::HashMap<String, usize>> = device.then(|| {
        owned
            .get("external_counts")
            .and_then(|counts| serde_json::from_value(counts.clone()).ok())
            .unwrap_or_default()
    });
    // For a device the strip also takes the cards out of lane counts,
    // `counts` and the hosts' `unanswerable_count`, and drops groups it
    // emptied, so nothing else hints at them.
    if device {
        crate::dashboard::external_work::strip_external_from_board(&mut owned);
    } else {
        crate::dashboard::external_work::strip_external_for_device(&mut owned);
    }
    let board = &owned;
    let owned_history = history.map(|h| {
        let mut h = h.clone();
        crate::dashboard::external_work::strip_external_for_device(&mut h);
        h
    });
    let history = owned_history.as_ref();
    let lane = |name: &str| {
        let groups: Vec<Value> = board
            .pointer(&format!("/lanes/{name}/groups"))
            .and_then(Value::as_array)
            .map(|groups| groups.iter().map(device_group).collect())
            .unwrap_or_default();
        json!({"count": board.pointer(&format!("/lanes/{name}/count")), "groups": groups})
    };
    let hosts: Vec<Value> = board
        .get("hosts")
        .and_then(Value::as_array)
        .map(|hosts| {
            hosts
                .iter()
                .filter_map(Value::as_object)
                .map(|host| {
                    Value::Object(pick(
                        host,
                        &["alias", "local", "state", "error", "mode", "tend_version"],
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let decided: Vec<Value> = history
        .and_then(|h| h.get("hosts"))
        .and_then(Value::as_array)
        .map(|hosts| {
            hosts
                .iter()
                .map(|host| {
                    json!({
                        "alias": host.get("alias"),
                        "local": host.get("local"),
                        "unavailable": host.get("unavailable"),
                        // More exist than this page.
                        "truncated": host.pointer("/history/truncated"),
                        // The history's own items, as /api/decisions/history
                        // serves them.
                        "items": host.pointer("/history/items"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // Planned Work, to look at: a device cannot start one (that would name
    // an existing Work, which only the operator routes do).
    let backlog: Vec<Value> = board
        .get("backlog")
        .and_then(Value::as_array)
        .map(|records| {
            records
                .iter()
                .filter_map(Value::as_object)
                .map(|record| Value::Object(pick(record, BACKLOG_FIELDS)))
                .collect()
        })
        .unwrap_or_default();
    let mut projected = json!({
        "generated_at": board.get("generated_at"),
        "hosts": hosts,
        "backlog": backlog,
        "lanes": {
            "needs_you": lane("needs_you"), "running": lane("running"), "finished": lane("finished"),
            // Declared FYIs, outside Your turn (C1-A).
            "fyi": lane("fyi"),
        },
        "decided": decided,
        "decision_hosts": board
            .get("decision_hosts")
            .map(|hosts| decision_hosts(hosts, external_waiting.as_ref())),
        "agent_count": board.get("agent_count"),
        // Numbers only (apps/shared/Design/COUNTS.md): the lanes above may
        // be cut to fit, these never are.
        "counts": board.get("counts"),
        // Whether Looks Good marks were read: without them `finished`
        // counts every finished unit.
        "reviewed_marks": board.get("reviewed_marks"),
    });
    for &field in TRIAGE_FIELDS {
        if let Some(value) = board.get(field) {
            projected[field] = bounded_tree(value);
        }
    }
    for name in ["deferred", "needs_account", "waiting_on_you"] {
        if board["lanes"].get(name).is_some() {
            projected["lanes"][name] = lane(name);
        }
    }
    projected
}

/// `GET /api/device/home`: Home's board for an `operate` device.
pub(super) async fn home(
    State(state): State<AppState>,
    device: axum::Extension<super::DeviceAuth>,
) -> Response {
    let person = crate::dashboard::turn_people::paired(&device.approved_by);
    let actor = crate::dashboard::home::linked_operator(&state, &device.approved_by);
    let (board, history) = tokio::join!(
        crate::dashboard::home::device_board_source(&state, 100, &actor, false, person.as_deref()),
        // Only the filtered history is common. Rebuild the board and
        // permissions for each caller, and never retain a completed hit
        // for a later refresh at this layer.
        state.home_history.read(Duration::ZERO, async {
            Ok::<_, std::convert::Infallible>(std::sync::Arc::new(
                crate::dashboard::decisions::device_history_json(&state, 100, false).await,
            ))
        })
    );
    // Every host's cards and history combined: projected here, never read
    // back by the redactor (whose read-back limit would refuse a large one).
    let Ok(history) = history;
    let mut projected = device_board(&board, Some(&history));
    projected["followup_work"] = state.devices.work_board(&device.id);
    projected["remote_approvals"] = json!(crate::dashboard::decisions::remote_approvals(
        &state,
        Some(&device)
    ));
    crate::dashboard::server::projected_json(projected)
}

#[cfg(test)]
mod projected_tests {
    /// A paired device's Fleet snapshot combines every host's agents: it is
    /// projected by its handler and sent without the redactor's read-back.
    #[tokio::test]
    async fn a_devices_fleet_snapshot_is_projected_at_source() {
        let (runtime, _commands) =
            crate::fleet::FleetRuntime::new(std::sync::Arc::new(crate::fleet::FleetStore::new()));
        let state = crate::dashboard::server::AppState::new(
            crate::Store::shared(),
            std::sync::Arc::new(crate::dashboard::DashboardConfig::loopback_default()),
            std::sync::Arc::new(crate::tmux::scanner::PaneCache::new(
                std::time::Duration::from_secs(1),
            )),
            crate::session::PtySessionBackend::shared(),
        )
        .with_fleet(Some(runtime));
        let device = crate::dashboard::devices::DeviceAuth {
            id: "dev-a".into(),
            name: "phone".into(),
            approved_by: crate::dashboard::devices::ApprovedBy {
                credential: "token".into(),
                issuer: None,
                subject: None,
                email: None,
            },
            scope: crate::dashboard::devices::Scope::Operate,
            client: None,
        };
        let response = super::fleet(
            axum::extract::State(state),
            axum::Extension(device),
            axum::extract::Query(super::FleetQuery { chat_since: None }),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(response
            .extensions()
            .get::<crate::dashboard::server::ProjectedAtSource>()
            .is_some());
    }
}

#[cfg(test)]
mod target_tests {
    use serde_json::json;

    /// A host with an ordinary agent active an hour ago in `/w/plain` and one
    /// an external participant woke in `/w/woken`, active a minute or a day
    /// ago. A device's folder list keeps one order (the woken agent by its
    /// start), the operator's follows the wake.
    #[test]
    fn a_hidden_moment_never_orders_a_devices_folders() {
        let wake = format!(
            "[tend:dispatch-secret-1] @muse{}an update on your assignment.\n\nMerged?",
            crate::collaboration::EXTERNAL_NOTICE_MARK
        );
        let snapshot = |woken_at: &str| -> crate::fleet::FleetSnapshot {
            serde_json::from_value(json!({
                "generated_at": "2026-11-16T12:00:00Z",
                "hosts": [{
                    "alias": "mini", "local": false, "ssh_target": "jiun@mini", "labels": {},
                    "annotations": {}, "mode": "control", "state": "online",
                    "remote": {
                        "revision": 1, "observed_at": "2026-11-16T12:00:00Z", "sessions": [],
                        "backends": [], "panes": [],
                        "agents": [
                            {"kind": "claude_code", "agent_session_id": "plain", "pane": "%1",
                             "cwd": "/w/plain", "state": "idle",
                             "started_at": "2026-11-15T00:00:00Z",
                             "last_activity_at": "2026-11-16T11:00:00Z",
                             "state_entered_at": "2026-11-16T11:00:00Z"},
                            {"kind": "claude_code", "agent_session_id": "woken", "pane": "%2",
                             "cwd": "/w/woken", "state": "idle", "last_prompt": wake.clone(),
                             "started_at": "2026-11-14T00:00:00Z",
                             "last_activity_at": woken_at, "state_entered_at": woken_at},
                        ],
                    },
                }],
            }))
            .unwrap()
        };
        let folders = |woken_at: &str, device: bool| {
            super::target(&snapshot(woken_at), "mini", device)
                .unwrap_or_else(|(_, message)| panic!("{message}"))
                .projects
        };
        assert_eq!(
            folders("2026-11-16T11:59:00Z", true),
            folders("2026-11-15T11:00:00Z", true)
        );
        assert_eq!(
            folders("2026-11-16T11:59:00Z", true),
            ["/w/plain", "/w/woken"]
        );
        assert_eq!(
            folders("2026-11-16T11:59:00Z", false),
            ["/w/woken", "/w/plain"]
        );
        assert_eq!(
            folders("2026-11-15T11:00:00Z", false),
            ["/w/plain", "/w/woken"]
        );
    }
}

#[cfg(test)]
mod chat_route_tests {
    use super::*;

    #[test]
    fn chat_since_opens_only_this_devices_sealed_cursor() {
        assert_eq!(journal_since("dev-a", "start"), None);
        let sealed = chat_cursor::seal("dev-a", "e.3");
        assert_eq!(journal_since("dev-a", &sealed).as_deref(), Some("e.3"));
        // Another device's, or the journal's own unsealed: unknown, so gap.
        assert_eq!(journal_since("dev-b", &sealed).as_deref(), Some(""));
        assert_eq!(journal_since("dev-a", "e.0").as_deref(), Some(""));
    }

    #[test]
    fn chat_events_are_cut_like_the_snapshot() {
        let agent: crate::state::Agent = serde_json::from_value(json!({
            "kind": "claude_code", "agent_session_id": "s1", "pane": "%1",
            "state": "idle", "pid": 42, "cwd": "/w",
            "started_at": "2026-12-17T00:00:00Z",
            "state_entered_at": "2026-12-17T00:00:00Z",
            "last_activity_at": "2026-12-17T00:00:00Z",
            "last_response": "x".repeat(40_000),
            "last_response_at": "2026-12-17T00:00:01Z",
        }))
        .unwrap();
        let event = |host: &str| crate::fleet::ChatEvent {
            seq: 7,
            host: host.into(),
            local: true,
            public_view: false,
            agent: agent.clone(),
        };
        let snapshot = json!({ "hosts": [{ "alias": "mini", "local": true, "state": "online" }] });
        let events = chat_events(&[event("mini")], &snapshot).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["seq"], 7);
        assert_eq!(events[0]["host"], "mini");
        let shown = &events[0]["agent"];
        assert_eq!(shown["agent_session_id"], "s1");
        assert_eq!(shown["last_response_at"], "2026-12-17T00:00:01Z");
        assert!(shown["last_response"].as_str().unwrap().len() <= 16 * 1024 + 4);
        assert!(shown.get("pid").is_none());

        // A host that does not classify its own agents (or one the snapshot
        // no longer has): structure only, no free text, as in the snapshot.
        let events = chat_events(&[event("gone")], &snapshot).unwrap();
        let shown = &events[0]["agent"];
        assert_eq!(shown["agent_session_id"], "s1");
        assert!(shown.get("last_response").is_none());
    }

    /// An agent recorded from another host, carrying its host's own
    /// `public_omit` list (`last_prompt` private, `last_response` public).
    fn remote_event(local: bool, public_view: bool) -> crate::fleet::ChatEvent {
        let agent: crate::state::Agent = serde_json::from_value(json!({
            "kind": "claude_code", "agent_session_id": "s1", "pane": "%1",
            "state": "idle", "cwd": "/w",
            "started_at": "2026-12-17T00:00:00Z",
            "state_entered_at": "2026-12-17T00:00:00Z",
            "last_activity_at": "2026-12-17T00:00:00Z",
            "last_prompt": "private prompt",
            "last_response": "public answer",
            "last_response_at": "2026-12-17T00:00:01Z",
            "public_omit": ["last_prompt"],
        }))
        .unwrap();
        crate::fleet::ChatEvent {
            seq: 9,
            host: "mini".into(),
            local,
            public_view,
            agent,
        }
    }

    fn mini(local: bool, public_view: bool) -> Value {
        let capabilities: &[&str] = if public_view {
            &[crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY]
        } else {
            &[]
        };
        json!({ "hosts": [{
            "alias": "mini", "local": local, "state": "online",
            "capabilities": capabilities,
        }] })
    }

    fn shown(event: crate::fleet::ChatEvent, snapshot: &Value) -> Value {
        let events = chat_events(&[event], snapshot).unwrap();
        assert_eq!(events.len(), 1);
        let agent = events[0]["agent"].clone();
        assert_eq!(agent["agent_session_id"], "s1");
        assert!(agent.get("public_omit").is_none());
        agent
    }

    fn structure_only(agent: &Value) -> bool {
        agent.get("last_prompt").is_none() && agent.get("last_response").is_none()
    }

    #[test]
    fn a_public_view_events_own_list_applies_only_while_both_agree() {
        // Recorded from and still a classifying remote host: its own list.
        let agent = shown(remote_event(false, true), &mini(false, true));
        assert!(agent.get("last_prompt").is_none());
        assert_eq!(agent["last_response"], "public answer");

        // A remote record never shows a field its list omits, whatever the
        // snapshot now says of its alias.
        for snapshot in [
            mini(false, true),
            mini(false, false),
            mini(true, true),
            mini(true, false),
        ] {
            for public_view in [true, false] {
                let agent = shown(remote_event(false, public_view), &snapshot);
                assert!(
                    agent.get("last_prompt").is_none(),
                    "{snapshot} {public_view}"
                );
            }
        }

        // The host has since lost the public view: structure only.
        assert!(structure_only(&shown(
            remote_event(false, true),
            &mini(false, false)
        )));
        // The alias is gone: structure only.
        assert!(structure_only(&shown(
            remote_event(false, true),
            &json!({ "hosts": [] })
        )));
    }

    #[test]
    fn a_later_grant_or_alias_reuse_never_opens_an_earlier_record() {
        // Recorded before the host classified its own agents, which it does
        // now: still structure only, its list was never that host's view.
        assert!(structure_only(&shown(
            remote_event(false, false),
            &mini(false, true)
        )));

        // Recorded from a remote host whose alias now names this host: not
        // this host's row, so structure only (not the local scrub).
        assert!(structure_only(&shown(
            remote_event(false, false),
            &mini(true, false)
        )));
        assert!(structure_only(&shown(
            remote_event(false, true),
            &mini(true, true)
        )));

        // Recorded from this host whose alias now names a remote one, with
        // or without the public view: neither the local scrub nor a list.
        assert!(structure_only(&shown(
            remote_event(true, false),
            &mini(false, false)
        )));
        assert!(structure_only(&shown(
            remote_event(true, false),
            &mini(false, true)
        )));
        assert!(structure_only(&shown(
            remote_event(true, true),
            &mini(false, true)
        )));

        // Was and is this host: its own row's scrub, free text kept.
        let agent = shown(remote_event(true, false), &mini(true, false));
        assert_eq!(agent["last_prompt"], "private prompt");
        assert_eq!(agent["last_response"], "public answer");
    }
}

#[cfg(test)]
mod folder_name_tests {
    use super::{find_projects, similar_projects};

    /// A name macOS keeps decomposed (NFD) is found by the name a keyboard
    /// types (NFC) and the other way round, and listed as the host has it.
    #[test]
    fn a_decomposed_folder_name_is_found_by_its_composed_form() {
        // "한글-앱", composed and decomposed; "CAFÉ" and "café" likewise.
        let composed = "/w/\u{d55c}\u{ae00}-\u{c571}".to_owned();
        let decomposed =
            "/w/\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}-\u{110b}\u{1162}\u{11b8}"
                .to_owned();
        let accented = "/w/CAFE\u{301}".to_owned();
        assert_ne!(composed, decomposed);
        let name = |path: &str| path["/w/".len()..].to_owned();

        for stored in [&composed, &decomposed] {
            let folders = ["/w/other".to_owned(), stored.clone(), accented.clone()];
            for typed in [&composed, &decomposed] {
                // The whole path, the whole name, and the name's first word.
                let word = name(typed).split('-').next().unwrap().to_owned();
                for query in [typed.clone(), name(typed), word] {
                    assert_eq!(
                        find_projects(&folders, &query),
                        std::slice::from_ref(stored),
                        "{query}"
                    );
                }
                let asked = format!("/elsewhere/{}", name(typed));
                assert_eq!(
                    similar_projects(&folders, &asked),
                    std::slice::from_ref(stored)
                );
            }
            assert_eq!(
                find_projects(&folders, "caf\u{e9}"),
                std::slice::from_ref(&accented)
            );
        }
    }

    /// The first word counts letters as a person does: two syllables are too
    /// short to guess from in either form.
    #[test]
    fn a_short_first_word_is_short_in_either_form() {
        let folders = ["/w/\u{d55c}\u{ae00}-\u{c571}".to_owned()];
        for word in [
            "\u{d55c}\u{ae00}",
            "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}",
        ] {
            assert!(similar_projects(&folders, &format!("/w/{word}-other")).is_empty());
        }
    }
}
