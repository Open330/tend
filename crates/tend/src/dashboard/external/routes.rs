//! Owner-only HTTP routes for external participants and engagements.
//!
//! | Route | Who | What |
//! | --- | --- | --- |
//! | `GET /api/external/participants` | operator | every participant, revoked ones included |
//! | `POST /api/external/participants/{id}/revoke` | operator | revoke one participant and close its engagements |
//! | `POST /api/external/participants/link` | operator | give a paired device the external role (a participant linked to it) |
//! | `GET /api/external/engagements` | operator | every engagement, closed ones included |
//! | `POST /api/external/engagements` | operator | open one engagement for a participant on a Work |
//!
//! These are mounted inside the operator write layer (`server.rs`), so they
//! need the dashboard token or an operator session with the CSRF proof, just
//! like the device admin routes. Participant creation is not here: a
//! participant is minted by approving a remote MCP authorization as external
//! in the OAuth flow (`POST /api/devices/approve` with `external: true`).
//! Approvals, revocations and openings are written to the decision audit
//! (never a token, never a request body).

use super::{Action, Engagement, InputLevel};
use crate::dashboard::server::AppState;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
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

async fn audit(state: &AppState, entry: serde_json::Value) {
    let mut entry = entry;
    entry["at"] = json!(time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok());
    crate::dashboard::decisions::audit(state.decision_audit.as_ref(), entry).await;
}

/// Who is acting: the token or the signed-in operator. Mirrors the device
/// admin routes' `approved_by`, reduced to the label this module records.
fn created_by(state: &AppState, headers: &HeaderMap) -> String {
    match crate::dashboard::operator::authenticate(
        state.config.token.as_deref(),
        &state.operator,
        headers,
    ) {
        Some(crate::dashboard::operator::OperatorAuth::Session) => "owner-session".to_owned(),
        _ => "owner-cli".to_owned(),
    }
}

/// Operator management of external participants and engagements. Mounted
/// inside the operator write layer, so these need the dashboard token or an
/// operator session with the CSRF proof.
pub(in crate::dashboard) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/api/external/participants", get(list_participants))
        .route(
            "/api/external/participants/{id}/revoke",
            post(revoke_participant),
        )
        .route(
            "/api/external/participants/link",
            post(link_device).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/external/engagements", get(list_engagements))
        .route(
            "/api/external/engagements",
            post(open_engagement).layer(DefaultBodyLimit::max(4 * 1024)),
        )
        .route(
            "/api/external/engagements/{id}/revoke",
            post(revoke_engagement),
        )
        .layer(middleware::map_response(no_store))
}

/// This host's node id, the only host an engagement may run on in P1 (a
/// single local host; remote hosts are P4). `None` when it cannot be read.
fn local_node(state: &AppState) -> Option<String> {
    if let Some(node) = state.proof_node.clone() {
        return Some(node);
    }
    crate::paths::default_node_id_file()
        .map(|path| crate::fleet::load_or_create_node_id(&path))
        .and_then(Result::ok)
        .map(|node| node.to_string())
}

async fn list_participants(State(state): State<AppState>) -> Response {
    // Participants first, then devices: a device linked in between is then
    // seen as paired, never falsely as removed.
    let participants = state.external.participants();
    let paired: Vec<String> = state.devices.list().into_iter().map(|d| d.id).collect();
    let participants: Vec<serde_json::Value> = participants
        .into_iter()
        .map(|p| {
            let device_paired = p.device.as_ref().map(|d| paired.contains(d));
            let mut value = json!(p);
            if let Some(paired) = device_paired {
                value["device_paired"] = json!(paired);
            }
            value
        })
        .collect();
    Json(json!({ "participants": participants })).into_response()
}

