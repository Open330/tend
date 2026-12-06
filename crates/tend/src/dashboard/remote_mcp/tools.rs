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
//! | `list_hosts` | `GET /api/device/hosts` (`/api/device/fleet` for `operate`) | read |
//! | `capture_agent` | `POST /api/device/capture` | operate |
//! | `start_work` | `POST /api/device/work` | operate |
use super::oauth;
use crate::dashboard::devices::{self, DeviceAuth, Scope};
use crate::dashboard::server::AppState;
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::State,
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};
use tower::ServiceExt as _;

/// Protocol versions this server speaks, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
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

/// `GET`/`DELETE /mcp`: this server opens no stream and keeps no session.
pub(super) async fn no_stream() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}

/// `POST /mcp`.
pub(super) async fn mcp(
    State(state): State<AppState>,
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
        if !PROTOCOL_VERSIONS
            .iter()
            .any(|known| version.as_bytes() == known.as_bytes())
        {
            return rpc_error(
                StatusCode::BAD_REQUEST,
                &Value::Null,
                -32600,
                "unsupported MCP-Protocol-Version",
            );
        }
    }
    let Some(device) = devices::device_auth(&state, &headers) else {
        return unauthorized(&state);
    };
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
    // A notification or a response: nothing to answer.
    let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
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
            rpc_result(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "tend", "title": "Tend", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": instructions(device.scope),
                }),
            )
        }
        "ping" => rpc_result(&id, json!({})),
        "tools/list" => rpc_result(&id, json!({ "tools": list(device.scope) })),
        "tools/call" => {
            // Every authenticated attempt is a line, refused ones included.
            let name = params.get("name").and_then(Value::as_str);
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !state.remote_mcp.allow_call(&device.id) {
                audit_call(&state, &device, name, &args, StatusCode::TOO_MANY_REQUESTS).await;
                return rpc_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    &id,
                    -32000,
                    "too many tool calls; wait a minute",
                );
            }
            let Some(name) = name else {
                audit_call(&state, &device, None, &args, StatusCode::BAD_REQUEST).await;
                return rpc_error(StatusCode::OK, &id, -32602, "tools/call needs a name");
            };
            if let Some(result) = call(&state, &headers, &device, name, &args).await {
                rpc_result(&id, result)
            } else {
                audit_call(&state, &device, Some(name), &args, StatusCode::NOT_FOUND).await;
                rpc_error(StatusCode::OK, &id, -32602, "unknown tool")
            }
        }
        _ => rpc_error(StatusCode::OK, &id, -32601, "method not found"),
    }
}

fn instructions(scope: Scope) -> String {
    let can = match scope {
        Scope::Read => "read what is waiting on the person (questions from coding agents, results to review)",
        Scope::Decide => "read what is waiting on the person and answer it",
        Scope::Operate => "read and answer what is waiting on the person, mark finished results reviewed, see hosts and agents' recent output, and start new work",
    };
    format!(
        "Tend runs coding agents across the person's machines. This connection may {can}. \
         Before answering, read the decision with get_decision and pass its generation; \
         answers are refused if the question changed since. Answer only what the person told you to."
    )
}

struct Tool {
    name: &'static str,
    scope: Scope,
    title: &'static str,
    description: &'static str,
    read_only: bool,
    schema: fn() -> Value,
}

