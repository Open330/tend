//! HTTP routes for device pairing.
//!
//! | Route | Who | What |
//! | --- | --- | --- |
//! | `POST /auth/devices/request` | a device | a device code (secret) and a user code (shown) |
//! | `POST /auth/devices/token` | the device holding the device code | pending, or its token once approved |
//! | `POST /api/devices/pairing-qr` | operator | the QR matrix for a dashboard HTTPS origin |
//! | `POST /api/devices/lookup` | operator | the request with this user code, granting nothing |
//! | `POST /api/devices/approve` | operator | approve the request with this user code, granting a scope up to what it asked |
//! | `GET /api/devices` | operator | paired devices |
//! | `POST /api/devices/{id}/remove` | operator | unpair one |
//! | `POST /api/devices/remove-all` | operator | unpair every device |
//! | `POST /api/devices/{id}/limit` | operator | limit a device to deciding (never widening a `read` one), keeping it paired |
//! | `GET /api/device` | that device | who it is |
//! | `POST /api/device/forget` | that device | unpair itself (sign out) |
//! | `GET /api/device/hosts` | that device, any scope | hosts' names, reachability, versions and agent counts by state |
//! | `POST /api/device/push` | that device | register its APNs token for notifications |
//! | `POST /api/device/push/remove` | that device | drop that registration |
//! | `GET /api/device/fleet` | that device, `operate` | the Fleet snapshot, cut down |
//! | `POST /api/device/capture` | that device, `operate` | one agent's recent output |
//! | `GET /api/device/work-options` | that device, `operate` | a host's pipelines and projects |
//! | `POST /api/device/work` | that device, `operate` | start new work (create-only) |
//! | `POST /api/device/followup` | that device, `operate` | a follow-up to one existing session (`allow_session_followup`) |
//! | `GET /api/device/followup/{id}` | that device, `operate` | one of its follow-ups: `accepted`, `delivered` or `failed` |
//! | `POST /api/device/home/reviewed` | that device, `operate` | Looks Good on a finished unit, checked against the board |
//!
//! The decision routes accept a device token through the dashboard's
//! decision gate (`server.rs`), not here. Requests, approvals, issued
//! tokens and removals are written to the decision audit (never a code or
//! a token).
use super::{ApprovedBy, DeviceAuth, Poll, Scope};
use crate::dashboard::server::AppState;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Extension, Router,
};
use serde::Deserialize;
use serde_json::json;

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(in crate::dashboard) async fn audit_entry(state: &AppState, entry: serde_json::Value) {
    audit(state, entry).await;
}

async fn audit(state: &AppState, entry: serde_json::Value) {
    let mut entry = entry;
    entry["at"] = json!(time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok());
    crate::dashboard::decisions::audit(state.decision_audit.as_ref(), entry).await;
}

/// The unauthenticated half: a device asks, then polls. Bodies are small.
pub(in crate::dashboard) fn pairing_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/auth/devices/request",
            post(request).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/auth/devices/token",
            post(token).layer(DefaultBodyLimit::max(1024)),
        )
        .layer(middleware::map_response(no_store))
}

/// Operator management. Mounted inside the operator write layer, so these
/// need the dashboard token or an operator session with the CSRF proof.
pub(in crate::dashboard) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/api/devices", get(list))
        .route(
            "/api/devices/pairing-qr",
            post(pairing_qr).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/devices/lookup",
            post(lookup).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/devices/approve",
            post(approve).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/api/devices/remove-all", post(remove_all))
        .route("/api/devices/{id}/remove", post(remove))
        .route("/api/devices/{id}/limit", post(limit))
        .layer(middleware::map_response(no_store))
}

/// A device's own routes: only a device token reaches them.
pub(in crate::dashboard) fn device_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/device", get(whoami))
        .route("/api/device/forget", post(forget))
        // The read-safe hosts summary: any scope (`operate` also has the
        // full cut-down snapshot at `/api/device/fleet`).
        .route("/api/device/hosts", get(super::operate::hosts))
        .route(
            "/api/device/push",
            post(push_register).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/device/push/remove",
            post(push_remove).layer(DefaultBodyLimit::max(1024)),
        )
        .layer(middleware::from_fn_with_state(state, device_only))
        .layer(middleware::map_response(no_store))
}

