//! `POST /mcp`: MCP over Streamable HTTP, answering each JSON-RPC request
//! with one JSON response (no event stream, no session).
//!
//! Every tool is one call (two for a decision's before/after) to an
//! existing device route, made in-process through the dashboard's own
//! router with only the caller's `Authorization` (its device token) and
//! `Host`: the route's own checks, scope gates, idempotency, redaction and
//! audit apply unchanged, and no cookie or operator credential can ride
//! along.
//!
//! | Tool | Route | Scope |
//! | --- | --- | --- |
//! | `get_home` | `GET /api/decisions/turn` (`/api/device/home` for `operate`) | read |
//! | `list_decisions` | `GET /api/decisions` | read |
//! | `get_decision` | `GET /api/decisions`, one item | read |
//! | `answer_decision` | `POST /api/decisions/requests/{id}` or `/reviews/{id}` | decide |
//! | `mark_reviewed` | `POST /api/device/home/reviewed` | operate |
//! | `list_hosts` | `GET /api/device/hosts` (`/api/device/fleet` with `host`, `operate`) | read |
//! | `capture_agent` | `POST /api/device/capture` | operate |
//! | `list_work_options` | `GET /api/device/work-options` | operate |
//! | `start_work` | `POST /api/device/work` (a refused pipeline or project re-reads `work-options`) | operate |
//! | `send_followup` | `POST /api/device/followup` | operate, `allow_session_followup` |
//! | `get_followup` | `GET /api/device/followup/{id}` | operate, `allow_session_followup` |
//!
//! The route's answer is then cut for a cloud agent ([`compact`]): lists
//! are one short line per item, in pages, and no result is larger than
//! [`compact::MAX_RESULT_BYTES`] without saying `truncated: true`.
use super::compact::{self, Page};
use super::oauth;
use crate::dashboard::audit_names::{self, AuditNames};
use crate::dashboard::devices::{self, DeviceAuth, Scope};
use crate::dashboard::external::ExternalPrincipal;
use crate::dashboard::external_work;
use crate::dashboard::server::AppState;
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::State,
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};
use tower::ServiceExt as _;

/// Legacy protocol versions this server speaks (an `initialize` handshake,
/// then requests), newest first.
pub(super) const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// The modern revision: no handshake, each request carries its version in
/// `params._meta` and the `MCP-Protocol-Version` header, and the server is
/// stateless (`server/discover` describes it).
const MODERN_VERSION: &str = "2026-07-28";
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
/// The largest route answer a tool passes on.
const MAX_ROUTE_BYTES: usize = 4 << 20;
/// The most decisions `get_decision` reads to find one.
const FIND_LIMIT: usize = 200;

fn unauthorized(state: &AppState) -> Response {
    let metadata = format!(
        "{}/.well-known/oauth-protected-resource/mcp",
        oauth::origin(state)
    );
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "invalid_token" })),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&format!(
        "Bearer resource_metadata=\"{metadata}\", scope=\"decide\""
    )) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

fn rpc_result(id: &Value, result: Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn rpc_error(status: StatusCode, id: &Value, code: i64, message: &str) -> Response {
    (
        status,
        Json(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })),
    )
        .into_response()
}

/// `GET /mcp`: a browser (asks for HTML, not an event stream) gets a short
/// page on how to connect; any other caller without a device token gets
/// the same `401` challenge as `POST` (cloud hosts probe for it), and an
/// MCP client with one gets `405` (no server stream).
pub(super) async fn get_mcp(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if accept.contains("text/html") && !accept.contains("text/event-stream") {
        let mut response = (StatusCode::OK, BROWSER_PAGE).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        return response;
    }
    if caller(&state, &headers).is_none() {
        return unauthorized(&state);
    }
    no_stream().await
}

/// Who is calling `/mcp`: a paired device, or an external participant. A
/// `tex_` bearer is only ever checked by the external validator and a device
/// token only by the device one, so a `tex_` token never sees device tools.
/// A device sees the `ext_*` tools only when the owner linked an external
/// participant to it (`tend external link`); its `ext_*` calls then act as
/// that participant, under the same engagement checks.
pub(super) enum Caller {
    Device(DeviceAuth),
    External(ExternalPrincipal),
}

fn caller(state: &AppState, headers: &HeaderMap) -> Option<Caller> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if bearer.is_some_and(|b| b.starts_with("Bearer tex_")) {
        return state.external.authenticate(bearer).map(Caller::External);
    }
    devices::device_auth(state, headers).map(Caller::Device)
}

const BROWSER_PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Tend remote MCP</title>
<style>body{font:16px/1.5 -apple-system,system-ui,sans-serif;max-width:40rem;margin:3rem auto;padding:0 1rem;color:#222}code{background:#f2f2f2;padding:.1rem .3rem;border-radius:4px}li{margin:.4rem 0}</style>
</head><body>
<h1>Tend remote MCP</h1>
<p>This address is for AI apps, not for a browser. Add it as a connector:</p>
<ol>
<li>In ChatGPT, open <b>Plugins</b> and add a custom MCP server. In Claude, open <b>Settings &rsaquo; Connectors &rsaquo; Add custom connector</b>.</li>
<li>Use this page's address (ending in <code>/mcp</code>) as the MCP server URL. Choose <b>OAuth</b> and leave the client ID and secret empty. A ChatGPT icon must be a PNG of at most 10 KB.</li>
<li>Connect. A Tend page shows an 8-character code.</li>
<li>On the Tend dashboard, open <b>Access &rsaquo; Pair a device</b>, enter the code, and approve. Tick <i>Allow this device to see hosts, agents, and recent output</i> for full (operate) access.</li>
</ol>
<p>Manage or remove connected apps under <b>Access &rsaquo; Paired devices</b>.</p>
</body></html>
"#;

/// `DELETE /mcp` (and `GET` from an MCP client): this server opens no
/// stream and keeps no session.
pub(super) async fn no_stream() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}

fn supported_versions() -> Vec<&'static str> {
    std::iter::once(MODERN_VERSION)
        .chain(PROTOCOL_VERSIONS)
        .collect()
}

/// `UnsupportedProtocolVersionError` (2026-07-28): `400`, naming what this
/// server speaks, so a modern client retries and a legacy one falls back.
fn unsupported_version(id: &Value, requested: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "jsonrpc": "2.0", "id": id,
            "error": {
                "code": -32022, "message": "Unsupported protocol version",
                "data": { "supported": supported_versions(), "requested": requested },
            },
        })),
    )
        .into_response()
}

fn header_mismatch(id: &Value, what: &str) -> Response {
    rpc_error(
        StatusCode::BAD_REQUEST,
        id,
        -32020,
        &format!("Header mismatch: {what}"),
    )
}

/// An `Mcp-Name` (or `Mcp-Param-*`) value, its `=?base64?…?=` form decoded.
fn header_text(value: &HeaderValue) -> Option<String> {
    use base64::Engine as _;
    let text = value.to_str().ok()?;
    match text
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="))
    {
        Some(encoded) => String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()?,
        )
        .ok(),
        None => Some(text.to_owned()),
    }
}