async fn list_engagements(State(state): State<AppState>) -> Response {
    // Each with its text allowance, if the owner gave it one. When those
    // cannot be read the list says so rather than showing none.
    let allowances = state.outbound.allowances();
    let at = time::OffsetDateTime::now_utc().unix_timestamp();
    let engagements: Vec<serde_json::Value> = state
        .external
        .engagements()
        .into_iter()
        .map(|engagement| {
            let allowance = allowances.as_ref().ok().and_then(|a| a.get(&engagement.id));
            let closed = engagement.revoked_at.is_some() || engagement.expires_at <= at;
            let mut value = json!(engagement);
            if let Some(allowance) = allowance {
                value["text_allowance"] = json!(allowance);
                if closed {
                    value["text_allowance"]["remaining"] = json!(0);
                }
            }
            value
        })
        .collect();
    let mut answer = json!({ "engagements": engagements });
    if allowances.is_err() {
        answer["text_allowances_unavailable"] = json!(true);
    }
    Json(answer).into_response()
}

async fn revoke_participant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    // B's ordering contract: close the mailbox endpoints BEFORE committing the
    // revoke; the durable closed marker is the fence. Phase 1 drops the
    // participant's authority in memory under the registry lock, so no new
    // engagement can open after it, and returns every engagement that was live
    // to close. If a close fails we return 503 and never commit the durable
    // revoke (in-memory denial stays — fail closed). Only once every endpoint
    // is closed do we commit.
    let Some(mut affected) = state.external.begin_revoke_participant(&id) else {
        return error(StatusCode::NOT_FOUND, "no such live external participant");
    };
    // A re-snapshot guards the race where an engagement was opened between the
    // caller's view and phase 1: phase 1 refuses new opens, so anything that
    // slipped in just before is caught here and closed too before the commit.
    for e in state.external.engagements() {
        if e.participant_id == id && !affected.iter().any(|a| a.id == e.id) {
            affected.push(e);
        }
    }
    if close_engagement_endpoints(&state, &affected, "participant revoked")
        .await
        .is_err()
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not close the participant's mailbox endpoints; revoke not committed (retry)",
        );
    }
    match state.external.revoke_participant(&id) {
        Ok(true) => {
            tracing::info!(participant = %id, "external participant revoked");
            audit(
                &state,
                json!({
                    "by": created_by(&state, &headers),
                    "action": "external_participant_revoked", "id": id, "status": 200,
                }),
            )
            .await;
            Json(json!({ "revoked": id })).into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "no such live external participant"),
        Err(e) => {
            tracing::warn!(error = %e, "external participant store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "revoke was not saved; retry (the external participant store is unavailable)",
            )
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkBody {
    /// The paired device's id, or its name when exactly one device has it.
    device: String,
    /// The participant's name, for example `muse` (what agents call as `@muse`).
    name: String,
    /// `agent` (default) or `human`.
    #[serde(default)]
    kind: Option<String>,
}

/// Give a paired device the external-participant role: its own token then
/// also sees the `ext_*` tools and receives assignments sent to `@name`.
async fn link_device(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<LinkBody>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "expected {\"device\": \"...\", \"name\": \"...\"}",
        );
    };
    let kind = match body.kind.as_deref() {
        None | Some("agent") => super::ParticipantKind::Agent,
        Some("human") => super::ParticipantKind::Human,
        Some(_) => return error(StatusCode::BAD_REQUEST, "kind is agent or human"),
    };
    if body.name.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "name is required");
    }
    let devices = state.devices.list();
    let device = if let Some(device) = devices.iter().find(|d| d.id == body.device) {
        device
    } else {
        let mut named = devices.iter().filter(|d| d.name == body.device);
        match (named.next(), named.next()) {
            (Some(device), None) => device,
            (Some(_), Some(_)) => {
                return error(
                    StatusCode::CONFLICT,
                    "more than one device has that name; name it by id",
                )
            }
            _ => return error(StatusCode::NOT_FOUND, "no such paired device"),
        }
    };
    match state.external.link_device(&body.name, kind, &device.id) {
        Ok(Ok(participant)) => {
            audit(
                &state,
                json!({
                    "by": created_by(&state, &headers),
                    "action": "external_device_linked", "id": participant.id,
                    "device": device.id, "status": 200,
                }),
            )
            .await;
            Json(json!({ "participant": participant })).into_response()
        }
        Ok(Err(super::LinkRefusal::AlreadyLinked)) => error(
            StatusCode::CONFLICT,
            "that device already has an external participant; revoke it first",
        ),
        Ok(Err(super::LinkRefusal::Full)) => error(
            StatusCode::CONFLICT,
            "too many external participants; revoke one first",
        ),
        Err(e) => {
            tracing::warn!(error = %e, "external participant store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the external participant store is unavailable",
            )
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenBody {
    /// The participant's id or name.
    participant: String,
    /// The host the engagement runs on. Absent is the configured node or
    /// `"local"`.
    #[serde(default)]
    host_node: Option<String>,
    workspace: String,
    work: String,
    /// When the engagement stops working, unix seconds.
    expires_at: i64,
    /// Allowed actions: `converse`, `text_result`, `patch`.
    #[serde(default)]
    actions: Vec<String>,
    /// What may go out as the Work's input: `repo`, `excerpts` (default) or
    /// `private_repo`.
    #[serde(default)]
    input_level: Option<String>,
}

/// The validated pieces of an open request.
struct ValidatedOpen {
    participant: super::Participant,
    actions: Vec<Action>,
    /// The host the engagement is pinned to (this node in P1).
    node: String,
    input_level: InputLevel,
}

/// Resolve the participant, parse the actions, check the expiry window and
/// the host, and settle the input level — or the status and message to
/// refuse with (kept small so the handler just builds the Response).
fn validate_open(
    state: &AppState,
    body: &OpenBody,
) -> Result<ValidatedOpen, (StatusCode, &'static str)> {
    let participant = match state.external.resolve_participant(&body.participant) {
        super::ParticipantResolve::One(p) => p,
        super::ParticipantResolve::Ambiguous => {
            return Err((
                StatusCode::CONFLICT,
                "more than one live external participant has that name; name it by id (tend external list)",
            ))
        }
        super::ParticipantResolve::None => {
            return Err((
                StatusCode::NOT_FOUND,
                "no such live external participant; list them with `tend external list`",
            ))
        }
    };
    let mut actions = Vec::new();
    for name in &body.actions {
        match Action::parse_public(name) {
            Some(action) => actions.push(action),
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "actions must be any of converse, text_result, patch",
                ))
            }
        }
    }
    if actions.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "name at least one action: converse, text_result or patch",
        ));
    }
    // The expiry must be in the future and no further out than the cap.
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if body.expires_at <= now {
        return Err((
            StatusCode::BAD_REQUEST,
            "expires_at must be in the future (unix seconds)",
        ));
    }
    if body.expires_at > now.saturating_add(super::MAX_ENGAGEMENT_SECONDS) {
        return Err((
            StatusCode::BAD_REQUEST,
            "expires_at is too far out; an engagement may last at most 90 days",
        ));
    }
    // P1 runs on one local host; a remote host is P4. The engagement is
    // pinned to this node, and a request naming another host is refused.
    let Some(node) = local_node(state) else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "this host's node id is unavailable",
        ));
    };
    if body.host_node.as_deref().is_some_and(|h| h != node) {
        return Err((
            StatusCode::BAD_REQUEST,
            "external engagements run only on this host in P1; omit host_node or pass this node's id",
        ));
    }
    let input_level = match body.input_level.as_deref() {
        None => InputLevel::Excerpts,
        Some(level) => InputLevel::parse_public(level).ok_or((
            StatusCode::BAD_REQUEST,
            "input_level must be one of repo, excerpts, private_repo",
        ))?,
    };
    Ok(ValidatedOpen {
        participant,
        actions,
        node,
        input_level,
    })
}