fn empty() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "get_home",
        scope: Scope::Read,
        title: "Home",
        description: "What needs the person now (Your turn) and how much is waiting. With operate access, also what is running and finished.",
        read_only: true,
        schema: empty,
    },
    Tool {
        name: "list_decisions",
        scope: Scope::Read,
        title: "List decisions",
        description: "Every question, waiting agent and review item that needs the person, per host, in queue order.",
        read_only: true,
        schema: || json!({
            "type": "object",
            "properties": { "limit": { "type": "integer", "minimum": 1, "maximum": 200 } },
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "get_decision",
        scope: Scope::Read,
        title: "Get a decision",
        description: "One decision by id (a question's request_id, a review item's id, or a waiting agent's session_id), with the generation to answer it at.",
        read_only: true,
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
        description: "Answer a question (answer text, or approval approved/declined, or declined) or decide a review item (disposition accepted/returned/withdrawn). Requires the generation get_decision returned; refused if the item changed since. Returns the item before and after and the receipt.",
        read_only: false,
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
        description: "The hosts: name, reachability, version and how many agents are in each state. With operate access, also each agent (session_id, state, folder, last prompt), for capture_agent.",
        read_only: true,
        schema: empty,
    },
    Tool {
        name: "capture_agent",
        scope: Scope::Operate,
        title: "Capture an agent",
        description: "One agent's recent output (sanitized, bounded), by host alias and session_id from list_hosts.",
        read_only: true,
        schema: || json!({
            "type": "object",
            "properties": { "host": { "type": "string" }, "session_id": { "type": "string" } },
            "required": ["host", "session_id"],
            "additionalProperties": false,
        }),
    },
    Tool {
        name: "start_work",
        scope: Scope::Operate,
        title: "Start new work",
        description: "Start new work on a host with one of its pipelines and approved projects. Create-only; the idempotency_key (a UUID) makes a retry return the first start's outcome.",
        read_only: false,
        schema: || json!({
            "type": "object",
            "properties": {
                "idempotency_key": { "type": "string", "format": "uuid" },
                "host": { "type": "string" },
                "project": { "type": "string" },
                "pipeline": { "type": "string" },
                "request": { "type": "string" },
            },
            "required": ["idempotency_key", "host", "project", "pipeline", "request"],
            "additionalProperties": false,
        }),
    },
];

/// The tools this scope may call.
pub(super) fn list(scope: Scope) -> Vec<Value> {
    TOOLS
        .iter()
        .filter(|tool| tool.scope <= scope)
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
    json!({
        "content": [{ "type": "text", "text": content.to_string() }],
        "structuredContent": content,
        "isError": error,
    })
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

/// The identifiers a call names, for its audit line: only these keys,
/// only strings, bounded, control characters refused. Never a body
/// (`answer`, `request`, `note`).
fn target(args: &Value) -> Value {
    const KEYS: [&str; 6] = [
        "id",
        "host",
        "session_id",
        "project",
        "pipeline",
        "idempotency_key",
    ];
    let mut out = serde_json::Map::new();
    for key in KEYS {
        let Some(value) = args.get(key) else { continue };
        let shown = match value.as_str() {
            Some(text) if text.chars().count() <= 200 && !text.chars().any(char::is_control) => {
                json!(text)
            }
            _ => json!("<invalid>"),
        };
        out.insert(key.to_owned(), shown);
    }
    Value::Object(out)
}

/// One `mcp_tool` audit line: the device and its client, who approved it,
/// the tool (as named, bounded), the target identifiers and the status.
async fn audit_call(
    state: &AppState,
    device: &DeviceAuth,
    tool: Option<&str>,
    args: &Value,
    status: StatusCode,
) {
    let tool = tool.map(|name| {
        if name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            name.to_owned()
        } else {
            "<invalid>".to_owned()
        }
    });
    devices::audit_entry(
        state,
        json!({
            "by": devices::Device::label(&device.name, &device.id),
            "account": { "credential": "device", "device": device.id, "approved_by": device.approved_by },
            "client": device.client,
            "scope": device.scope, "action": "mcp_tool", "tool": tool,
            "target": target(args), "status": status.as_u16(),
        }),
    )
    .await;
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
    audit_call(state, device, Some(tool.name), args, status).await;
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
        "get_home" => {
            let path = if device.scope == Scope::Operate {
                "/api/device/home"
            } else {
                "/api/decisions/turn"
            };
            route(state, headers, Method::GET, path, None).await
        }
        "list_decisions" => {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 200);
            route(
                state,
                headers,
                Method::GET,
                &format!("/api/decisions?limit={limit}"),
                None,
            )
            .await
        }
        "get_decision" => {
            let Some(id) = arg(args, "id") else {
                return refuse(StatusCode::BAD_REQUEST, "id is required");
            };
            match find(state, headers, id, arg(args, "host")).await {
                Ok(Some(found)) => (StatusCode::OK, found.view()),
                Ok(None) => refuse(StatusCode::NOT_FOUND, "nothing is waiting with that id"),
                Err(failure) => failure,
            }
        }
        "answer_decision" => answer(state, headers, args).await,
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
        "list_hosts" => {
            let path = if device.scope == Scope::Operate {
                "/api/device/fleet"
            } else {
                "/api/device/hosts"
            };
            route(state, headers, Method::GET, path, None).await
        }
        "capture_agent" => {
            let body = json!({ "host": arg(args, "host"), "session_id": arg(args, "session_id") });
            route(
                state,
                headers,
                Method::POST,
                "/api/device/capture",
                Some(&body),
            )
            .await
        }
        "start_work" => {
            let body = json!({
                "idempotency_key": arg(args, "idempotency_key"),
                "host": arg(args, "host"),
                "project": arg(args, "project"),
                "pipeline": arg(args, "pipeline"),
                "request": arg(args, "request"),
            });
            route(
                state,
                headers,
                Method::POST,
                "/api/device/work",
                Some(&body),
            )
            .await
        }
        _ => refuse(StatusCode::NOT_FOUND, "unknown tool"),
    }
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

async fn answer(state: &AppState, headers: &HeaderMap, args: &Value) -> (StatusCode, Value) {
    let Some(id) = arg(args, "id") else {
        return refuse(StatusCode::BAD_REQUEST, "id is required");
    };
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
    let before = match find(state, headers, id, arg(args, "host")).await {
        Ok(Some(found)) => found,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "nothing is waiting with that id"),
        Err(failure) => return failure,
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
        _ => {
            return refuse(
                StatusCode::CONFLICT,
                "this agent is waiting in its terminal; it cannot be answered here",
            )
        }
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