/// Whether this request is a modern (2026-07-28) one, checking that its
/// headers agree with its body: `Err` is the answer to send.
fn modern_request(headers: &HeaderMap, message: &Value, id: &Value) -> Result<bool, Box<Response>> {
    let header_version = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok());
    let params = message.get("params");
    let body_version = params
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get(META_VERSION))
        .and_then(Value::as_str);
    let Some(version) = body_version.or(header_version.filter(|v| *v == MODERN_VERSION)) else {
        return Ok(false);
    };
    if version != MODERN_VERSION {
        return Err(Box::new(unsupported_version(id, version)));
    }
    if header_version.is_some_and(|h| h != version) {
        return Err(Box::new(header_mismatch(
            id,
            "MCP-Protocol-Version does not match the request's _meta",
        )));
    }
    let method = message.get("method").and_then(Value::as_str);
    if let Some(named) = headers.get("mcp-method") {
        if named.to_str().ok() != method {
            return Err(Box::new(header_mismatch(
                id,
                "Mcp-Method does not match the body",
            )));
        }
    }
    if let Some(named) = headers.get("mcp-name") {
        let body = params
            .and_then(|p| p.get("name").or_else(|| p.get("uri")))
            .and_then(Value::as_str);
        if header_text(named).as_deref() != body {
            return Err(Box::new(header_mismatch(
                id,
                "Mcp-Name does not match the body",
            )));
        }
    }
    Ok(true)
}

/// `POST /mcp`: a legacy client (`initialize`, then requests) or a modern
/// one (2026-07-28: every request stands alone, `server/discover`
/// optional), both served statelessly.
pub(super) async fn mcp(
    State(state): State<AppState>,
    admission: Option<axum::Extension<crate::dashboard::server::WriteAdmission>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // A browser page on another origin never reaches the tools, with or
    // without a token (DNS rebinding is the host guard's; this is the
    // transport's own Origin rule). Cloud hosts call server to server and
    // send no Origin.
    if let Some(origin) = headers.get(header::ORIGIN) {
        if origin.as_bytes() != oauth::origin(&state).as_bytes() {
            return rpc_error(
                StatusCode::FORBIDDEN,
                &Value::Null,
                -32600,
                "origin not allowed",
            );
        }
    }
    if let Some(version) = headers.get("mcp-protocol-version") {
        if !supported_versions()
            .iter()
            .any(|known| version.as_bytes() == known.as_bytes())
        {
            return unsupported_version(&Value::Null, version.to_str().unwrap_or(""));
        }
    }
    let Some(device) = caller(&state, &headers) else {
        return unauthorized(&state);
    };
    // Admitted once the caller is known, before any tool runs; the routes
    // a tool calls in process take no slot of their own.
    if let Some(axum::Extension(admission)) = &admission {
        if let Err(busy) = admission.admit() {
            return busy.into_response();
        }
    }
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return rpc_error(StatusCode::BAD_REQUEST, &Value::Null, -32700, "parse error");
    };
    if !message.is_object() {
        return rpc_error(
            StatusCode::BAD_REQUEST,
            &Value::Null,
            -32600,
            "send one JSON-RPC message per request",
        );
    }
    let id = message.get("id").filter(|id| !id.is_null()).cloned();
    let modern = match modern_request(&headers, &message, id.as_ref().unwrap_or(&Value::Null)) {
        Ok(modern) => modern,
        Err(response) => return *response,
    };
    // A notification or a response: nothing to answer.
    let Some(id) = id else {
        return StatusCode::ACCEPTED.into_response();
    };
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    match Box::pin(dispatch(&state, &headers, &device, method, &params, &id)).await {
        Ok(mut result) => {
            if modern {
                result["resultType"] = json!("complete");
            }
            // An `ext_*` result answered for an external participant (or a
            // device acting as its linked one) is that participant's own
            // scoped projection: it needs its rows' ids, so the redactor
            // passes it. Nothing else a non-operator gets is passed.
            let scoped = method == "tools/call"
                && params
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(external_work::tools::is_tool);
            let mut response = rpc_result(&id, result);
            if scoped {
                response
                    .extensions_mut()
                    .insert(crate::dashboard::server::ScopedExternalResult);
            }
            response
        }
        // A modern server answers an unknown method `404` (a legacy one
        // `200`, as before).
        Err(Refused::UnknownMethod) => rpc_error(
            if modern {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            },
            &id,
            -32601,
            "method not found",
        ),
        Err(Refused::Answer(response)) => *response,
    }
}

enum Refused {
    UnknownMethod,
    Answer(Box<Response>),
}

/// One request's result.
async fn dispatch(
    state: &AppState,
    headers: &HeaderMap,
    who: &Caller,
    method: &str,
    params: &Value,
    id: &Value,
) -> Result<Value, Refused> {
    match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|v| **v == asked)
                .copied()
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": server_info(state),
                "instructions": caller_instructions(state, who),
            }))
        }
        "server/discover" => Ok(json!({
            "supportedVersions": supported_versions(),
            "capabilities": { "tools": {} },
            "_meta": { "io.modelcontextprotocol/serverInfo": server_info(state) },
            "instructions": caller_instructions(state, who),
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": match who {
            Caller::Device(device) => {
                let mut tools = list(device.scope, followups(state));
                if state.external.principal_for_device(&device.id).is_some() {
                    tools.extend(external_work::tools::list());
                }
                tools
            }
            Caller::External(_) => external_work::tools::list(),
        } })),
        "tools/call" => {
            // Every authenticated attempt is a line, refused ones included.
            let name = params.get("name").and_then(Value::as_str);
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let Some(name) = name else {
                audit_who(
                    state,
                    who,
                    None,
                    &args,
                    StatusCode::BAD_REQUEST,
                    "tool_name_missing",
                )
                .await;
                return Err(Refused::Answer(Box::new(rpc_error(
                    StatusCode::OK,
                    id,
                    -32602,
                    "tools/call needs a name",
                ))));
            };
            let called = match who {
                Caller::Device(device) if external_work::tools::is_tool(name) => {
                    match state.external.principal_for_device(&device.id) {
                        Some(principal) => {
                            Box::pin(external_work::tools::call(state, &principal, name, &args))
                                .await
                        }
                        None => None,
                    }
                }
                Caller::Device(device) => call(state, headers, device, name, &args).await,
                Caller::External(principal) => {
                    Box::pin(external_work::tools::call(state, principal, name, &args)).await
                }
            };
            if let Some(result) = called {
                Ok(result)
            } else {
                audit_who(
                    state,
                    who,
                    Some(name),
                    &args,
                    StatusCode::NOT_FOUND,
                    "unknown_tool",
                )
                .await;
                Err(Refused::Answer(Box::new(rpc_error(
                    StatusCode::OK,
                    id,
                    -32602,
                    "unknown tool",
                ))))
            }
        }
        _ => Err(Refused::UnknownMethod),
    }
}

fn caller_instructions(state: &AppState, who: &Caller) -> String {
    match who {
        Caller::Device(device) => {
            let mut text = instructions(device.scope, followups(state));
            if state.external.principal_for_device(&device.id).is_some() {
                text.push_str("\n\n");
                text.push_str(&external_work::tools::linked_instructions());
            }
            text
        }
        Caller::External(_) => external_work::tools::instructions(),
    }
}

async fn audit_who(
    state: &AppState,
    who: &Caller,
    tool: Option<&str>,
    args: &Value,
    status: StatusCode,
    reason: &'static str,
) {
    match who {
        Caller::Device(device) => {
            audit_call(state, device, tool, args, status, Some(reason)).await;
        }
        Caller::External(principal) => {
            external_work::tools::audit(state, principal, tool, args, status, Some(reason)).await;
        }
    }
}

/// `serverInfo`, with the dashboard's own app icons (MCP `Icon`, served
/// without sign-in from the embedded assets) for a host's connector list.
fn server_info(state: &AppState) -> Value {
    let origin = oauth::origin(state);
    json!({
        "name": "tend",
        "title": "Tend",
        "version": env!("CARGO_PKG_VERSION"),
        "websiteUrl": format!("{origin}/"),
        "icons": [
            { "src": format!("{origin}/static/pwa/icon-192.png"), "mimeType": "image/png", "sizes": ["192x192"] },
            { "src": format!("{origin}/static/pwa/icon-512.png"), "mimeType": "image/png", "sizes": ["512x512"] },
            { "src": format!("{origin}/static/favicon.svg"), "mimeType": "image/svg+xml", "sizes": ["any"] },
        ],
    })
}