async fn open_engagement(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(body) = serde_json::from_slice::<OpenBody>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            "expected {\"participant\":..., \"workspace\":..., \"work\":..., \"expires_at\":..., \"actions\":[...], \"input_level\":...}",
        );
    };
    let ValidatedOpen {
        participant,
        actions,
        node,
        input_level,
    } = match validate_open(&state, &body) {
        Ok(validated) => validated,
        Err((status, message)) => return error(status, message),
    };
    let by = created_by(&state, &headers);
    match state.external.open_engagement(
        &participant.id,
        &node,
        &body.workspace,
        &body.work,
        body.expires_at,
        actions,
        input_level,
        &by,
    ) {
        Ok(Some(engagement)) => {
            tracing::info!(
                engagement = %engagement.id,
                participant = %participant.id,
                "external engagement opened"
            );
            audit(
                &state,
                json!({
                    "by": by, "action": "external_engagement_opened",
                    "id": engagement.id, "participant": participant.id,
                    "host_node": engagement.host_node, "workspace": engagement.workspace_id,
                    "work": engagement.work_id, "input_level": engagement.input_level.as_str(),
                    "status": 200,
                }),
            )
            .await;
            Json(json!({ "engagement": engagement })).into_response()
        }
        Ok(None) => error(
            StatusCode::CONFLICT,
            "that external participant is revoked; approve a new one",
        ),
        Err(e) => {
            tracing::warn!(error = %e, "external engagement store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the external participant store is unavailable",
            )
        }
    }
}