/// The device named by the request's bearer token, if any. Only a
/// dashboard with a token pairs devices.
pub(in crate::dashboard) fn device_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<DeviceAuth> {
    state.config.token.as_ref()?;
    state.devices.authenticate(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
    )
}

/// The routes an `operate` device adds, each an exact path (never a
/// prefix: `/api/device` also prefixes `/api/devices`). A device without
/// `operate` gets 403, never 401, which the app reads as "removed".
pub(in crate::dashboard) fn operate_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/device/fleet", get(super::operate::fleet))
        .route("/api/device/home", get(super::operate::home))
        .route(
            "/api/device/capture",
            post(super::operate::capture).layer(DefaultBodyLimit::max(1024)),
        )
        // A follow-up to one existing session (`allow_session_followup`).
        .route(
            "/api/device/followup",
            post(super::followup::send).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route("/api/device/followup/{id}", get(super::followup::get))
        .route(
            "/api/device/work-options",
            get(super::operate::work_options),
        )
        .route(
            "/api/device/work",
            post(super::operate::work).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/device/task-preview",
            post(super::super::task_start::preview).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/device/task-start",
            post(super::super::task_start::device_start).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        // Looks Good on a finished unit, as Home's operator route does it.
        .route(
            "/api/device/home/reviewed",
            post(super::super::home::reviewed_handler).layer(DefaultBodyLimit::max(1024)),
        )
        // Create PR and Clean up on an accepted task (C2-C).
        .route(
            "/api/device/tasks/{workspace}/{work}/pr",
            post(super::super::task_finish::pr).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/device/tasks/{workspace}/{work}/commit",
            post(super::super::task_finish::commit).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/device/tasks/{workspace}/{work}/cleanup",
            post(super::super::task_finish::cleanup).layer(DefaultBodyLimit::max(1024)),
        )
        .layer(middleware::from_fn_with_state(state.clone(), operate_only))
        .layer(middleware::from_fn_with_state(state, device_only))
        .layer(middleware::map_response(no_store))
}

async fn operate_only(State(state): State<AppState>, req: Request, next: Next) -> Response {
    match req.extensions().get::<DeviceAuth>() {
        Some(auth) if auth.scope == Scope::Operate => next.run(req).await,
        Some(auth) => {
            // A device that may only decide tried more: worth a line.
            let mut entry = super::operate::device_actor(auth);
            entry["action"] = json!("device_operate_refused");
            entry["path"] = json!(req.uri().path());
            entry["status"] = json!(403);
            audit(&state, entry).await;
            error(
                StatusCode::FORBIDDEN,
                "this device may only decide; pair it again with hosts and new work",
            )
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn device_only(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let auth = device_auth(&state, req.headers()).ok_or(StatusCode::UNAUTHORIZED)?;
    req.extensions_mut().insert(auth);
    Ok(next.run(req).await)
}

#[derive(Deserialize)]
struct RequestBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    platform: String,
    /// `operate` to ask for hosts and new work; anything else is `decide`.
    #[serde(default)]
    scope: String,
}

#[derive(Deserialize)]
struct PairingQr {
    origin: String,
}

async fn pairing_qr(State(state): State<AppState>, Json(body): Json<PairingQr>) -> Response {
    if state.config.token.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(origin) = url::Url::parse(&body.origin) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let reachable_address = match origin.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host != "localhost" && !host.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => !ip.is_loopback() && !ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            !ip.is_loopback()
                && !ip.is_unspecified()
                && !ip
                    .to_ipv4_mapped()
                    .is_some_and(|ip| ip.is_loopback() || ip.is_unspecified())
        }
        None => false,
    };
    if origin.scheme() != "https"
        || !reachable_address
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let address = origin.origin().ascii_serialization();
    let Ok(code) = qrcode::QrCode::new(address.as_bytes()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let width = code.width();
    let modules: Vec<_> = code
        .into_colors()
        .into_iter()
        .map(|color| color == qrcode::Color::Dark)
        .collect();
    Json(json!({ "address": address, "width": width, "modules": modules })).into_response()
}

async fn request(State(state): State<AppState>, body: Bytes) -> Response {
    if state.config.token.is_none() {
        return error(StatusCode::NOT_FOUND, "device pairing is unavailable");
    }
    let Ok(body) = serde_json::from_slice::<RequestBody>(&body) else {
        return error(StatusCode::BAD_REQUEST, "expected {\"name\": \"...\"}");
    };
    let Some((device_code, user_code, expires_in, interval)) =
        state
            .devices
            .request(&body.name, &body.platform, Scope::from_stored(&body.scope))
    else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many devices are waiting to be paired; try again in a few minutes",
        );
    };
    (
        StatusCode::CREATED,
        Json(json!({
            "device_code": device_code,
            "user_code": format!("{}-{}", &user_code[..4], &user_code[4..]),
            "expires_in": expires_in,
            "interval": interval,
            "work_start": state.config.allow_work_start,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct TokenBody {
    device_code: String,
}

async fn token(State(state): State<AppState>, body: Bytes) -> Response {
    if state.config.token.is_none() {
        return error(StatusCode::NOT_FOUND, "device pairing is unavailable");
    }
    let Ok(body) = serde_json::from_slice::<TokenBody>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "expected {\"device_code\": \"...\"}",
        );
    };
    match state.devices.poll(&body.device_code) {
        Poll::Pending => (
            StatusCode::ACCEPTED,
            Json(json!({ "status": "pending", "interval": super::POLL_INTERVAL_SECS })),
        )
            .into_response(),
        Poll::Issued(device, token) => {
            tracing::info!(device = %device.id, name = %device.name, "dashboard device paired");
            audit(
                &state,
                json!({
                    "by": super::Device::label(&device.name, &device.id),
                    "action": "device_paired", "id": device.id, "name": device.name,
                    "platform": device.platform, "approved_by": device.approved_by,
                    "scope": device.scope, "status": 201,
                }),
            )
            .await;
            (
                StatusCode::CREATED,
                Json(json!({
                    "device": { "id": device.id, "name": device.name, "platform": device.platform },
                    "token": token,
                    "scope": device.scope.names(),
                })),
            )
                .into_response()
        }
        // An external participant is approved and polled through the remote
        // MCP OAuth flow, which mints `tex_`/`ter_` tokens itself. A phone
        // polling here never carries a client, so `approve_as` never marks
        // its request external; should one arrive, it is not a device token.
        Poll::External { .. } => error(
            StatusCode::CONFLICT,
            "this request was approved as an external participant; connect it through its MCP app",
        ),
        Poll::Invalid => error(
            StatusCode::UNAUTHORIZED,
            "this pairing request is unknown, expired or already used; start again",
        ),
        Poll::Full => error(
            StatusCode::CONFLICT,
            "this dashboard has as many paired devices as it allows; remove one first",
        ),
        Poll::Storage(message) => {
            tracing::warn!(%message, "dashboard device store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the device store is unavailable",
            )
        }
    }
}

/// Who is approving: the token or the signed-in operator.
fn approved_by(state: &AppState, headers: &HeaderMap) -> ApprovedBy {
    match crate::dashboard::operator::authenticate(
        state.config.token.as_deref(),
        &state.operator,
        headers,
    ) {
        Some(crate::dashboard::operator::OperatorAuth::Session) => {
            let account = state.operator.account(headers);
            ApprovedBy {
                credential: "session".into(),
                issuer: account.as_ref().map(|a| a.0.clone()),
                subject: account.as_ref().map(|a| a.1.clone()),
                email: account.and_then(|a| a.2),
            }
        }
        _ => ApprovedBy {
            credential: "token".into(),
            issuer: None,
            subject: None,
            email: None,
        },
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookupBody {
    user_code: String,
}

/// What the device behind a code is and asks for, before anything is
/// granted: the operator approves that exact request next.
async fn lookup(State(state): State<AppState>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<LookupBody>(&body) else {
        return error(StatusCode::BAD_REQUEST, "expected {\"user_code\": \"...\"}");
    };
    match state.devices.lookup(&body.user_code) {
        Some(view) => Json(json!({ "request": view })).into_response(),
        None => error(
            StatusCode::NOT_FOUND,
            "no device is waiting with that code; check it on the device",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveBody {
    user_code: String,
    /// What the operator grants; absent (an older dashboard page) is
    /// `decide`. The device gets this or what it asked for, whichever is
    /// less.
    #[serde(default)]
    scope: Option<String>,
    /// Approve as an external participant rather than a device. Only a
    /// remote MCP authorization (which carries a client) may; on any other
    /// request this is ignored and a device is approved.
    #[serde(default)]
    external: bool,
    /// The external participant's name (e.g. `dots`) when `external`.
    #[serde(default)]
    external_name: Option<String>,
    /// The external participant's kind: `agent` (default) or `human`.
    #[serde(default)]
    external_kind: Option<String>,
}

async fn approve(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<ApproveBody>(&body) else {
        return error(StatusCode::BAD_REQUEST, "expected {\"user_code\": \"...\"}");
    };
    let grant = Scope::from_stored(body.scope.as_deref().unwrap_or("decide"));
    let by = approved_by(&state, &headers);
    let principal = if body.external {
        super::Principal::External {
            name: body
                .external_name
                .clone()
                .unwrap_or_else(|| "participant".to_owned()),
            kind: match body.external_kind.as_deref() {
                Some("human") => "human".to_owned(),
                _ => "agent".to_owned(),
            },
        }
    } else {
        super::Principal::Device
    };
    match state
        .devices
        .approve_as(&body.user_code, by.clone(), grant, principal)
    {
        super::Approval::Approved(view) => {
            let external = body.external && view.external_eligible;
            audit(
                &state,
                json!({
                    "by": by, "action": "device_approved", "name": view.name,
                    "platform": view.platform, "scope": view.scope,
                    "principal": if external { "external" } else { "device" },
                    "status": 200,
                }),
            )
            .await;
            Json(json!({
                "approved": {
                    "name": view.name, "platform": view.platform, "scope": view.scope,
                    "principal": if external { "external" } else { "device" },
                }
            }))
            .into_response()
        }
        super::Approval::NotExternalEligible => {
            // Asked to approve a phone pairing as external: refuse, never a
            // device. The owner was handed a non-MCP code by mistake (or a
            // fail-open attempt).
            audit(
                &state,
                json!({
                    "by": by, "action": "external_approve_refused",
                    "reason": "not_external_eligible", "status": 409,
                }),
            )
            .await;
            error(
                StatusCode::CONFLICT,
                "that pairing request is not a remote MCP authorization; it cannot be approved as an external participant",
            )
        }
        super::Approval::Unknown => error(
            StatusCode::NOT_FOUND,
            "no device is waiting with that code; check it on the device",
        ),
    }
}

async fn list(State(state): State<AppState>) -> Response {
    Json(json!({
        "devices": state.devices.list(),
        "push": state.push.operator_view(),
        "remote_mcp": remote_mcp_view(&state),
    }))
    .into_response()
}

/// For the Access page's card that connects a cloud assistant: whether remote
/// MCP is on and its `/mcp` URL, or whether this dashboard could turn it
/// on (`eligible`). Operator-only, like the rest of this list.
fn remote_mcp_view(state: &AppState) -> serde_json::Value {
    match &state.config.remote_mcp_origin {
        Some(origin) => {
            json!({ "enabled": true, "url": format!("{origin}/mcp"), "eligible": true })
        }
        None => json!({
            "enabled": false,
            "url": null,
            "eligible": state.config.remote_mcp_candidate_origin().is_some(),
        }),
    }
}

/// Revoke the external participants linked to `devices` (the external role
/// goes with its device). The device token is already dead, so a linked
/// participant can no longer act; this also closes its engagements. A failed
/// revoke is logged and audited, never fails the unpairing: the owner can
/// retry with `tend external revoke`.
async fn revoke_linked(state: &AppState, devices: &[String], by: &serde_json::Value) {
    for id in state.external.linked_participants(devices) {
        let outcome = crate::dashboard::external::revoke_participant_now(state, &id).await;
        let status = match outcome {
            crate::dashboard::external::Revoked::Done
            | crate::dashboard::external::Revoked::Unknown => 200,
            _ => {
                tracing::warn!(participant = %id, "linked external participant not revoked with its device");
                503
            }
        };
        audit(
            state,
            json!({
                "by": by, "action": "external_participant_revoked", "id": id,
                "reason": "device_removed", "status": status,
            }),
        )
        .await;
    }
}

async fn unpair(state: &AppState, id: &str, by: serde_json::Value) -> Response {
    match state.devices.remove(id) {
        Ok(true) => {
            tracing::info!(device = %id, "dashboard device removed");
            audit(
                state,
                json!({ "by": by, "action": "device_removed", "id": id, "status": 200 }),
            )
            .await;
            revoke_linked(state, &[id.to_owned()], &by).await;
            Json(json!({ "removed": id })).into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "no such device"),
        Err(e) => {
            tracing::warn!(error = %e, "dashboard device store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the device store is unavailable",
            )
        }
    }
}

async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let by = json!(approved_by(&state, &headers));
    unpair(&state, &id, by).await
}

async fn remove_all(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let before: Vec<String> = state.devices.list().into_iter().map(|d| d.id).collect();
    match state.devices.remove_all() {
        Ok(count) => {
            let by = json!(approved_by(&state, &headers));
            audit(
                &state,
                json!({
                    "by": by, "action": "devices_removed_all",
                    "count": count, "status": 200,
                }),
            )
            .await;
            revoke_linked(&state, &before, &by).await;
            Json(json!({ "removed": count })).into_response()
        }
        Err(e) => {
            tracing::warn!(error = %e, "dashboard device store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the device store is unavailable",
            )
        }
    }
}

async fn whoami(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
) -> Response {
    // What an `operate` device can use here beyond the hosts.
    // Answers and review decisions take a submission key and the item's
    // generation, with a receipt back (`decision_submission_v1`).
    // A kept submission is checked without resending it
    // (`decision_submission_check_v1`, POST /api/decisions/submissions).
    let mut features: Vec<&str> = if device.scope == Scope::Read {
        Vec::new()
    } else {
        vec!["decision_submission", "decision_submission_check"]
    };
    if device.scope == Scope::Operate {
        // Home's board (GET /api/device/home), the Mac's lanes for the app.
        features.push("home");
        // Create PR and Clean up on this host's accepted tasks (C2-C).
        features.push("task_finish");
        if state.fleet.is_some() {
            features.extend(["capture", "work"]);
            // A follow-up to an existing session (POST /api/device/followup).
            if state.config.allow_session_followup {
                features.push("followup");
            }
        }
    } else {
        features.push("home_turn");
    }
    Json(json!({
        "device": { "id": device.id, "name": device.name },
        "approved_by": device.approved_by,
        "scope": device.scope.names(),
        "features": features,
        "push": state.push.device_view(),
        // What this device registered, so the app sends a registration
        // only when the host lacks it or holds another one: the
        // fingerprint of token, environment and channel (never the
        // token), and the content it asked for. `null` when none.
        "push_registration": state.devices.push_of(&device.id).map(|row| json!({
            "registration": row.registration(),
            "content": row.content,
        })),
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PushBody {
    token: String,
    environment: String,
    #[serde(default)]
    content: bool,
}

/// An APNs device token: hex, 16 to 100 bytes, lower-cased.
fn push_token(token: &str) -> Option<String> {
    let valid = token.len().is_multiple_of(2)
        && (32..=200).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then(|| token.to_ascii_lowercase())
}

/// `POST /api/device/push`: register this device's APNs token. Push off,
/// or an environment the key is not for, stores nothing.
async fn push_register(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    body: Bytes,
) -> Response {
    let Ok(body) = serde_json::from_slice::<PushBody>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "expected {\"token\": \"<hex>\", \"environment\": \"production\" | \"development\", \"content\": false}",
        );
    };
    let Some(token) = push_token(&body.token) else {
        return error(
            StatusCode::BAD_REQUEST,
            "token must be the APNs device token as hex, 16 to 100 bytes",
        );
    };
    let Some(environment) = crate::dashboard::push::Environment::parse(&body.environment) else {
        return error(
            StatusCode::BAD_REQUEST,
            "environment must be \"production\" or \"development\"",
        );
    };
    if !state.push.enabled() {
        return Json(json!({ "enabled": false, "reason": "off" })).into_response();
    }
    if !state.push.allows(environment) {
        return Json(json!({ "enabled": false, "reason": "environment" })).into_response();
    }
    let effective = body.content && state.push.allow_content();
    match state
        .devices
        .register_push(&device.id, &token, environment.as_str(), body.content)
    {
        Ok(super::PushRegistered::Stored(row)) => {
            audit(
                &state,
                json!({
                    "by": super::Device::label(&device.name, &device.id),
                    "action": "push_register", "id": device.id,
                    "environment": row.environment, "content": row.content,
                    "content_effective": effective, "status": 200,
                }),
            )
            .await;
            Json(json!({
                "enabled": true,
                "content": effective,
                "channel": row.channel,
                "ref_key": base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    &row.ref_key,
                ),
            }))
            .into_response()
        }
        Ok(super::PushRegistered::NoDevice) => StatusCode::UNAUTHORIZED.into_response(),
        Ok(super::PushRegistered::Full) => error(
            StatusCode::CONFLICT,
            "this dashboard has as many push registrations as it allows",
        ),
        Err(e) => {
            tracing::warn!(error = %e, "dashboard device store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the device store is unavailable",
            )
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyBody {}

/// `POST /api/device/push/remove`: drop this device's registration.
async fn push_remove(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
    body: Bytes,
) -> Response {
    if !body.is_empty() && serde_json::from_slice::<EmptyBody>(&body).is_err() {
        return error(StatusCode::BAD_REQUEST, "expected no body, or {}");
    }
    match state.devices.remove_push(&device.id) {
        Ok(removed) => {
            if removed {
                audit(
                    &state,
                    json!({
                        "by": super::Device::label(&device.name, &device.id),
                        "action": "push_remove", "id": device.id, "status": 200,
                    }),
                )
                .await;
            }
            Json(json!({ "removed": removed })).into_response()
        }
        Err(e) => {
            tracing::warn!(error = %e, "dashboard device store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the device store is unavailable",
            )
        }
    }
}

async fn limit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    match state.devices.limit(&id) {
        Ok(true) => {
            // `decide`, or `read` for a device that could already do less.
            let scope = state
                .devices
                .list()
                .into_iter()
                .find(|device| device.id == id)
                .map_or(Scope::Decide, |device| device.scope);
            audit(
                &state,
                json!({
                    "by": approved_by(&state, &headers), "action": "device_limited",
                    "id": id, "scope": scope, "status": 200,
                }),
            )
            .await;
            Json(json!({ "limited": id, "scope": scope })).into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "no such device"),
        Err(e) => {
            tracing::warn!(error = %e, "dashboard device store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the device store is unavailable",
            )
        }
    }
}

async fn forget(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceAuth>,
) -> Response {
    let by = json!(super::Device::label(&device.name, &device.id));
    unpair(&state, &device.id, by).await
}