/// Whether this dashboard lets an `operate` device send follow-ups.
fn followups(state: &AppState) -> bool {
    state.config.allow_session_followup
}

/// Why this connection cannot send a follow-up, or `None` when it can.
fn followup_off(state: &AppState, scope: Scope) -> Option<&'static str> {
    if !followups(state) {
        Some("send_followup is off: the operator has not set allow_session_followup")
    } else if scope != Scope::Operate {
        Some("send_followup needs operate access")
    } else if state.fleet.is_none() {
        Some("send_followup needs the Fleet manager")
    } else {
        None
    }
}

/// For a client told to use `send_followup` that does not have it: apps like
/// `ChatGPT` keep the tool list they read when they connected.
const TOOL_MISSING: &str = "If send_followup is not among your tools, your app holds an old tool list: \
     ask the person to refresh Tend's tools in the app's settings (ChatGPT: the Tend app's page, Refresh), \
     then try again, in a new chat if it is still missing. Signing in again is not needed.";

/// How a waiting agent (no formal question) is answered from here: with
/// `send_followup` to its host and session, or only in its terminal.
fn waiting_answer(state: &AppState, scope: Scope, host: &str, session: &str) -> Value {
    match followup_off(state, scope) {
        None => json!({ "tool": "send_followup", "host": host, "session_id": session }),
        Some(why) => json!(format!("only in its own terminal ({why})")),
    }
}

/// Mark every waiting-agent line with how it is answered.
fn mark_waiting(state: &AppState, scope: Scope, lines: &mut [Value]) {
    for line in lines {
        if line.get("kind").and_then(Value::as_str) != Some("agent_waiting") {
            continue;
        }
        let host = line
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let session = line
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        line["answer_with"] = waiting_answer(state, scope, &host, &session);
    }
}

/// Each agent row's follow-up hint: available (and when) or why not.
async fn mark_followups(state: &AppState, host: &str, rows: &mut [Value]) {
    let snapshot = match (followup_off(state, Scope::Operate), &state.fleet) {
        (None, Some(fleet)) => Ok(fleet.store.snapshot_selected(None).await),
        (why, _) => Err(why.unwrap_or("send_followup needs the Fleet manager")),
    };
    for row in rows {
        let session = row.get("session_id").and_then(Value::as_str).unwrap_or("");
        row["followup"] = json!(match &snapshot {
            Ok(snapshot) => devices::followup_availability(snapshot, host, session),
            Err(why) => (*why).to_owned(),
        });
    }
}

fn instructions(scope: Scope, followups: bool) -> String {
    let can = match scope {
        Scope::Read => "read what is waiting on the person (questions from coding agents, results to review)",
        Scope::Decide => "read what is waiting on the person and answer it",
        Scope::Operate if followups => "read and answer what is waiting on the person, mark finished results reviewed, see hosts and agents' recent output, start new work (list_work_options names the pipelines and folders start_work accepts), and send a follow-up to an existing agent session",
        Scope::Operate => "read and answer what is waiting on the person, mark finished results reviewed, see hosts and agents' recent output, and start new work (list_work_options names the pipelines and folders start_work accepts)",
    };
    let followup = if scope == Scope::Operate && followups {
        " A follow-up goes only to the session you name, when it is idle; if that session ended or was replaced \
         it is refused, never sent elsewhere: follow its handoff guidance or ask the person."
    } else {
        ""
    };
    format!(
        "Tend runs coding agents across the person's machines. This connection may {can}. \
         Lists are one short line per item, in pages: when a result says truncated, pass its next_cursor for more. \
         Before answering, read the decision with get_decision and pass its generation; \
         answers are refused if the question changed since. Answer only what the person told you to.{followup}"
    )
}

struct Tool {
    name: &'static str,
    scope: Scope,
    title: &'static str,
    description: &'static str,
    read_only: bool,
    schema: fn() -> Value,
    /// Listed only when the operator turned on `allow_session_followup`.
    followup: bool,
}

fn page_properties() -> Value {
    json!({
        "cursor": { "type": "string", "description": "The next_cursor of the previous page." },
        "limit": { "type": "integer", "minimum": 1, "maximum": compact::MAX_LIMIT, "default": compact::DEFAULT_LIMIT },
    })
}