/// Revoke one engagement, leaving the participant and its other engagements
/// intact: its next call is 401, without a whole new OAuth round.
async fn revoke_engagement(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    // B's ordering contract: close the endpoint BEFORE committing the revoke.
    // Phase 1 marks the engagement revoked in memory and returns it to close;
    // if the close fails we return 503 and never commit the durable revoke.
    let Some(engagement) = state.external.begin_revoke_engagement(&id) else {
        return error(
            StatusCode::NOT_FOUND,
            "no such open engagement (already closed, or unknown)",
        );
    };
    if close_engagement_endpoints(
        &state,
        std::slice::from_ref(&engagement),
        "engagement revoked",
    )
    .await
    .is_err()
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not close the engagement's mailbox endpoint; revoke not committed (retry)",
        );
    }
    match state.external.revoke_engagement(&id) {
        Ok(true) => {
            tracing::info!(engagement = %id, "external engagement revoked");
            audit(
                &state,
                json!({
                    "by": created_by(&state, &headers),
                    "action": "external_engagement_revoked", "id": id, "status": 200,
                }),
            )
            .await;
            Json(json!({ "revoked": id })).into_response()
        }
        Ok(false) => error(
            StatusCode::NOT_FOUND,
            "no such open engagement (already closed, or unknown)",
        ),
        Err(e) => {
            tracing::warn!(error = %e, "external engagement store failed");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "revoke was not saved; retry (the external participant store is unavailable)",
            )
        }
    }
}

/// Terminally close every open mailbox request of each engagement's endpoint,
/// writing the durable closed marker (B's revocation fence) BEFORE the caller
/// commits the registry revoke, so an owner answer that committed earlier was
/// necessarily approved while the engagement was still live, and none can land
/// afterward. `Err(())` if ANY close fails: the caller must then NOT commit the
/// revoke (return 503), so the fence is never missing behind a committed
/// revoke. The caller keeps its in-memory denial in place regardless.
///
/// A `Disabled` mailbox is treated as success: with collaboration off there are
/// no open requests to fence and no durable marker to miss, so the revoke must
/// still commit — otherwise disabling collaboration would block every revoke and
/// a restart could restore a grant that phase 1 denied only in memory.
async fn close_engagement_endpoints(
    state: &AppState,
    engagements: &[Engagement],
    reason: &str,
) -> Result<(), ()> {
    let mut ok = true;
    for engagement in engagements {
        let endpoint = crate::dashboard::external_work::endpoint(engagement);
        match state
            .collaboration
            .close_external_endpoint(&endpoint, reason)
            .await
        {
            Ok(_) | Err(crate::collaboration::CollaborationError::Disabled) => {}
            Err(error) => {
                tracing::warn!(%error, engagement = %engagement.id, "closing external endpoint on revoke failed");
                ok = false;
            }
        }
    }
    if ok {
        Ok(())
    } else {
        Err(())
    }
}