fn home_schema() -> Value {
    let mut properties = page_properties();
    properties["group"] = json!({ "type": "string", "description": "Only this group (\"project · host\"), project or host." });
    properties["lane"] = json!({
        "type": "string",
        "enum": compact::LANES.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        "default": "your_turn",
        "description": "running and finished need operate access.",
    });
    json!({ "type": "object", "properties": properties, "additionalProperties": false })
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "get_home",
        scope: Scope::Read,
        title: "Home",
        description: "What needs the person now: counts, and the Your turn items grouped by project · host, one line each (id, kind, title, age, generation). A waiting agent (kind agent_waiting, id = its session_id) has no formal question: its answer_with says how to reach it, with send_followup when this connection may. Filter with group (a group, project or host name); page with cursor/limit. With operate access, followup_work lists this device’s recent work revisions and pending counts. Lane running or finished lists those (finished items carry the review_key for mark_reviewed). Read one item in full with get_decision.",
        read_only: true,
        followup: false,
        schema: home_schema,
    },
    Tool {
        name: "list_decisions",
        scope: Scope::Read,
        title: "List decisions",
        description: "Every question, waiting agent and review item that needs the person, in queue order per host: one line each (id, kind, host, title, age, generation). A waiting agent (kind agent_waiting, id = its session_id) has no formal question for answer_decision: its answer_with names send_followup with that host and session_id when this connection may use it. Page with cursor/limit; read one in full with get_decision.",
        read_only: true,
        followup: false,
        schema: || json!({
            "type": "object",
            "properties": page_properties(),
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "get_decision",
        scope: Scope::Read,
        title: "Get a decision",
        description: "One decision by id (a question's request_id, a review item's id, or a waiting agent's session_id), with the generation to answer it at. A waiting agent is answered not here but with send_followup (see its answer_with).",
        read_only: true,
        followup: false,
        schema: || json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "host": { "type": "string", "description": "The host alias, when ids could repeat across hosts." },
            },
            "required": ["id"],
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "answer_decision",
        scope: Scope::Decide,
        title: "Answer a decision",
        description: "Answer a question (answer text, or approval approved/declined, or declined) or decide a review item (disposition accepted/returned/withdrawn). Not for a waiting agent (kind agent_waiting): tell it what to do with send_followup. Requires the generation get_decision returned; refused if the item changed since. Returns the item before and after and the receipt.",
        read_only: false,
        followup: false,
        schema: || json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "host": { "type": "string" },
                "generation": { "type": "integer", "minimum": 0 },
                "answer": { "type": "string", "description": "The answer, or a review's note." },
                "declined": { "type": "boolean" },
                "approval": { "type": "string", "enum": ["approved", "declined"] },
                "disposition": { "type": "string", "enum": ["accepted", "returned", "withdrawn"] },
                "option": { "type": "string", "description": "A review decision's chosen option." },
                "idempotency_key": { "type": "string", "format": "uuid", "description": "Reuse to retry the same answer safely." },
            },
            "required": ["id", "generation"],
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "mark_reviewed",
        scope: Scope::Operate,
        title: "Mark reviewed",
        description: "Looks Good on a finished unit from get_home, at the review_key it showed; refused if the result changed since.",
        read_only: false,
        followup: false,
        schema: || json!({
            "type": "object",
            "properties": { "id": { "type": "string" }, "review_key": { "type": "string" } },
            "required": ["id", "review_key"],
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "list_hosts",
        scope: Scope::Read,
        title: "List hosts",
        description: "The hosts: name, reachability, version and how many agents are in each state. With operate access and host set, that host's agents, one line each (session_id, project, kind, state, age, followup: whether send_followup can reach it), for capture_agent and send_followup; page with cursor/limit. For the pipelines and folders new work can use, call list_work_options.",
        read_only: true,
        followup: false,
        schema: || {
            let mut properties = page_properties();
            properties["host"] = json!({ "type": "string", "description": "A host alias: list its agents (operate access)." });
            json!({ "type": "object", "properties": properties, "additionalProperties": false })
        },
    },
    Tool {
        name: "capture_agent",
        scope: Scope::Operate,
        title: "Capture an agent",
        description: "One agent's recent output (sanitized, bounded), by host alias and session_id from list_hosts. Its followup says whether send_followup can reach that session; use that to tell it what to do next.",
        read_only: true,
        followup: false,
        schema: || json!({
            "type": "object",
            "properties": { "host": { "type": "string" }, "session_id": { "type": "string" } },
            "required": ["host", "session_id"],
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "list_work_options",
        scope: Scope::Operate,
        title: "List work options",
        description: "What start_work accepts on one host: its project folders (folders registered for work, then folders its agents already use) and its pipelines (name, description), the pipelines in pages (cursor/limit). Lists at most 12 folders: projects_truncated true means the host has more (projects_total); pass query (a folder name such as the project's) to find the one you need among all of them before choosing another. Asks the host itself, so it can take a few seconds. Call it before start_work and pass a pipeline name and a folder exactly as listed.",
        read_only: true,
        followup: false,
        schema: || {
            let mut properties = page_properties();
            properties["host"] = json!({ "type": "string", "description": "A host alias from list_hosts." });
            properties["query"] = json!({ "type": "string", "maxLength": 200, "description": "Find project folders by name (case ignored) among all of the host's folders, not only the first 12." });
            json!({ "type": "object", "properties": properties, "required": ["host"], "additionalProperties": false })
        },
    },
    Tool {
        name: "start_work",
        scope: Scope::Operate,
        title: "Start new work",
        description: "Start new work on a host. pipeline and project must be exactly a pipeline name and a project folder that list_work_options returns for that host (no other values are accepted; a refused one returns the valid lists and similar_projects). Never fall back to another folder (such as the home folder) because the right one was refused or not listed: search with list_work_options query, or ask the person. The home folder itself needs confirm_home true, only when the person asked for work there. If agent sessions already run in that folder or its worktrees, or work was just started there by any app, it is refused with existing_sessions or recent_start: continue that one with send_followup, or pass new_session true only when the person wants a separate new session. Create-only; the idempotency_key (a UUID) makes a retry return the first start's outcome.",
        read_only: false,
        followup: false,
        schema: || json!({
            "type": "object",
            "properties": {
                "idempotency_key": { "type": "string", "format": "uuid" },
                "host": { "type": "string", "description": "A host alias from list_hosts." },
                "project": { "type": "string", "description": "A folder from list_work_options' projects, exactly." },
                "pipeline": { "type": "string", "description": "A name from list_work_options' pipelines, exactly." },
                "request": { "type": "string", "description": "What the agents should do." },
                "new_session": { "type": "boolean", "description": "Start a new session even though agents already run in that folder (the person asked for a separate one)." },
                "confirm_home": { "type": "boolean", "description": "The project is the home folder itself, and the person asked for work there." },
            },
            "required": ["idempotency_key", "host", "project", "pipeline", "request"],
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "send_followup",
        scope: Scope::Operate,
        title: "Send a follow-up",
        description: "Use this to continue an existing session, including one that asked something in prose without a formal question: e.g. tell it to commit and open a PR. start_work only creates new sessions, and answer_decision answers only formal questions. Sends the person's message to one existing agent session (host and session_id from list_hosts, or a waiting agent's answer_with). It goes only to that session, when it is idle (also idle without a question): state delivered. While it works or its host is offline it is kept: state accepted, with phase, and expires_at; read it later with get_followup. Phase waiting_on_conflict: another agent's open work holds those files; Tend retries it itself (conflict.next_retry_at) until expires_at, so do not send it again. If the session ended or was replaced: state failed, reason session_ended or session_replaced, and handoff guidance; it is never sent to another session. State unknown means it may have reached the host and the host cannot confirm: ask the person before sending it again. The idempotency_key (a UUID) makes a retry return the first outcome without sending twice: reuse it to retry the same message, never a new key. Share work.id across devices for one task. Start revision and owner_epoch at 1. Increment revision per instruction, owner_epoch only when changing session after all earlier requests have ended.",
        read_only: false,
        followup: true,
        schema: || json!({
            "type": "object",
            "properties": {
                "idempotency_key": { "type": "string", "format": "uuid" },
                "work": {"type":"object", "additionalProperties":false,
                    "required":["id","revision","owner_epoch"], "properties":{
                        "id":{"type":"string","format":"uuid"},
                        "revision":{"type":"integer","minimum":1,"maximum":u32::MAX},
                        "owner_epoch":{"type":"integer","minimum":1,"maximum":u32::MAX}
                    }},
                "host": { "type": "string" },
                "session_id": { "type": "string" },
                "text": { "type": "string", "maxLength": devices::FOLLOWUP_MAX_TEXT_BYTES, "description": "What to tell the session; control sequences are removed." },
            },
            "required": ["idempotency_key", "host", "session_id", "text"],
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "get_followup",
        scope: Scope::Operate,
        title: "Get a follow-up",
        description: "A follow-up's state now, by the id send_followup returned: accepted (with phase; waiting_on_conflict retries by itself until expires_at), delivered (with delivered_at), failed (with reason and, for an ended or replaced session, handoff guidance) or unknown (it may have reached the host, which cannot confirm). Delivered is not done: reply shows the session's answer apart from delivery (reported_status is the agent's own word; evidence.missing when it names none), next says who acts and check_at, repeats tells a same-key retry from the same text under a new key, and alert is the one Your turn item raised if it expired, failed, was not completed or got no reply in a day (owner_alerts off: the dashboard mailbox is off and it waits unraised).",
        read_only: true,
        followup: true,
        schema: || json!({
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"],
            "additionalProperties": false,
        }),
    },
];

/// The tools this scope may call (follow-ups only when they are on).
pub(super) fn list(scope: Scope, followups: bool) -> Vec<Value> {
    TOOLS
        .iter()
        .filter(|tool| tool.scope <= scope && (followups || !tool.followup))
        .map(|tool| {
            json!({
                "name": tool.name,
                "title": tool.title,
                "description": tool.description,
                "inputSchema": (tool.schema)(),
                "annotations": {
                    "readOnlyHint": tool.read_only,
                    "destructiveHint": false,
                    "openWorldHint": false,
                },
            })
        })
        .collect()
}

/// One in-process request to the dashboard's own router as this device.
async fn route(
    state: &AppState,
    headers: &HeaderMap,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-tend-via", "mcp");
    // Only the device token and the host the guard already admitted: no
    // cookie, no operator credential.
    for name in [header::AUTHORIZATION, header::HOST] {
        if let Some(value) = headers.get(&name) {
            request = request.header(name, value);
        }
    }
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    let Ok(request) = request.body(body) else {
        return (
            StatusCode::BAD_REQUEST,
            json!({ "error": "invalid request" }),
        );
    };
    let mut request = request;
    request
        .extensions_mut()
        .insert(crate::dashboard::server::AdmittedInProcess);
    let app = crate::dashboard::server::router(state.clone());
    let Ok(response) = app.oneshot(request).await;
    let status = response.status();
    match to_bytes(response.into_body(), MAX_ROUTE_BYTES).await {
        Ok(bytes) if bytes.is_empty() => (status, Value::Null),
        Ok(bytes) => (
            status,
            serde_json::from_slice(&bytes).unwrap_or_else(
                |_| json!({ "error": String::from_utf8_lossy(&bytes).chars().take(500).collect::<String>() }),
            ),
        ),
        Err(_) => (
            StatusCode::BAD_GATEWAY,
            json!({ "error": "the answer was too large" }),
        ),
    }
}

/// A tool's result: the route's JSON as text and as structured content.
fn result(status: StatusCode, value: Value) -> Value {
    let error = !status.is_success();
    let content = match value {
        Value::Object(mut fields) if error => {
            fields.insert("status".into(), json!(status.as_u16()));
            Value::Object(fields)
        }
        value if error => json!({ "status": status.as_u16(), "error": value }),
        value => value,
    };
    compact::envelope(&compact::fit(content), error)
}

#[cfg(test)]
pub(super) fn result_for_test(value: &Value) -> Value {
    result(StatusCode::OK, value.clone())
}

fn refuse(status: StatusCode, message: &str) -> (StatusCode, Value) {
    (status, json!({ "error": message }))
}

fn arg<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// The identifiers a call names, for its audit line. A client can put
/// anything anywhere, a token by mistake included, so only the fields `tool`
/// takes are looked at (never a body: `answer`, `request`, `note`), and each
/// is written as [`AuditNames`] allows: by name when Tend knows it, otherwise
/// as a fingerprint. The idempotency key is always one.
async fn target(
    state: &AppState,
    device: &DeviceAuth,
    tool: &Tool,
    args: &Value,
    status: StatusCode,
) -> Value {
    const KEYS: [&str; 6] = [
        "id",
        "host",
        "session_id",
        "project",
        "pipeline",
        "idempotency_key",
    ];
    let schema = (tool.schema)();
    let given: Vec<(&str, &Value)> = KEYS
        .into_iter()
        .filter(|key| schema["properties"].get(key).is_some())
        .filter_map(|key| Some((key, args.get(key)?)))
        .collect();
    if given.is_empty() {
        return json!({});
    }
    let names = AuditNames::read(state, status).await;
    let mut out = serde_json::Map::new();
    for (key, value) in given {
        let (field, shown) = match value.as_str() {
            Some(text) if key == "idempotency_key" => {
                ("key_fingerprint", audit_names::key(&device.id, text))
            }
            Some(text) => (key, names.shown(key, text).await),
            None => (key, "<invalid>".to_owned()),
        };
        out.insert(field.to_owned(), json!(shown));
    }
    Value::Object(out)
}

/// One `mcp_tool` audit line: the device and its client, who approved it,
/// the tool, the target identifiers and the status. A name that is no device
/// tool (an `ext_*` one from a device that is not linked included) is the
/// caller's text, and so is whatever came with it: neither is kept.
async fn audit_call(
    state: &AppState,
    device: &DeviceAuth,
    tool: Option<&str>,
    args: &Value,
    status: StatusCode,
    reason: Option<&'static str>,
) {
    let known = tool.and_then(|name| TOOLS.iter().find(|known| known.name == name));
    let shown = tool.map(|_| known.map_or("<unknown>", |known| known.name));
    let named = match known {
        Some(known) => target(state, device, known, args, status).await,
        None => json!({}),
    };
    let mut entry = json!({
        "by": devices::Device::label(&device.name, &device.id),
        "account": { "credential": "device", "device": device.id, "approved_by": device.approved_by },
        "client": device.client,
        "scope": device.scope, "action": "mcp_tool", "tool": shown,
        "target": named, "status": status.as_u16(),
    });
    if let Some(reason) = reason {
        entry["reason"] = json!(reason);
    }
    devices::audit_entry(state, entry).await;
}

/// Run one tool and audit it; `None` for a tool that does not exist.
async fn call(
    state: &AppState,
    headers: &HeaderMap,
    device: &DeviceAuth,
    name: &str,
    args: &Value,
) -> Option<Value> {
    let tool = TOOLS.iter().find(|tool| tool.name == name)?;
    let (status, value) = if tool.scope > device.scope {
        refuse(
            StatusCode::FORBIDDEN,
            &format!(
                "this connection was approved for {}; {} needs {}",
                device.scope.as_str(),
                tool.name,
                tool.scope.as_str()
            ),
        )
    } else if !args.is_object() {
        refuse(StatusCode::BAD_REQUEST, "arguments must be an object")
    } else {
        run(state, headers, device, tool.name, args).await
    };
    audit_call(state, device, Some(tool.name), args, status, None).await;
    Some(result(status, value))
}

async fn run(
    state: &AppState,
    headers: &HeaderMap,
    device: &DeviceAuth,
    name: &str,
    args: &Value,
) -> (StatusCode, Value) {
    match name {
        "get_home" => home(state, headers, device, args).await,
        "list_decisions" => {
            let page = match Page::from_args(args) {
                Ok(page) => page,
                Err(message) => return refuse(StatusCode::BAD_REQUEST, &message),
            };
            let (status, queue) = route(
                state,
                headers,
                Method::GET,
                &format!("/api/decisions?limit={FIND_LIMIT}"),
                None,
            )
            .await;
            if !status.is_success() {
                return (status, queue);
            }
            let (mut items, hosts) = compact::decisions(&queue, now());
            mark_waiting(state, device.scope, &mut items);
            // `truncated` is about these pages; whether the pages hold
            // everything is the sources' own word.
            let complete = hosts.iter().all(|host| {
                host.get("more_than_listed").is_none() && host.get("unavailable").is_none()
            });
            let out = compact::paged(&items, page, |shown| {
                let mut out =
                    json!({ "hosts": hosts, "items": shown, "source_complete": complete });
                if !complete {
                    out["source_note"] = json!(format!(
                        "a host listed only its first {FIND_LIMIT} items or could not read a source (see hosts); more may be waiting"
                    ));
                }
                out
            });
            (status, out)
        }
        "get_decision" => decision(state, headers, device.scope, args).await,
        "answer_decision" => answer(state, headers, device.scope, args).await,
        "mark_reviewed" => {
            let body = json!({ "id": arg(args, "id"), "review_key": arg(args, "review_key") });
            route(
                state,
                headers,
                Method::POST,
                "/api/device/home/reviewed",
                Some(&body),
            )
            .await
        }
        "list_hosts" => hosts(state, headers, device, args).await,
        "capture_agent" => capture(state, headers, args).await,
        "list_work_options" => {
            let page = match Page::from_args(args) {
                Ok(page) => page,
                Err(message) => return refuse(StatusCode::BAD_REQUEST, &message),
            };
            let Some(host) = arg(args, "host") else {
                return refuse(StatusCode::BAD_REQUEST, "host is required");
            };
            work_options(state, headers, host, arg(args, "query"), page).await
        }
        "start_work" => start(state, headers, device, args).await,
        "send_followup" | "get_followup" => followup(state, headers, name, args).await,
        _ => refuse(StatusCode::NOT_FOUND, "unknown tool"),
    }
}

/// `send_followup` and `get_followup`: the follow-up device routes.
async fn followup(
    state: &AppState,
    headers: &HeaderMap,
    name: &str,
    args: &Value,
) -> (StatusCode, Value) {
    if name == "get_followup" {
        let Some(id) = arg(args, "id") else {
            return refuse(StatusCode::BAD_REQUEST, "id is required");
        };
        let path = format!("/api/device/followup/{}", segment(id));
        return route(state, headers, Method::GET, &path, None).await;
    }
    let body = json!({
        "idempotency_key": arg(args, "idempotency_key"),
        "host": arg(args, "host"),
        "session_id": arg(args, "session_id"),
        "text": arg(args, "text"),
        "work": args.get("work"),
    });
    route(
        state,
        headers,
        Method::POST,
        "/api/device/followup",
        Some(&body),
    )
    .await
}

fn now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}

/// `get_home`: the board's counts and one lane, one line per item,
/// grouped by `project · host`, in pages.
async fn home(
    state: &AppState,
    headers: &HeaderMap,
    device: &DeviceAuth,
    args: &Value,
) -> (StatusCode, Value) {
    let page = match Page::from_args(args) {
        Ok(page) => page,
        Err(message) => return refuse(StatusCode::BAD_REQUEST, &message),
    };
    let asked = arg(args, "lane").unwrap_or("your_turn");
    let Some((lane, board_lane)) = compact::LANES.iter().find(|(name, _)| *name == asked) else {
        return refuse(StatusCode::BAD_REQUEST, "unknown lane");
    };
    let path = if device.scope == Scope::Operate {
        "/api/device/home"
    } else {
        "/api/decisions/turn"
    };
    let (status, board) = route(state, headers, Method::GET, path, None).await;
    if !status.is_success() {
        return (status, board);
    }
    if board.pointer(&format!("/lanes/{board_lane}")).is_none() {
        return refuse(
            StatusCode::FORBIDDEN,
            &format!("this connection cannot see the {lane} lane"),
        );
    }
    let mut lines = compact::home_lines(&board, board_lane, now());
    mark_waiting(state, device.scope, &mut lines);
    if let Some(group) = arg(args, "group") {
        lines.retain(|line| compact::in_group(line, group));
    }
    let groups = compact::group_counts(&lines);
    let counts = compact::counts(&board);
    let out = compact::paged(&lines, page, |shown| {
        let mut result = json!({
            "lane": lane,
            "counts": counts,
            "groups": groups,
            "page": compact::grouped(shown),
        });
        if let Some(work) = board.get("followup_work") {
            result["followup_work"] = work.clone();
        }
        result
    });
    (status, out)
}

/// `list_hosts`: every host in one object; with `host` (operate), that
/// host's agents, one line each, in pages.
async fn hosts(
    state: &AppState,
    headers: &HeaderMap,
    device: &DeviceAuth,
    args: &Value,
) -> (StatusCode, Value) {
    let page = match Page::from_args(args) {
        Ok(page) => page,
        Err(message) => return refuse(StatusCode::BAD_REQUEST, &message),
    };
    let Some(host) = arg(args, "host") else {
        let (status, summary) = route(state, headers, Method::GET, "/api/device/hosts", None).await;
        if !status.is_success() {
            return (status, summary);
        }
        let hosts = compact::hosts(&summary);
        let out = compact::paged(&hosts, page, |shown| json!({ "hosts": shown }));
        return (status, out);
    };
    if device.scope != Scope::Operate {
        return refuse(
            StatusCode::FORBIDDEN,
            "a host's agents need operate access; without host, list_hosts shows each host's counts",
        );
    }
    let (status, fleet) = route(state, headers, Method::GET, "/api/device/fleet", None).await;
    if !status.is_success() {
        return (status, fleet);
    }
    let Some(mut agents) = compact::agents(&fleet, host, now()) else {
        return refuse(StatusCode::NOT_FOUND, "no host with that alias");
    };
    mark_followups(state, host, &mut agents).await;
    let out = compact::paged(
        &agents,
        page,
        |shown| json!({ "host": host, "agents": shown }),
    );
    (status, out)
}

/// `list_work_options`: the host's pipelines and project folders, as the
/// phone's start form reads them, cut to what `start_work` takes.
async fn work_options(
    state: &AppState,
    headers: &HeaderMap,
    host: &str,
    query: Option<&str>,
    page: Page,
) -> (StatusCode, Value) {
    let mut path = format!("/api/device/work-options?host={}", segment(host));
    if let Some(query) = query.filter(|query| !query.trim().is_empty()) {
        path.push_str("&q=");
        path.push_str(&segment(query));
    }
    let (status, options) = route(state, headers, Method::GET, &path, None).await;
    if !status.is_success() {
        return (status, options);
    }
    let mut out = compact::work_options(&options, page);
    out["host"] = json!(host);
    (status, out)
}

/// The device route's refusals of a `start_work` value a model can fix
/// by choosing from `list_work_options`.
const CHOOSE_AGAIN: [&str; 2] = [
    "pipeline must be one of the host's pipelines",
    "project must be one of the folders listed for this host",
];

/// The home folder itself (`/Users/<name>`, `/home/<name>`, `/var/home/…`,
/// `/export/home/…`, `/root`, WSL `/mnt/<drive>/Users/<name>`,
/// `C:\Users\<name>` in any case or slash): where a model lands work when
/// the project's own folder was refused, so starting there takes
/// `confirm_home`. Shared folders (`/Users/Shared`) are not homes.
fn home_folder(path: &str) -> bool {
    let unified = path.replace('\\', "/");
    let trimmed = unified
        .strip_prefix("//?/")
        .unwrap_or(&unified)
        .trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if lower == "/root" || lower == "/var/root" {
        return true;
    }
    let windows_drive = |rest: &str| {
        let mut chars = rest.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.next() == Some(':')
    };
    let rest = if windows_drive(&lower) {
        lower.get(2..).and_then(|r| r.strip_prefix("/users/"))
    } else if let Some(wsl) = lower.strip_prefix("/mnt/") {
        wsl.split_once('/')
            .filter(|(drive, _)| drive.len() == 1)
            .and_then(|(_, r)| r.strip_prefix("users/"))
    } else {
        ["/users/", "/home/", "/var/home/", "/export/home/"]
            .iter()
            .find_map(|prefix| lower.strip_prefix(prefix))
    };
    rest.is_some_and(|name| {
        !name.is_empty()
            && !name.contains('/')
            && !matches!(name, "shared" | "public" | "all users" | "default")
    })
}

#[cfg(test)]
pub(super) fn home_folder_for_test(path: &str) -> bool {
    home_folder(path)
}

const HOME_REFUSAL: &str =
    "project is the home folder itself; start work in the project's own folder";

/// Most running sessions a refused start names.
const MAX_EXISTING: usize = 5;

/// Where agents keep a project's separate working copies, inside it.
const WORKTREES: [&str; 2] = [".claude/worktrees/", ".worktrees/"];

/// Whether `cwd` is `project`'s folder (`Some(true)`) or one of its
/// working copies (`Some(false)`). Any other folder inside it is another
/// project: a parent folder such as `~/work` holds many.
fn same_project(cwd: &str, project: &str) -> Option<bool> {
    let plain = |path: &str| path.trim_end_matches(['/', '\\']).replace('\\', "/");
    // A folder its host did not report, or kept private.
    if cwd.is_empty() {
        return None;
    }
    let (cwd, project) = (plain(cwd), plain(project));
    if cwd == project {
        return Some(true);
    }
    let inside = cwd.strip_prefix(&project)?.strip_prefix('/')?;
    WORKTREES
        .iter()
        .any(|dir| inside.starts_with(dir))
        .then_some(false)
}

/// Agent sessions already running in `project` on `host`, or in one of its
/// working copies, that a follow-up can reach: what `start_work` offers
/// before it makes another session there. Empty when follow-ups are off for this connection, so a start is
/// never refused for a session the caller cannot continue.
async fn running_in(state: &AppState, host: &str, project: &str) -> Vec<Value> {
    let (None, Some(fleet)) = (followup_off(state, Scope::Operate), &state.fleet) else {
        return Vec::new();
    };
    let snapshot = fleet.store.snapshot_selected(None).await;
    let Some((section, remote)) = snapshot
        .hosts
        .iter()
        .find(|section| section.alias == host)
        .and_then(|section| Some((section, section.remote.as_ref()?)))
    else {
        return Vec::new();
    };
    // Each agent as a device's Fleet answer shows it: what its own host
    // classified as private, or all free text from a host that classifies
    // nothing, is gone before anything here is matched or cut.
    let mut shown = serde_json::to_value(section).unwrap_or_default();
    crate::fleet::public_remote_agents(&mut shown);
    let (mut rows, mut copies) = (Vec::new(), Vec::new());
    for (index, agent) in remote.agents.iter().enumerate() {
        let mut shown = shown
            .pointer_mut(&format!("/remote/agents/{index}"))
            .map(Value::take)
            .unwrap_or_default();
        crate::home_board::device_row(&mut shown);
        if agent.pane.is_none()
            || agent.session_id.is_empty()
            || rows
                .iter()
                .chain(&copies)
                .any(|row: &Value| row["session_id"] == agent.session_id.as_str())
        {
            continue;
        }
        let cwd = shown["cwd"].as_str().unwrap_or("");
        let Some(own_folder) = same_project(cwd, project) else {
            continue;
        };
        let followup = devices::followup_availability(&snapshot, host, &agent.session_id);
        if !followup.starts_with("available") {
            continue;
        }
        let mut row = json!({
            "session_id": agent.session_id,
            "kind": agent.kind,
            "state": agent.state,
            "followup": followup,
        });
        // Classified whole: cut first, a title naming an external
        // participant's part past the cut would keep its beginning.
        if let Some(title) = shown["ai_title"]
            .as_str()
            .map(compact::line)
            .filter(|t| !t.is_empty())
        {
            row["title"] = json!(title);
        }
        if own_folder {
            rows.push(row);
            if rows.len() == MAX_EXISTING {
                break;
            }
        } else if copies.len() < MAX_EXISTING {
            row["folder"] = json!(cwd);
            copies.push(row);
        }
    }
    rows.append(&mut copies);
    rows.truncate(MAX_EXISTING);
    rows
}

/// Hold the folder for a new start, or say why not: the sessions already
/// running there, or the work any device just started there. `missing`
/// is the note for a client without `send_followup`, empty when this device
/// cannot send follow-ups at all.
async fn take_folder<'a>(
    state: &'a AppState,
    device: &str,
    key: &str,
    (host, project): (&str, &str),
    missing: &str,
) -> Result<devices::FolderHold<'a>, Value> {
    let existing = running_in(state, host, project).await;
    if !existing.is_empty() {
        return Err(json!({
            "error": "agent sessions already run in this folder; continue one instead of starting another",
            "host": host,
            "project": project,
            "existing_sessions": existing,
            "hint": format!("send the request to one of existing_sessions with send_followup (host, session_id); retry start_work with new_session true only when the person wants a separate new session{missing}"),
        }));
    }
    state
        .devices
        .hold_folder(device, key, host, project)
        .map_err(|recent| {
            // Still being checked: it may yet be refused.
            if recent.work.is_none() {
                return json!({
                    "error": "another request is starting work in this folder right now; this one started nothing",
                    "host": host,
                    "project": project,
                    "hint": "call start_work again in a few seconds with the same idempotency_key: it names the work the other request started, or starts this one if that was refused",
                });
            }
            let continue_it = if missing.is_empty() {
                ""
            } else {
                "; continue it there with send_followup"
            };
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            json!({
                "error": "work was just started in this folder; nothing more was started",
                "host": host,
                "project": project,
                "recent_start": {
                    "work": recent.work,
                    "seconds_ago": (now - recent.at).max(0),
                },
                "hint": format!("if this is the same request, it is already under way: do not start it again. Its session shows in list_hosts soon{continue_it}. Retry start_work with new_session true only when the person wants a separate new session{missing}"),
            })
        })
}

/// `start_work`: `POST /api/device/work` as the phone sends it. Before a
/// new start (not a retry of one already made with this key) it refuses
/// the home folder without `confirm_home`, and, unless `new_session`,
/// offers the sessions already running in that folder and names work any
/// device just started there, whose agents do not show yet. When the route
/// refuses the pipeline or project, the result also names the valid ones and the
/// folders like the one asked for, so the model can retry with one of them.
async fn start(
    state: &AppState,
    headers: &HeaderMap,
    device: &DeviceAuth,
    args: &Value,
) -> (StatusCode, Value) {
    let flag = |name: &str| args.get(name).and_then(Value::as_bool).unwrap_or(false);
    // A start the route refuses anyway (off, or no valid key) or a retry of
    // one already made skips these checks: its own answer comes first.
    let fresh = state.config.allow_work_start
        && arg(args, "idempotency_key")
            .filter(|key| uuid::Uuid::parse_str(key).is_ok())
            .is_some_and(|key| state.devices.find_start(&device.id, key).is_none());
    let missing = match followup_off(state, device.scope) {
        None => format!(". {TOOL_MISSING}"),
        Some(_) => String::new(),
    };
    // Held until the route has reserved the start or refused it.
    let mut hold = None;
    if let (true, Some(host), Some(project)) = (fresh, arg(args, "host"), arg(args, "project")) {
        if home_folder(project) && !flag("confirm_home") {
            return (
                StatusCode::BAD_REQUEST,
                json!({
                    "error": HOME_REFUSAL,
                    "hint": "find the project's folder with list_work_options query (its name), or ask the person which folder; pass confirm_home true only when the person asked for work in the home folder itself",
                }),
            );
        }
        if !flag("new_session") {
            let key = arg(args, "idempotency_key").unwrap_or_default();
            match take_folder(state, &device.id, key, (host, project), &missing).await {
                Ok(taken) => hold = Some(taken),
                Err(refusal) => return (StatusCode::CONFLICT, refusal),
            }
        }
    }
    let body = json!({
        "idempotency_key": arg(args, "idempotency_key"),
        "host": arg(args, "host"),
        "project": arg(args, "project"),
        "pipeline": arg(args, "pipeline"),
        "request": arg(args, "request"),
    });
    let (status, mut answer) = route(
        state,
        headers,
        Method::POST,
        "/api/device/work",
        Some(&body),
    )
    .await;
    drop(hold);
    let refused = answer.get("error").and_then(Value::as_str);
    let project_refused = refused == Some(CHOOSE_AGAIN[1]);
    let (Some(host), true) = (
        arg(args, "host"),
        status == StatusCode::BAD_REQUEST && refused.is_some_and(|e| CHOOSE_AGAIN.contains(&e)),
    ) else {
        return (status, answer);
    };
    let first = Page {
        offset: 0,
        limit: compact::MAX_LIMIT,
    };
    let (listed, options) = work_options(state, headers, host, None, first).await;
    if listed.is_success() {
        answer["valid_pipelines"] = options["pipelines"].as_array().map_or(Value::Null, |all| {
            all.iter().map(|p| p["name"].clone()).collect()
        });
        answer["valid_projects"] = options["projects"].clone();
        for key in ["projects_total", "projects_truncated"] {
            if let Some(value) = options.get(key) {
                answer[key] = value.clone();
            }
        }
        let mut hint = "retry start_work with a pipeline and a project exactly as listed here (list_work_options shows the pipelines' descriptions)".to_owned();
        if project_refused {
            hint.push_str("; similar_projects are the host's folders named like the one asked for; never fall back to the home folder or another unrelated folder: if none is the project, ask the person");
        }
        if let Some(next) = options.get("next_cursor") {
            answer["pipelines_total"] = options["total"].clone();
            answer["pipelines_next_cursor"] = next.clone();
            hint.push_str(
                "; for more pipelines call list_work_options with cursor = pipelines_next_cursor",
            );
        }
        if let Some(count) = options.get("not_listable") {
            answer["not_listable"] = count.clone();
        }
        answer["hint"] = json!(hint);
    }
    (status, answer)
}

/// One waiting item and the host section it is in.
struct Found {
    item: Value,
    alias: String,
    local: bool,
}

impl Found {
    fn kind(&self) -> &str {
        self.item.get("kind").and_then(Value::as_str).unwrap_or("")
    }

    fn view(&self) -> Value {
        json!({ "host": self.alias, "local": self.local, "item": self.item })
    }
}

fn item_id(item: &Value) -> Option<&str> {
    let key = match item.get("kind").and_then(Value::as_str)? {
        "human_request" => "request_id",
        "review" => "id",
        "agent_waiting" => "session_id",
        _ => return None,
    };
    item.get(key).and_then(Value::as_str)
}

/// The waiting item with this id, as `GET /api/decisions` shows it to this
/// device.
async fn find(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    host: Option<&str>,
) -> Result<Option<Found>, (StatusCode, Value)> {
    let (status, queue) = route(
        state,
        headers,
        Method::GET,
        &format!("/api/decisions?limit={FIND_LIMIT}"),
        None,
    )
    .await;
    if !status.is_success() {
        return Err((status, queue));
    }
    let sections = queue
        .get("hosts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for section in sections {
        let alias = section
            .get("alias")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if host.is_some_and(|host| host != alias) {
            continue;
        }
        let local = section
            .get("local")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let items = section
            .pointer("/queue/items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(item) = items.into_iter().find(|item| item_id(item) == Some(id)) {
            return Ok(Some(Found { item, alias, local }));
        }
    }
    Ok(None)
}

async fn answer(
    state: &AppState,
    headers: &HeaderMap,
    scope: Scope,
    args: &Value,
) -> (StatusCode, Value) {
    let Some(id) = arg(args, "id") else {
        return refuse(StatusCode::BAD_REQUEST, "id is required");
    };
    let before = match find(state, headers, id, arg(args, "host")).await {
        Ok(Some(found)) => found,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "nothing is waiting with that id"),
        Err(failure) => return failure,
    };
    if before.kind() == "agent_waiting" {
        return waiting_refusal(state, scope, &before.alias, id);
    }
    let Some(generation) = args.get("generation").and_then(Value::as_u64) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "generation is required: read the decision with get_decision first",
        );
    };
    let submission = match arg(args, "idempotency_key") {
        Some(key) if uuid::Uuid::parse_str(key).is_ok() => key.to_ascii_lowercase(),
        Some(_) => return refuse(StatusCode::BAD_REQUEST, "idempotency_key must be a UUID"),
        None => uuid::Uuid::new_v4().to_string(),
    };
    let host = (!before.local).then(|| before.alias.clone());
    let (path, body) = match before.kind() {
        "human_request" => (
            format!("/api/decisions/requests/{}", segment(id)),
            json!({
                "answer": arg(args, "answer").unwrap_or(""),
                "host": host,
                "declined": args.get("declined").and_then(Value::as_bool).unwrap_or(false),
                "approval": arg(args, "approval"),
                "submission": submission,
                "generation": generation,
            }),
        ),
        "review" => {
            let Some(disposition) = arg(args, "disposition") else {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    "a review item needs disposition: accepted, returned or withdrawn",
                );
            };
            (
                format!("/api/decisions/reviews/{}", segment(id)),
                json!({
                    "disposition": disposition,
                    "note": arg(args, "answer"),
                    "option": arg(args, "option"),
                    "host": host,
                    "submission": submission,
                    "generation": generation,
                }),
            )
        }
        _ => return refuse(StatusCode::CONFLICT, "this item cannot be answered here"),
    };
    let (status, receipt) = route(state, headers, Method::POST, &path, Some(&body)).await;
    let after = match find(state, headers, id, Some(&before.alias)).await {
        Ok(found) => found.map(|found| found.item),
        Err(_) => None,
    };
    let summary = json!({
        "before": before.view(),
        "after": after,
        "receipt": receipt,
        "idempotency_key": submission,
    });
    if status.is_success() {
        (status, summary)
    } else {
        (
            status,
            json!({ "error": receipt.get("error").cloned().unwrap_or(Value::Null), "before": summary["before"], "receipt": receipt }),
        )
    }
}

/// `answer_decision` on a waiting agent: it has no formal question. Say
/// how to reach it instead, with the exact arguments.
fn waiting_refusal(
    state: &AppState,
    scope: Scope,
    host: &str,
    session: &str,
) -> (StatusCode, Value) {
    let base =
        "this agent is waiting without a formal question, so answer_decision cannot answer it";
    match followup_off(state, scope) {
        None => (
            StatusCode::CONFLICT,
            json!({
                "error": format!("{base}; to tell it what to do (also when it asked in prose), call send_followup"),
                "use": {
                    "tool": "send_followup",
                    "arguments": {
                        "host": host,
                        "session_id": session,
                        "text": "<what the person wants it to do>",
                        "idempotency_key": "<a new UUID>",
                    },
                },
                "hint": TOOL_MISSING,
            }),
        ),
        Some(why) => refuse(
            StatusCode::CONFLICT,
            &format!("{base}; it can be answered only in its own terminal ({why})"),
        ),
    }
}

/// `get_decision`: one item in full; a waiting agent also says how it is
/// answered (with `send_followup`, not `answer_decision`).
async fn decision(
    state: &AppState,
    headers: &HeaderMap,
    scope: Scope,
    args: &Value,
) -> (StatusCode, Value) {
    let Some(id) = arg(args, "id") else {
        return refuse(StatusCode::BAD_REQUEST, "id is required");
    };
    match find(state, headers, id, arg(args, "host")).await {
        Ok(Some(found)) => {
            let mut view = found.view();
            if found.kind() == "agent_waiting" {
                view["answer_with"] = waiting_answer(state, scope, &found.alias, id);
                view["note"] = json!(
                    "a waiting agent has no formal question; answer_decision cannot answer it. \
                     To tell it what to do (also when it asked in prose, e.g. whether to commit), use send_followup."
                );
            }
            (StatusCode::OK, view)
        }
        Ok(None) => refuse(StatusCode::NOT_FOUND, "nothing is waiting with that id"),
        Err(failure) => failure,
    }
}

/// `capture_agent`: the output, and whether a follow-up can reach it.
async fn capture(state: &AppState, headers: &HeaderMap, args: &Value) -> (StatusCode, Value) {
    let body = json!({ "host": arg(args, "host"), "session_id": arg(args, "session_id") });
    let (status, mut out) = route(
        state,
        headers,
        Method::POST,
        "/api/device/capture",
        Some(&body),
    )
    .await;
    if status.is_success() && out.is_object() {
        let mut row = [json!({ "session_id": arg(args, "session_id") })];
        mark_followups(state, arg(args, "host").unwrap_or(""), &mut row).await;
        out["followup"] = row[0]["followup"].take();
    }
    (status, out)
}
