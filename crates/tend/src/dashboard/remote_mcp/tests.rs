//! Remote MCP: the OAuth flow is device pairing, the token is a device
//! token, and every tool reaches only what that device's routes reach.
use crate::collaboration::{
    CollaborationOptions, CollaborationStore, HumanAction, NewRequest, Participant,
};
use crate::dashboard::server::{router, AppState};
use crate::dashboard::DashboardConfig;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const TOKEN: &str = "operator-token";
const ORIGIN: &str = "https://tend.example";
const REDIRECT: &str = "https://client.example/callback";
const VERIFIER: &str = "a-long-enough-pkce-code-verifier-0123456789-abcdefghijkl";

fn state_with(remote_mcp: bool) -> AppState {
    let mut config = DashboardConfig::loopback_default();
    config.token = Some(TOKEN.into());
    config.remote_mcp_origin = remote_mcp.then(|| ORIGIN.to_owned());
    AppState::new(
        crate::Store::shared(),
        Arc::new(config),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
            60,
        ))),
        crate::session::PtySessionBackend::shared(),
    )
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    fn location(&self) -> url::Url {
        url::Url::parse(self.headers[header::LOCATION].to_str().unwrap()).unwrap()
    }
}

async fn send(app: &Router, request: Request<Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 22).await.unwrap();
    Reply {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

async fn get(app: &Router, uri: &str) -> Reply {
    send(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn post_json(app: &Router, uri: &str, bearer: Option<&str>, body: &Value) -> Reply {
    let mut request = Request::post(uri).header(header::CONTENT_TYPE, "application/json");
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    send(app, request.body(Body::from(body.to_string())).unwrap()).await
}

async fn token_request(app: &Router, form: &[(&str, &str)]) -> Reply {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    send(
        app,
        Request::post("/oauth/token")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
    )
    .await
}

fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn register(app: &Router) -> String {
    register_with(app, json!({})).await
}

/// Register `ChatGPT` at [`REDIRECT`] with these extra metadata fields.
async fn register_with(app: &Router, extra: Value) -> String {
    let mut body = json!({"client_name": "ChatGPT", "redirect_uris": [REDIRECT]});
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    let reply = post_json(app, "/oauth/register", None, &body).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text);
    reply.json()["client_id"].as_str().unwrap().to_owned()
}

fn authorize_uri(client_id: &str, scope: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", REDIRECT),
            ("code_challenge", &challenge(VERIFIER)),
            ("code_challenge_method", "S256"),
            ("state", "xyz"),
            ("scope", scope),
            ("resource", &format!("{ORIGIN}/mcp")),
        ])
        .finish();
    format!("/oauth/authorize?{query}")
}

/// The waiting page's refresh target and the code it shows.
fn waiting(reply: &Reply) -> (String, String) {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let start = reply.text.find("url=").unwrap() + 4;
    let end = start + reply.text[start..].find('"').unwrap();
    let wait = reply.text[start..end].to_owned();
    let start = reply.text.find("class=\"code\">").unwrap() + 13;
    let code = reply.text[start..start + 9].to_owned();
    (wait, code)
}

/// Register, authorize, approve with `grant`, and return (the redirect's
/// code, the wait URI).
async fn approved_code(app: &Router, scope: &str, grant: &str) -> (String, String) {
    let client_id = register(app).await;
    approved_code_for(app, &client_id, scope, grant).await
}

/// [`approved_code`] for a client already registered.
async fn approved_code_for(
    app: &Router,
    client_id: &str,
    scope: &str,
    grant: &str,
) -> (String, String) {
    let client_id = client_id.to_owned();
    let page = get(app, &authorize_uri(&client_id, scope)).await;
    let (wait, user_code) = waiting(&page);
    assert!(page.text.contains("ChatGPT"));
    assert!(page.text.contains("client.example"));
    // Nothing is granted by waiting.
    let still = get(app, &wait).await;
    assert_eq!(still.status, StatusCode::OK);
    // The operator looks the code up (an `mcp` device) and approves it.
    let looked = post_json(
        app,
        "/api/devices/lookup",
        Some(TOKEN),
        &json!({"user_code": user_code}),
    )
    .await;
    assert_eq!(looked.status, StatusCode::OK, "{}", looked.text);
    assert_eq!(looked.json()["request"]["platform"], "mcp");
    assert_eq!(looked.json()["request"]["name"], "ChatGPT · client.example");
    let approved = post_json(
        app,
        "/api/devices/approve",
        Some(TOKEN),
        &json!({"user_code": user_code, "scope": grant}),
    )
    .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text);
    let back = get(app, &wait).await;
    assert_eq!(back.status, StatusCode::SEE_OTHER, "{}", back.text);
    let location = back.location();
    assert_eq!(
        format!(
            "{}://{}{}",
            location.scheme(),
            location.host_str().unwrap(),
            location.path()
        ),
        REDIRECT
    );
    let pairs: std::collections::HashMap<_, _> = location.query_pairs().into_owned().collect();
    assert_eq!(pairs["state"], "xyz");
    assert_eq!(pairs["iss"], ORIGIN);
    (pairs["code"].clone(), client_id)
}

async fn connect(app: &Router, scope: &str, grant: &str) -> String {
    let (code, client_id) = approved_code(app, scope, grant).await;
    let reply = token_request(
        app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let body = reply.json();
    assert_eq!(body["token_type"], "Bearer");
    let token = body["access_token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("tdv_"));
    // A code works once.
    let again = token_request(
        app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client_id),
            ("code_verifier", VERIFIER),
        ],
    )
    .await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(again.json()["error"], "invalid_grant");
    token
}

async fn rpc(app: &Router, token: &str, method: &str, params: Value) -> Reply {
    post_json(
        app,
        "/mcp",
        Some(token),
        &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
    )
    .await
}

async fn tool(app: &Router, token: &str, name: &str, arguments: Value) -> Value {
    let reply = rpc(
        app,
        token,
        "tools/call",
        json!({"name": name, "arguments": arguments}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    reply.json()["result"].clone()
}

async fn tool_names(app: &Router, token: &str) -> Vec<String> {
    let reply = rpc(app, token, "tools/list", json!({})).await;
    reply.json()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn nothing_is_served_unless_remote_mcp_is_on() {
    let app = router(state_with(false));
    for uri in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource",
        "/oauth/authorize?client_id=x",
    ] {
        let reply = get(&app, uri).await;
        assert_ne!(reply.status, StatusCode::OK, "{uri}");
        assert!(!reply.text.contains("authorization_endpoint"));
    }
    let reply = post_json(&app, "/mcp", Some("tdv_x"), &json!({})).await;
    assert_ne!(reply.status, StatusCode::OK);
    let reply = post_json(
        &app,
        "/oauth/register",
        None,
        &json!({"redirect_uris": [REDIRECT]}),
    )
    .await;
    assert_ne!(reply.status, StatusCode::CREATED);
}

#[tokio::test]
async fn metadata_names_the_public_origin() {
    let app = router(state_with(true));
    let resource = get(&app, "/.well-known/oauth-protected-resource/mcp")
        .await
        .json();
    assert_eq!(resource["resource"], format!("{ORIGIN}/mcp"));
    assert_eq!(resource["authorization_servers"], json!([ORIGIN]));
    let server = get(&app, "/.well-known/oauth-authorization-server")
        .await
        .json();
    assert_eq!(server["issuer"], ORIGIN);
    assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(
        server["registration_endpoint"],
        format!("{ORIGIN}/oauth/register")
    );
    assert_eq!(
        server["grant_types_supported"],
        json!(["authorization_code", "refresh_token"])
    );
    assert_eq!(
        server["token_endpoint_auth_methods_supported"],
        json!([
            "client_secret_basic",
            "client_secret_post",
            "none",
            "private_key_jwt"
        ])
    );
    assert_eq!(server["client_id_metadata_document_supported"], true);
    assert_eq!(
        server["token_endpoint_auth_signing_alg_values_supported"],
        json!(["RS256", "ES256"])
    );
    // OpenID discovery, which ChatGPT probes, is absent on purpose.
    let openid = get(&app, "/.well-known/openid-configuration").await;
    assert_eq!(
        openid.status,
        StatusCode::NOT_FOUND,
        "not an OpenID provider"
    );
}

#[tokio::test]
async fn an_unauthenticated_call_points_at_the_metadata() {
    let app = router(state_with(true));
    let reply = post_json(
        &app,
        "/mcp",
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let challenge = reply.headers[header::WWW_AUTHENTICATE].to_str().unwrap();
    assert!(challenge.contains(&format!(
        "resource_metadata=\"{ORIGIN}/.well-known/oauth-protected-resource/mcp\""
    )));
    // The operator token is not a device token.
    let reply = post_json(
        &app,
        "/mcp",
        Some(TOKEN),
        &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn registration_refuses_unsafe_clients() {
    let app = router(state_with(true));
    for body in [
        json!({"redirect_uris": []}),
        json!({"redirect_uris": ["http://client.example/cb"]}),
        json!({"redirect_uris": ["https://client.example/cb#frag"]}),
        json!({"redirect_uris": ["javascript:alert(1)"]}),
        json!({"redirect_uris": [REDIRECT], "token_endpoint_auth_method": "private_key_jwt"}),
        json!({"redirect_uris": [REDIRECT], "grant_types": ["client_credentials"]}),
    ] {
        let reply = post_json(&app, "/oauth/register", None, &body).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
    }
    let reply = post_json(
        &app,
        "/oauth/register",
        None,
        &json!({"redirect_uris": ["http://127.0.0.1:33418/cb"]}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::CREATED,
        "a native client on loopback"
    );
}

#[tokio::test]
async fn authorize_never_redirects_to_an_unregistered_address() {
    let app = router(state_with(true));
    let client_id = register(&app).await;
    // A forged client id (the signature does not match).
    let forged = format!("{}x", &client_id[..client_id.len() - 1]);
    let reply = get(&app, &authorize_uri(&forged, "decide")).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(!reply.headers.contains_key(header::LOCATION));
    // A redirect URI the client did not register.
    let uri = authorize_uri(&client_id, "decide").replace("client.example", "evil.example");
    let reply = get(&app, &uri).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(!reply.headers.contains_key(header::LOCATION));
    // No PKCE: back to the client with an error, no pairing request.
    let uri = authorize_uri(&client_id, "decide")
        .replace("code_challenge_method=S256", "code_challenge_method=plain");
    let reply = get(&app, &uri).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert!(reply
        .location()
        .query()
        .unwrap()
        .contains("error=invalid_request"));
    // Another resource.
    let uri =
        authorize_uri(&client_id, "decide").replace("tend.example%2Fmcp", "other.example%2Fmcp");
    let reply = get(&app, &uri).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert!(reply
        .location()
        .query()
        .unwrap()
        .contains("error=invalid_target"));
    // The page cannot be framed and runs no script.
    let page = get(&app, &authorize_uri(&client_id, "decide")).await;
    let csp = page.headers[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    assert!(csp.contains("frame-ancestors 'none'") && csp.contains("default-src 'none'"));
    assert!(!page.text.contains("<script"));
}

#[tokio::test]
async fn a_wrong_verifier_burns_the_code_and_its_device() {
    let state = state_with(true);
    let app = router(state.clone());
    let (code, client_id) = approved_code(&app, "decide", "decide").await;
    assert_eq!(state.devices.list().len(), 1);
    let reply = token_request(
        &app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client_id),
            (
                "code_verifier",
                "not-the-verifier-not-the-verifier-not-the-verifier",
            ),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert!(
        state.devices.list().is_empty(),
        "the device never becomes usable"
    );
    // The right verifier no longer helps.
    let reply = token_request(
        &app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client_id),
            ("code_verifier", VERIFIER),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one client's whole session
async fn a_decide_client_reads_and_answers_but_cannot_operate() {
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let asker: Participant = serde_json::from_value(json!({
        "agent_kind": "codex", "agent_session_id": "agent", "pane": "%1",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
        "state": "idle", "launch_purpose": "worker"
    }))
    .unwrap();
    let question = mailbox
        .create(
            asker.clone(),
            Participant::console(asker.room.clone()),
            NewRequest {
                body: "Which region?".into(),
                human_action: Some(HumanAction::Choice),
                ..NewRequest::default()
            },
        )
        .await
        .unwrap()
        .id;
    let state = state_with(true).with_collaboration(Arc::clone(&mailbox));
    let app = router(state.clone());
    let token = connect(&app, "decide", "decide").await;

    let init = rpc(
        &app,
        &token,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    )
    .await;
    assert_eq!(init.json()["result"]["protocolVersion"], "2025-06-18");
    let names = tool_names(&app, &token).await;
    assert_eq!(
        names,
        [
            "get_home",
            "list_decisions",
            "get_decision",
            "answer_decision",
            "list_hosts"
        ]
    );

    let found = tool(&app, &token, "get_decision", json!({"id": question})).await;
    assert_eq!(found["isError"], false, "{found}");
    let generation = found["structuredContent"]["item"]["generation"]
        .as_u64()
        .unwrap();
    assert_eq!(
        tool(&app, &token, "get_home", json!({})).await["isError"],
        false
    );

    // A stale generation is refused and changes nothing.
    let outdated = tool(
        &app,
        &token,
        "answer_decision",
        json!({"id": question, "generation": generation + 7, "answer": "eu"}),
    )
    .await;
    assert_eq!(outdated["isError"], true, "{outdated}");
    assert_eq!(outdated["structuredContent"]["status"], 409);

    let answered = tool(
        &app,
        &token,
        "answer_decision",
        json!({"id": question, "generation": generation, "answer": "eu-west-1"}),
    )
    .await;
    assert_eq!(answered["isError"], false, "{answered}");
    let summary = &answered["structuredContent"];
    assert_eq!(summary["before"]["item"]["request_id"], question.as_str());
    assert!(summary["after"].is_null(), "answered: no longer waiting");
    assert!(summary["receipt"].is_object());

    // Operate tools are refused, even when named directly.
    for (name, args) in [
        ("capture_agent", json!({"host": "h", "session_id": "s"})),
        (
            "start_work",
            json!({"idempotency_key": uuid::Uuid::new_v4().to_string(), "host": "h", "project": "p", "pipeline": "x", "request": "r"}),
        ),
        ("mark_reviewed", json!({"id": "work:x", "review_key": "k"})),
        ("list_work_options", json!({"host": "h"})),
    ] {
        let refused = tool(&app, &token, name, args).await;
        assert_eq!(refused["isError"], true, "{name}");
        assert_eq!(refused["structuredContent"]["status"], 403, "{name}");
    }
    let unknown = rpc(
        &app,
        &token,
        "tools/call",
        json!({"name": "send_prompt", "arguments": {}}),
    )
    .await;
    assert_eq!(unknown.json()["error"]["code"], -32602);

    // The device token reaches no operator route.
    for uri in ["/api/home", "/api/panes", "/api/devices"] {
        let reply = send(
            &app,
            Request::get(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert!(
            matches!(
                reply.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ),
            "{uri}: {}",
            reply.status
        );
    }

    // Removing the device in Access revokes the connection.
    let id = state.devices.list()[0].id.clone();
    assert_eq!(state.devices.list()[0].platform, "mcp");
    assert!(state.devices.remove(&id).unwrap());
    let gone = rpc(&app, &token, "tools/list", json!({})).await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_read_client_only_reads_and_is_never_widened() {
    let state = state_with(true);
    let app = router(state.clone());
    // The client asks for everything; the operator grants read... which
    // `approve` reads as "at most what was asked": the client asked
    // `read` here, so even an operate grant stays read.
    let token = connect(&app, "read", "operate").await;
    let names = tool_names(&app, &token).await;
    assert_eq!(
        names,
        ["get_home", "list_decisions", "get_decision", "list_hosts"]
    );
    // Its hosts are the read-safe summary route (no Fleet here: 503).
    let hosts = tool(&app, &token, "list_hosts", json!({})).await;
    assert_eq!(hosts["structuredContent"]["status"], 503, "{hosts}");
    let refused = tool(
        &app,
        &token,
        "answer_decision",
        json!({"id": "x", "generation": 1}),
    )
    .await;
    assert_eq!(refused["structuredContent"]["status"], 403);
    // Directly, too: a read device never answers.
    let reply = post_json(
        &app,
        "/api/decisions/seen",
        Some(&token),
        &json!({"request_id": "x"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send(
        &app,
        Request::get("/api/decisions")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    // Limiting it keeps it read.
    let id = state.devices.list()[0].id.clone();
    let limited = post_json(
        &app,
        &format!("/api/devices/{id}/limit"),
        Some(TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(limited.status, StatusCode::OK);
    assert_eq!(limited.json()["scope"], "read");
    assert_eq!(
        state.devices.list()[0].scope,
        crate::dashboard::devices::Scope::Read
    );
}

#[tokio::test]
async fn notifications_are_accepted_without_an_answer() {
    let app = router(state_with(true));
    let token = connect(&app, "decide", "decide").await;
    let reply = post_json(
        &app,
        "/mcp",
        Some(&token),
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    assert!(reply.text.is_empty());
    // An MCP client with its token: no server stream.
    let reply = send(
        &app,
        Request::get("/mcp")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn a_browser_gets_connection_steps_instead_of_405() {
    let app = router(state_with(true));
    let html = send(
        &app,
        Request::get("/mcp")
            .header(header::ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(html.status, StatusCode::OK);
    assert!(html.text.contains("Pair a device"));
    let stream = send(
        &app,
        Request::get("/mcp")
            .header(header::ACCEPT, "text/event-stream")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    // Anyone else without a token gets POST's challenge (cloud hosts probe
    // GET for it).
    assert_eq!(stream.status, StatusCode::UNAUTHORIZED);
    for accept in [None, Some("application/json")] {
        let mut request = Request::get("/mcp");
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT, accept);
        }
        let reply = send(&app, request.body(Body::empty()).unwrap()).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{accept:?}");
        let challenge = reply.headers[header::WWW_AUTHENTICATE].to_str().unwrap();
        assert!(challenge.contains(&format!(
            "resource_metadata=\"{ORIGIN}/.well-known/oauth-protected-resource/mcp\""
        )));
    }
}

#[tokio::test]
async fn the_owner_chooses_operate_per_client() {
    let app = router(state_with(true));
    // A cloud host that sends no scope: operate is offered, not given.
    let decide = connect(&app, "", "decide").await;
    assert_eq!(
        tool_names(&app, &decide).await,
        [
            "get_home",
            "list_decisions",
            "get_decision",
            "answer_decision",
            "list_hosts"
        ]
    );
    let operate = connect(&app, "", "operate").await;
    assert_eq!(
        tool_names(&app, &operate).await,
        [
            "get_home",
            "list_decisions",
            "get_decision",
            "answer_decision",
            "mark_reviewed",
            "list_hosts",
            "capture_agent",
            "list_work_options",
            "start_work"
        ]
    );
    // Its operate tools reach the device routes (no Fleet here: 503).
    let hosts = tool(&app, &operate, "list_hosts", json!({})).await;
    assert_eq!(hosts["structuredContent"]["status"], 503, "{hosts}");
    let home = tool(&app, &operate, "get_home", json!({})).await;
    assert_eq!(home["isError"], false, "{home}");
}

#[tokio::test]
async fn metadata_never_names_the_address_it_was_reached_at() {
    // Behind a tunnel tendd sees loopback or the forwarded host; the
    // metadata names only the configured public origin either way.
    let app = router(state_with(true));
    for host in ["127.0.0.1:7878", "localhost:7878"] {
        for uri in [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-authorization-server",
        ] {
            let reply = send(
                &app,
                Request::get(uri)
                    .header(header::HOST, host)
                    .header("x-forwarded-host", "evil.example")
                    .header("x-forwarded-proto", "http")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK, "{uri}");
            assert!(!reply.text.contains("127.0.0.1"), "{}", reply.text);
            assert!(!reply.text.contains("localhost"), "{}", reply.text);
            assert!(!reply.text.contains("evil.example"), "{}", reply.text);
            assert!(!reply.text.contains("http:"), "{}", reply.text);
        }
    }
}

/// Register and authorize; the owner approves `grant`. The wait URI,
/// before anyone polls it after the approval.
async fn approved_wait(app: &Router, uri: &str, grant: &str) -> String {
    let (wait, user_code) = waiting(&get(app, uri).await);
    let approved = post_json(
        app,
        "/api/devices/approve",
        Some(TOKEN),
        &json!({"user_code": user_code, "scope": grant}),
    )
    .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text);
    wait
}

#[tokio::test]
async fn an_overlapping_poll_waits_its_turn_instead_of_dropping_the_approval() {
    let state = state_with(true);
    let app = router(state.clone());
    let client_id = register(&app).await;
    let wait = approved_wait(&app, &authorize_uri(&client_id, "decide"), "decide").await;
    let request = url::Url::parse(&format!("{ORIGIN}{wait}"))
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "request")
        .unwrap()
        .1
        .into_owned();
    let hash = super::oauth::sha256(&request);
    // Poll A holds the slot and has taken the approved device request...
    let a = super::oauth::claim(&state, &hash).unwrap().unwrap();
    let crate::dashboard::devices::Poll::Issued(device, token) = state.devices.poll(&a.device_code)
    else {
        panic!("approved");
    };
    // ...when poll B arrives: it neither polls (which would now say the
    // request is gone) nor drops the request; it shows the page again.
    let b = get(&app, &wait).await;
    assert_eq!(b.status, StatusCode::OK, "{}", b.text);
    assert!(b.text.contains("Checking"));
    assert!(
        super::oauth::claim(&state, &hash).unwrap().is_none(),
        "still A's"
    );
    // A completes: a code the client exchanges.
    super::oauth::finish(&state, &hash);
    let back = super::oauth::issue_code(&state, a, &device, token).await;
    assert_eq!(back.status(), StatusCode::SEE_OTHER);
    let location = url::Url::parse(back.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let pairs: std::collections::HashMap<_, _> = location.query_pairs().into_owned().collect();
    let reply = token_request(
        &app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &pairs["code"]),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    // A later poll of the finished request: used, nothing removed.
    assert_eq!(get(&app, &wait).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(state.devices.list().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_polls_issue_exactly_one_code() {
    let state = state_with(true);
    let app = router(state.clone());
    let client_id = register(&app).await;
    let wait = approved_wait(&app, &authorize_uri(&client_id, "decide"), "decide").await;
    let polls: Vec<_> = (0..8)
        .map(|_| {
            let (app, wait) = (app.clone(), wait.clone());
            tokio::spawn(async move { get(&app, &wait).await.status })
        })
        .collect();
    let mut redirects = 0;
    for poll in polls {
        match poll.await.unwrap() {
            StatusCode::SEE_OTHER => redirects += 1,
            StatusCode::OK | StatusCode::BAD_REQUEST => {}
            other => panic!("unexpected {other}"),
        }
    }
    assert!(redirects <= 1);
    assert_eq!(state.devices.list().len(), 1, "the approval survives");
}

#[tokio::test]
async fn a_redirect_uri_named_at_authorize_must_be_repeated() {
    let state = state_with(true);
    let app = router(state.clone());
    let (code, client_id) = approved_code(&app, "decide", "decide").await;
    for redirect in [None, Some(""), Some("https://client.example/other")] {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", VERIFIER),
        ];
        if let Some(redirect) = redirect {
            form.push(("redirect_uri", redirect));
        }
        let reply = token_request(&app, &form).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{redirect:?}");
        // The first failure burnt the code and its device.
        assert!(state.devices.list().is_empty());
    }
}

#[tokio::test]
async fn foreign_origins_and_unknown_protocol_versions_are_refused() {
    let app = router(state_with(true));
    let token = connect(&app, "decide", "decide").await;
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
    let call = |headers: Vec<(&'static str, &'static str)>| {
        let mut request = Request::post("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        for (name, value) in headers {
            request = request.header(name, value);
        }
        request.body(Body::from(ping.clone())).unwrap()
    };
    let reply = send(&app, call(vec![("origin", "https://evil.example")])).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send(&app, call(vec![("origin", "null")])).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send(&app, call(vec![("origin", ORIGIN)])).await;
    assert_eq!(reply.status, StatusCode::OK, "its own origin");
    let reply = send(&app, call(vec![("mcp-protocol-version", "1999-01-01")])).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let reply = send(&app, call(vec![("mcp-protocol-version", "2025-06-18")])).await;
    assert_eq!(reply.status, StatusCode::OK);
    // No Origin at all: a server-side cloud host.
    let reply = send(&app, call(vec![])).await;
    assert_eq!(reply.status, StatusCode::OK);
}

#[tokio::test]
async fn every_tool_attempt_is_audited_with_its_client_and_no_body() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("audit.ndjson");
    let state = state_with(true).with_decision_audit(Some(log.clone()));
    let app = router(state.clone());
    let token = connect(&app, "", "operate").await;
    let device = state.devices.list()[0].clone();
    let client = device.client.clone().expect("the device keeps its client");
    let key = uuid::Uuid::new_v4().to_string();
    tool(
        &app,
        &token,
        "start_work",
        json!({"idempotency_key": key, "host": "h", "project": "/p", "pipeline": "x", "request": "SECRET-REQUEST-BODY"}),
    )
    .await;
    let unknown = rpc(&app, &token, "tools/call", json!({"name": "send_prompt"})).await;
    assert_eq!(unknown.json()["error"]["code"], -32602);
    let nameless = rpc(
        &app,
        &token,
        "tools/call",
        json!({"arguments": {"id": "SECRET-REQUEST-BODY"}}),
    )
    .await;
    assert_eq!(nameless.json()["error"]["code"], -32602);

    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains("SECRET-REQUEST-BODY"), "no bodies");
    let lines: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|line: &Value| line["action"] == "mcp_tool")
        .collect();
    assert_eq!(lines.len(), 3, "{text}");
    for line in &lines {
        assert_eq!(line["client"], client.as_str());
        assert_eq!(line["account"]["device"], device.id.as_str());
    }
    assert_eq!(lines[0]["tool"], "start_work");
    // The start was refused: nothing it names is known here.
    for field in ["host", "project", "pipeline"] {
        let shown = lines[0]["target"][field].as_str().unwrap();
        assert!(shown.starts_with("<unrecognized:"), "{field}: {shown}");
    }
    assert_eq!(
        lines[0]["target"]["key_fingerprint"]
            .as_str()
            .unwrap()
            .len(),
        12
    );
    assert!(!text.contains(&key), "the key itself is not kept");
    assert_eq!(lines[1]["tool"], "<unknown>");
    assert_eq!(lines[1]["status"], 404);
    assert!(lines[2]["tool"].is_null());
    assert_eq!(lines[2]["target"], json!({}));
    assert_eq!(lines[2]["status"], 400);
    // The client reference is the one the approval and issuance lines name.
    let issued = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["action"] == "mcp_token_issued")
        .unwrap();
    assert_eq!(issued["client"], client.as_str());
}

/// A fleet of `hosts` hosts with `agents` agents each, every fifth one
/// waiting on a reply, with long prompts and answers; a capture answers
/// with a long output.
async fn big_fleet(hosts: usize, agents: usize) -> crate::fleet::FleetRuntime {
    use crate::fleet::{FleetCommandResult, FleetOperation};
    let store = Arc::new(crate::fleet::FleetStore::new());
    let now = "2026-11-16T00:00:00Z";
    for h in 0..hosts {
        let panes: Vec<Value> = (0..agents)
            .map(|i| {
                json!({
                    "pane_id": format!("%{i}"), "session_id": "$1", "session": "work", "window_id": "@1",
                    "window_name": "w", "window_index": "0", "pane_index": "0", "tty": "/dev/ttys1",
                    "current_command": "node", "title": "t", "current_path": format!("/w/proj{}", i % 7),
                    "pane_pid": 42, "socket": "default"
                })
            })
            .collect();
        let list: Vec<Value> = (0..agents)
            .map(|i| {
                let waiting = i % 5 == 0;
                json!({
                    "kind": "claude_code", "agent_session_id": format!("s-{h}-{i}"), "pane": format!("%{i}"),
                    "tmux_socket": "default", "state": if waiting { "waiting_input" } else { "working" },
                    "cwd": format!("/Users/x/work/proj{}", i % 7),
                    "started_at": now, "last_activity_at": now, "state_entered_at": now,
                    "last_prompt": "please do a long thing ".repeat(40),
                    "last_response": "here is a long answer ".repeat(200),
                    "recap": "recap ".repeat(50),
                    "awaiting_reply": if waiting { json!({"question": "Proceed? ".repeat(30), "since": now}) } else { Value::Null },
                })
            })
            .collect();
        let host: crate::fleet::FleetHostSnapshot = serde_json::from_value(json!({
            "alias": format!("host{h}"), "local": h == 0, "ssh_target": "jiun@mini",
            "labels": {}, "annotations": {}, "mode": "control", "state": "online",
            "tend_version": "0.10.55",
            "remote": { "revision": 1, "observed_at": now, "sessions": [], "backends": [],
                "panes": panes, "agents": list }
        }))
        .unwrap();
        store.upsert_host(host).await;
    }
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(store);
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let result = match command.operation {
                FleetOperation::Capture { .. } => {
                    let text = (0..3000)
                        .map(|i| format!("output line {i} {}", "x".repeat(100)))
                        .collect::<Vec<_>>()
                        .join("\n");
                    Ok(FleetCommandResult::capture(Some(text)))
                }
                other => Err(format!("unexpected {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    runtime
}

/// A tool result's content, checked to be within the cap and the same as
/// text and as structured content.
fn content(result: &Value) -> Value {
    // The whole result as sent: both copies, the text one escaped.
    let wire = result.to_string().len();
    assert!(
        wire <= super::compact::MAX_RESULT_BYTES,
        "{wire} bytes on the wire"
    );
    let text = result["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(parsed, result["structuredContent"]);
    parsed
}

/// Every page of a list tool, following `next_cursor`: the items (by
/// `key`, flattening `page` groups) and the pages' count.
async fn walk(
    app: &Router,
    token: &str,
    name: &str,
    args: &Value,
    key: &str,
) -> (Vec<Value>, usize) {
    let mut items = Vec::new();
    let mut args = args.clone();
    for pages in 1..100 {
        let result = tool(app, token, name, args.clone()).await;
        assert_eq!(result["isError"], false, "{result}");
        let page = content(&result);
        let listed: Vec<Value> = if key == "page" {
            page["page"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|group| group["items"].as_array().unwrap().clone())
                .collect()
        } else {
            page[key].as_array().unwrap().clone()
        };
        assert!(!listed.is_empty() || page["total"] == 0, "{page}");
        items.extend(listed);
        if let Some(cursor) = page.get("next_cursor") {
            assert_eq!(page["truncated"], true);
            args["cursor"] = cursor.clone();
        } else {
            assert_eq!(page["truncated"], false);
            assert_eq!(page["total"], items.len(), "{page}");
            return (items, pages);
        }
    }
    panic!("{name} never ended");
}

fn ids(items: &[Value], key: &str) -> std::collections::BTreeSet<String> {
    let set: std::collections::BTreeSet<String> = items
        .iter()
        .map(|item| item[key].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(set.len(), items.len(), "every item once");
    set
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // one large fleet through every read tool
async fn every_tool_answers_a_large_fleet_compactly_and_in_pages() {
    use crate::review::{ActorKind, NewReview, ReviewActor, ReviewStore, ReviewTarget};
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let mut questions = Vec::new();
    for n in 0..30 {
        let asker: Participant = serde_json::from_value(json!({
            "agent_kind": "codex", "agent_session_id": format!("agent{n}"), "pane": format!("%{n}"),
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
            "state": "idle", "launch_purpose": "worker"
        }))
        .unwrap();
        let request = NewRequest {
            body: format!("Question {n}: which region?\n{}", "context ".repeat(300)),
            human_action: Some(HumanAction::Choice),
            ..NewRequest::default()
        };
        let created = mailbox
            .create(
                asker.clone(),
                Participant::console(asker.room.clone()),
                request,
            )
            .await
            .unwrap();
        questions.push(created.id);
    }
    let reviews = ReviewStore::in_memory();
    for n in 0..10 {
        reviews
            .create(NewReview {
                target: ReviewTarget::Session {
                    provider: None,
                    session_id: format!("s{n}"),
                },
                summary: format!("check the migration {n} {}", "detail ".repeat(100)),
                anchor: None,
                idempotency_key: None,
                requested_by: ReviewActor {
                    kind: ActorKind::Agent,
                    label: None,
                },
                decision: None,
            })
            .await
            .unwrap();
    }
    let state = state_with(true)
        .with_collaboration(Arc::clone(&mailbox))
        .with_reviews(reviews)
        .with_fleet(Some(big_fleet(2, 80).await));
    let app = router(state);
    let operate = connect(&app, "", "operate").await;
    let decide = connect(&app, "", "decide").await;

    // Home: counts, the groups, and one grouped page of short lines.
    let home = content(&tool(&app, &operate, "get_home", json!({})).await);
    assert_eq!(home["lane"], "your_turn");
    assert!(
        home["counts"]["your_turn"].as_u64().unwrap() >= 40,
        "{home}"
    );
    assert_eq!(home["truncated"], true);
    let first = &home["page"][0];
    let group = first["group"].as_str().unwrap().to_owned();
    assert!(group.contains(" · "), "{group}");
    let line = &first["items"][0];
    for key in ["id", "kind", "title", "host"] {
        assert!(line.get(key).is_some(), "{key}: {line}");
    }
    assert!(line["title"].as_str().unwrap().chars().count() <= 120);
    assert!(
        !home.to_string().contains("review_key"),
        "Looks Good keys are for finished units only"
    );
    let (items, pages) = walk(&app, &operate, "get_home", &json!({}), "page").await;
    assert!(pages > 1);
    assert_eq!(home["total"], items.len());
    ids(&items, "id");
    // Every question is there, with the generation to answer it at.
    for question in &questions {
        let line = items
            .iter()
            .find(|item| item["id"] == question.as_str())
            .unwrap();
        assert_eq!(line["kind"], "human_request");
        assert!(line["generation"].is_u64(), "{line}");
        assert!(line["title"].as_str().unwrap().starts_with("Question"));
    }
    // One group only.
    let (only, _) = walk(&app, &operate, "get_home", &json!({"group": group}), "page").await;
    assert!(!only.is_empty() && only.len() < items.len());
    let running = content(
        &tool(
            &app,
            &operate,
            "get_home",
            json!({"lane": "running", "limit": 100}),
        )
        .await,
    );
    assert!(running["total"].as_u64().unwrap() > 0, "{running}");
    // A deciding client has no running lane.
    let refused = tool(&app, &decide, "get_home", json!({"lane": "running"})).await;
    assert_eq!(refused["structuredContent"]["status"], 403, "{refused}");
    let (turn, _) = walk(&app, &decide, "get_home", &json!({"limit": 100}), "page").await;
    assert!(turn.len() >= 40);
    for bad in [
        json!({"cursor": "nope"}),
        json!({"limit": 0}),
        json!({"lane": "x"}),
    ] {
        let refused = tool(&app, &decide, "get_home", bad.clone()).await;
        assert_eq!(refused["structuredContent"]["status"], 400, "{bad}");
    }

    // Hosts: counts only, for every scope.
    for token in [&operate, &decide] {
        let hosts = content(&tool(&app, token, "list_hosts", json!({})).await);
        assert_eq!(hosts["hosts"].as_array().unwrap().len(), 2, "{hosts}");
        assert_eq!(hosts["hosts"][0]["agent_count"], 80);
        assert!(hosts.to_string().len() < 2048, "{hosts}");
    }
    // One host's agents, one line each, with operate.
    let (agents, pages) = walk(
        &app,
        &operate,
        "list_hosts",
        &json!({"host": "host1"}),
        "agents",
    )
    .await;
    assert_eq!(agents.len(), 80);
    assert!(pages > 1);
    let seen = ids(&agents, "session_id");
    assert!(seen.iter().all(|id| id.starts_with("s-1-")));
    let agent = &agents[0];
    assert_eq!(agent["project"], "proj0");
    assert!(
        agent["state"].is_string() && agent["age"].is_string(),
        "{agent}"
    );
    assert!(agent.get("last_prompt").is_none() && agent.get("cwd").is_none());
    let refused = tool(&app, &decide, "list_hosts", json!({"host": "host1"})).await;
    assert_eq!(refused["structuredContent"]["status"], 403);
    let missing = tool(&app, &operate, "list_hosts", json!({"host": "nope"})).await;
    assert_eq!(missing["structuredContent"]["status"], 404);

    // Decisions: one line each, in pages, and the full item by id.
    let three = content(&tool(&app, &decide, "list_decisions", json!({"limit": 3})).await);
    assert_eq!(three["items"].as_array().unwrap().len(), 3);
    assert!(three["next_cursor"].is_string());
    assert!(three.to_string().len() < 4096, "{three}");
    let (all, _) = walk(
        &app,
        &decide,
        "list_decisions",
        &json!({"limit": 100}),
        "items",
    )
    .await;
    assert!(all.len() >= 40, "{}", all.len());
    let full = content(&tool(&app, &decide, "get_decision", json!({"id": questions[0]})).await);
    assert!(
        full["item"]["body"].as_str().unwrap().len() > 2000,
        "get_decision keeps the detail"
    );

    // A capture is bounded too, keeping the recent end.
    let capture = tool(
        &app,
        &operate,
        "capture_agent",
        json!({"host": "host1", "session_id": "s-1-3"}),
    )
    .await;
    let capture = content(&capture);
    assert_eq!(capture["truncated"], true);
    let tail = format!("output line 2999 {}", "x".repeat(100));
    let text = capture["capture"].as_str().unwrap();
    assert!(text.starts_with('…') && text.ends_with(&tail));
}

#[tokio::test]
async fn more_decisions_than_a_host_lists_are_reported_as_incomplete() {
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    for n in 0..210 {
        let asker: Participant = serde_json::from_value(json!({
            "agent_kind": "codex", "agent_session_id": format!("agent{n}"), "pane": format!("%{n}"),
            "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
            "state": "idle", "launch_purpose": "worker"
        }))
        .unwrap();
        mailbox
            .create(
                asker.clone(),
                Participant::console(asker.room.clone()),
                NewRequest {
                    body: format!("Question {n}"),
                    human_action: Some(HumanAction::Choice),
                    ..NewRequest::default()
                },
            )
            .await
            .unwrap();
    }
    let app = router(state_with(true).with_collaboration(mailbox));
    let token = connect(&app, "read", "read").await;
    let first = content(&tool(&app, &token, "list_decisions", json!({"limit": 100})).await);
    assert_eq!(first["source_complete"], false, "{first}");
    assert!(first["source_note"].is_string());
    assert_eq!(first["hosts"][0]["more_than_listed"], true);
    let (items, _) = walk(
        &app,
        &token,
        "list_decisions",
        &json!({"limit": 100}),
        "items",
    )
    .await;
    assert_eq!(
        items.len(),
        200,
        "the pages end where the source's list ends"
    );
}

async fn token_request_basic(app: &Router, form: &[(&str, &str)], basic: &str) -> Reply {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    send(
        app,
        Request::post("/oauth/token")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::AUTHORIZATION, format!("Basic {basic}"))
            .body(Body::from(body))
            .unwrap(),
    )
    .await
}

/// Connect a client registered for refresh tokens: (access token, refresh
/// token, client id).
async fn connect_refreshable(app: &Router, grant: &str) -> (String, String, String) {
    let client_id = register_with(
        app,
        json!({"grant_types": ["authorization_code", "refresh_token"]}),
    )
    .await;
    let (code, _) = approved_code_for(app, &client_id, "", grant).await;
    let reply = token_request(
        app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let body = reply.json();
    assert_eq!(body["expires_in"], 3600, "{body}");
    let refresh = body["refresh_token"].as_str().unwrap().to_owned();
    assert!(refresh.starts_with("tdr_"));
    (
        body["access_token"].as_str().unwrap().to_owned(),
        refresh,
        client_id,
    )
}

async fn refresh(app: &Router, refresh_token: &str, client_id: &str) -> Reply {
    token_request(
        app,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
        ],
    )
    .await
}

#[tokio::test]
async fn secret_clients_get_a_secret_and_public_ones_none() {
    let app = router(state_with(true));
    for method in ["client_secret_post", "client_secret_basic", "none"] {
        let reply = post_json(
            &app,
            "/oauth/register",
            None,
            &json!({
                "client_name": "ChatGPT", "redirect_uris": [REDIRECT],
                "token_endpoint_auth_method": method,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
            }),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::CREATED,
            "{method}: {}",
            reply.text
        );
        let body = reply.json();
        assert_eq!(body["token_endpoint_auth_method"], method);
        assert_eq!(
            body["client_secret"].is_string(),
            method != "none",
            "{body}"
        );
        assert_eq!(
            body["grant_types"],
            json!(["authorization_code", "refresh_token"])
        );
    }
    // Without the refresh grant, none is echoed.
    let reply = post_json(
        &app,
        "/oauth/register",
        None,
        &json!({"redirect_uris": [REDIRECT]}),
    )
    .await;
    assert_eq!(reply.json()["grant_types"], json!(["authorization_code"]));
    assert_eq!(reply.json()["token_endpoint_auth_method"], "none");
    // The redirect URI rules still hold for a confidential client.
    let reply = post_json(
        &app,
        "/oauth/register",
        None,
        &json!({"redirect_uris": ["http://client.example/cb"],
                "token_endpoint_auth_method": "client_secret_post"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

/// Register a confidential client: (client id, client secret).
async fn register_confidential(app: &Router, method: &str) -> (String, String) {
    let reply = post_json(
        app,
        "/oauth/register",
        None,
        &json!({
            "client_name": "ChatGPT", "redirect_uris": [REDIRECT],
            "token_endpoint_auth_method": method,
            "grant_types": ["authorization_code", "refresh_token"],
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text);
    let body = reply.json();
    (
        body["client_id"].as_str().unwrap().to_owned(),
        body["client_secret"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn a_confidential_client_must_present_its_secret() {
    let app = router(state_with(true));
    let (client_id, secret) = register_confidential(&app, "client_secret_post").await;
    let (code, _) = approved_code_for(&app, &client_id, "", "decide").await;
    let exchange = |extra: Vec<(&'static str, String)>| {
        let mut form = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", code.clone()),
            ("client_id", client_id.clone()),
            ("redirect_uri", REDIRECT.to_owned()),
            ("code_verifier", VERIFIER.to_owned()),
        ];
        form.extend(extra);
        form
    };
    // No secret, a wrong one, another client's: 401, the code untouched.
    // Another registration with the very same metadata is another client,
    // with its own id and secret.
    let (other_id, other_secret) = register_confidential(&app, "client_secret_post").await;
    assert_ne!(other_id, client_id);
    assert_ne!(other_secret, secret);
    for extra in [
        vec![],
        vec![("client_secret", "tms_wrong".to_owned())],
        vec![("client_secret", other_secret)],
    ] {
        let form = exchange(extra);
        let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let reply = token_request(&app, &pairs).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text);
        assert_eq!(reply.json()["error"], "invalid_client");
    }
    let form = exchange(vec![("client_secret", secret.clone())]);
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let reply = token_request(&app, &pairs).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let refresh_token = reply.json()["refresh_token"].as_str().unwrap().to_owned();
    // A refresh needs the secret too.
    let reply = refresh(&app, &refresh_token, &client_id).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = token_request(
        &app,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            ("client_id", &client_id),
            ("client_secret", &secret),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
}

#[tokio::test]
async fn a_client_without_the_refresh_grant_gets_no_refresh_token() {
    let state = state_with(true);
    let app = router(state.clone());
    let (code, client_id) = approved_code(&app, "", "decide").await;
    let reply = token_request(
        &app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let body = reply.json();
    assert!(body.get("refresh_token").is_none(), "{body}");
    assert!(body["expires_in"].as_i64().unwrap() > 3600);
    // Nor can it refresh with anything.
    let reply = refresh(&app, "tdr_whatever", &client_id).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn basic_client_authentication_is_accepted_and_must_agree() {
    let app = router(state_with(true));
    let (client_id, secret) = register_confidential(&app, "client_secret_basic").await;
    let (code, _) = approved_code_for(&app, &client_id, "", "decide").await;
    let encoded = |user: &str, password: &str| {
        let enc = |v: &str| url::form_urlencoded::byte_serialize(v.as_bytes()).collect::<String>();
        base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", enc(user), enc(password)))
    };
    // A Basic user that disagrees with the form: refused before the code
    // is touched.
    let reply = token_request_basic(
        &app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ],
        &encoded("tmc_someone.else", &secret),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"], "invalid_request");
    // The wrong password.
    let reply = token_request_basic(
        &app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ],
        &encoded(&client_id, "tms_wrong"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = token_request_basic(
        &app,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ],
        &encoded(&client_id, &secret),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    assert!(reply.json()["access_token"]
        .as_str()
        .unwrap()
        .starts_with("tdv_"));
}

#[tokio::test]
async fn a_refresh_rotates_both_tokens_and_keeps_the_device() {
    let state = state_with(true);
    let app = router(state.clone());
    let (access, first, client_id) = connect_refreshable(&app, "decide").await;
    assert_eq!(
        rpc(&app, &access, "ping", json!({})).await.status,
        StatusCode::OK
    );
    let id = state.devices.list()[0].id.clone();

    let reply = refresh(&app, &first, &client_id).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let body = reply.json();
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(body["scope"], "decide");
    assert_eq!(body["expires_in"], 3600);
    let access2 = body["access_token"].as_str().unwrap().to_owned();
    let second = body["refresh_token"].as_str().unwrap().to_owned();
    assert_ne!(access2, access);
    assert_ne!(second, first);
    // The same device: nothing new in Access.
    let listed = state.devices.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    // The old device token stopped working; the new one works.
    assert_eq!(
        rpc(&app, &access, "ping", json!({})).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        rpc(&app, &access2, "ping", json!({})).await.status,
        StatusCode::OK
    );

    // The replaced refresh token, right away (a lost answer's retry): only
    // refused.
    let reply = refresh(&app, &first, &client_id).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert_eq!(
        rpc(&app, &access2, "ping", json!({})).await.status,
        StatusCode::OK
    );

    // Another client's id never refreshes it, and does not use it up.
    let other = register(&app).await;
    let reply = refresh(&app, &second, &other).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
    let reply = refresh(&app, &second, "").await;
    assert_eq!(reply.json()["error"], "invalid_request");

    // The device token expires; the refresh token outlives it.
    state.devices.age_tokens(&id, 3600);
    assert_eq!(
        rpc(&app, &access2, "ping", json!({})).await.status,
        StatusCode::UNAUTHORIZED
    );
    let reply = refresh(&app, &second, &client_id).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let access3 = reply.json()["access_token"].as_str().unwrap().to_owned();
    assert_eq!(
        rpc(&app, &access3, "ping", json!({})).await.status,
        StatusCode::OK
    );

    // A token retired two rotations ago, later: a leak. Presented by
    // another client it is only refused; by its own, the device (the whole
    // token family) is revoked.
    state.devices.age_tokens(&id, 120);
    let reply = refresh(&app, &first, &other).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert_eq!(state.devices.list().len(), 1);
    let reply = refresh(&app, &first, &client_id).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert!(state.devices.list().is_empty());
    assert_eq!(
        rpc(&app, &access3, "ping", json!({})).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_refresh_never_widens_and_dies_with_its_device() {
    let state = state_with(true);
    let app = router(state.clone());
    let (_, first, client_id) = connect_refreshable(&app, "operate").await;
    let id = state.devices.list()[0].id.clone();
    // Limit narrows it; a refresh asking for operate still gets decide.
    let limited = post_json(
        &app,
        &format!("/api/devices/{id}/limit"),
        Some(TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(limited.status, StatusCode::OK);
    let reply = token_request(
        &app,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &first),
            ("client_id", &client_id),
            ("scope", "read decide operate"),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    assert_eq!(reply.json()["scope"], "decide");
    let access = reply.json()["access_token"].as_str().unwrap().to_owned();
    assert!(!tool_names(&app, &access)
        .await
        .contains(&"start_work".to_owned()));
    let second = reply.json()["refresh_token"].as_str().unwrap().to_owned();
    // Removed in Access: its refresh token is void.
    let removed = post_json(
        &app,
        &format!("/api/devices/{id}/remove"),
        Some(TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(removed.status, StatusCode::OK, "{}", removed.text);
    let reply = refresh(&app, &second, &client_id).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn refresh_tokens_survive_a_restart_hashed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let (first, client_id) = {
        let mut state = state_with(true);
        state.devices = crate::dashboard::devices::Devices::open(Some(path.clone()))
            .await
            .unwrap();
        let app = router(state);
        let (_, first, client_id) = connect_refreshable(&app, "decide").await;
        (first, client_id)
    };
    let raw = std::fs::read(&path).unwrap();
    assert!(!raw
        .windows(first.len())
        .any(|window| window == first.as_bytes()));
    let mut state = state_with(true);
    state.devices = crate::dashboard::devices::Devices::open(Some(path.clone()))
        .await
        .unwrap();
    let devices = state.devices.clone();
    let app = router(state);
    let reply = refresh(&app, &first, &client_id).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let access = reply.json()["access_token"].as_str().unwrap().to_owned();
    assert_eq!(
        rpc(&app, &access, "ping", json!({})).await.status,
        StatusCode::OK
    );
    drop(app);
    drop(devices);
    // The store is fenced: a tendd without refresh tokens refuses it.
    let version: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 4);
    // After another restart the retired token is still known: its replay
    // revokes the device.
    let mut state = state_with(true);
    state.devices = crate::dashboard::devices::Devices::open(Some(path))
        .await
        .unwrap();
    let id = state.devices.list()[0].id.clone();
    state.devices.age_tokens(&id, 120);
    let devices = state.devices.clone();
    let app = router(state);
    let reply = refresh(&app, &first, &client_id).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert!(devices.list().is_empty());
    assert_eq!(
        rpc(&app, &access, "ping", json!({})).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn initialize_names_the_app_icon_and_the_origin_serves_one() {
    let app = router(state_with(true));
    let token = connect(&app, "decide", "decide").await;
    let reply = rpc(
        &app,
        &token,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
    )
    .await;
    let info = &reply.json()["result"]["serverInfo"];
    assert_eq!(info["name"], "tend");
    let icons = info["icons"].as_array().unwrap();
    assert!(!icons.is_empty());
    for icon in icons {
        let src = icon["src"].as_str().unwrap();
        let path = src.strip_prefix(ORIGIN).expect("served from the origin");
        let fetched = get(&app, path).await;
        assert_eq!(fetched.status, StatusCode::OK, "{src}");
        assert_eq!(
            fetched.headers[header::CONTENT_TYPE],
            icon["mimeType"].as_str().unwrap()
        );
    }
    let favicon = get(&app, "/favicon.ico").await;
    assert_eq!(favicon.status, StatusCode::OK);
    assert_eq!(favicon.headers[header::CONTENT_TYPE], "image/png");
}

/// Every table's row count in a device store.
fn row_counts(path: &std::path::Path) -> Vec<(String, i64)> {
    let connection = rusqlite::Connection::open(path).unwrap();
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables
        .into_iter()
        .map(|table| {
            let count = connection
                .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
                    row.get(0)
                })
                .unwrap();
            (table, count)
        })
        .collect()
}

#[tokio::test]
async fn frequent_refreshes_keep_constant_state_and_still_catch_any_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("devices.sqlite3");
    let mut state = state_with(true);
    state.devices = crate::dashboard::devices::Devices::open(Some(path.clone()))
        .await
        .unwrap();
    let devices = state.devices.clone();
    let app = router(state);
    let (_, first, client_id) = connect_refreshable(&app, "decide").await;
    let before = row_counts(&path);
    let mut current = first.clone();
    let mut issued = vec![first.clone()];
    for _ in 0..40 {
        let reply = refresh(&app, &current, &client_id).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        current = reply.json()["refresh_token"].as_str().unwrap().to_owned();
        issued.push(current.clone());
    }
    // Nothing grows with the number of rotations.
    assert_eq!(row_counts(&path), before);
    let id = devices.list()[0].id.clone();
    devices.age_tokens(&id, 120);
    // A modified credential (the current token, its generation rewound) is
    // not a replay: refused, and the device and its tokens keep working.
    let (rest, tag) = current.rsplit_once('.').unwrap();
    let (family_and_generation, secret) = rest.rsplit_once('.').unwrap();
    let (family, _) = family_and_generation.rsplit_once('.').unwrap();
    let forged = format!("{family}.7.{secret}.{tag}");
    let reply = refresh(&app, &forged, &client_id).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert_eq!(devices.list().len(), 1);
    let reply = refresh(&app, &current, &client_id).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    current = reply.json()["refresh_token"].as_str().unwrap().to_owned();
    devices.age_tokens(&id, 120);
    // Any genuinely issued earlier token of the family is still caught.
    let reply = refresh(&app, &issued[7], &client_id).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert!(devices.list().is_empty());
    let reply = refresh(&app, &current, &client_id).await;
    assert_eq!(reply.json()["error"], "invalid_grant");
}

// ---- client ID metadata documents (CIMD) ------------------------------------

const CHATGPT_ID: &str = "https://chatgpt.com/oauth/client.json";
const CHATGPT_JWKS: &str = "https://chatgpt.com/oauth/jwks.json";
const CHATGPT_REDIRECT: &str = "https://chatgpt.com/connector_platform_oauth_redirect";

/// `ChatGPT`'s live document, as it publishes it (`jwt-bearer` grant and
/// all), pointing at `jwks`.
fn chatgpt_document(method: &str) -> Value {
    json!({
        "client_id": CHATGPT_ID,
        "client_uri": "https://chatgpt.com/",
        "redirect_uris": [CHATGPT_REDIRECT],
        "token_endpoint_auth_method": method,
        "token_endpoint_auth_methods_supported": ["none", "private_key_jwt"],
        "grant_types": ["authorization_code", "refresh_token", "urn:ietf:params:oauth:grant-type:jwt-bearer"],
        "response_types": ["code"],
        "client_name": "ChatGPT",
        "token_endpoint_auth_signing_alg": "RS256",
        "jwks_uri": CHATGPT_JWKS,
    })
}

fn jwt_key() -> p256::ecdsa::SigningKey {
    p256::ecdsa::SigningKey::from_slice(&[0x24; 32]).unwrap()
}

fn jwks() -> Value {
    let point = jwt_key().verifying_key().to_sec1_point(false);
    let bytes = point.as_bytes();
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    json!({"keys": [
        {"kty": "oct", "k": b64(b"not-a-signing-key"), "kid": "hmac"},
        {"kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
         "x": b64(&bytes[1..33]), "y": b64(&bytes[33..65])},
    ]})
}

fn assertion(claims: &Value) -> String {
    use p256::ecdsa::{signature::Signer, Signature};
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let header = json!({"alg": "ES256", "typ": "JWT", "kid": "k1"});
    let input = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    let signature: Signature = jwt_key().sign(input.as_bytes());
    format!("{input}.{}", b64(&signature.to_bytes()))
}

fn claims(jti: &str) -> Value {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    json!({
        "iss": CHATGPT_ID, "sub": CHATGPT_ID, "aud": format!("{ORIGIN}/oauth/token"),
        "iat": now, "exp": now + 300, "jti": jti,
    })
}

fn cimd_app(method: &str) -> Router {
    let state = state_with(true);
    state
        .remote_mcp
        .cimd
        .fixture(CHATGPT_ID, &chatgpt_document(method));
    state.remote_mcp.cimd.fixture(CHATGPT_JWKS, &jwks());
    router(state)
}

fn cimd_authorize_uri(client_id: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", CHATGPT_REDIRECT),
            ("code_challenge", &challenge(VERIFIER)),
            ("code_challenge_method", "S256"),
            ("state", "xyz"),
            ("resource", &format!("{ORIGIN}/mcp")),
        ])
        .finish();
    format!("/oauth/authorize?{query}")
}

/// Authorize `ChatGPT` by its document, approve it, and return its code.
async fn cimd_code(app: &Router) -> String {
    let page = get(app, &cimd_authorize_uri(CHATGPT_ID)).await;
    let (wait, user_code) = waiting(&page);
    // The document's host, prominently, and that it was checked.
    assert!(
        page.text.contains(r#"<p class="host">chatgpt.com</p>"#),
        "{}",
        page.text
    );
    assert!(page.text.contains("checked against the document"));
    let looked = post_json(
        app,
        "/api/devices/lookup",
        Some(TOKEN),
        &json!({"user_code": user_code}),
    )
    .await;
    assert_eq!(looked.json()["request"]["name"], "ChatGPT · chatgpt.com");
    let approved = post_json(
        app,
        "/api/devices/approve",
        Some(TOKEN),
        &json!({"user_code": user_code, "scope": "decide"}),
    )
    .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text);
    let back = get(app, &wait).await;
    assert_eq!(back.status, StatusCode::SEE_OTHER, "{}", back.text);
    let location = back.location();
    assert!(location.as_str().starts_with(CHATGPT_REDIRECT));
    let pairs: std::collections::HashMap<_, _> = location.query_pairs().into_owned().collect();
    assert_eq!(pairs["iss"], ORIGIN);
    pairs["code"].clone()
}

fn code_form<'a>(code: &'a str, extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", CHATGPT_REDIRECT),
        ("code_verifier", VERIFIER),
    ];
    form.extend_from_slice(extra);
    form
}

#[tokio::test]
async fn a_public_document_client_connects_with_pkce_alone() {
    let app = cimd_app("none");
    let code = cimd_code(&app).await;
    let reply = token_request(&app, &code_form(&code, &[("client_id", CHATGPT_ID)])).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let token = reply.json()["access_token"].as_str().unwrap().to_owned();
    let refresh_token = reply.json()["refresh_token"].as_str().unwrap().to_owned();
    assert_eq!(
        rpc(&app, &token, "ping", json!({})).await.status,
        StatusCode::OK
    );
    // Its grant list asked for refresh tokens: they rotate as for any client.
    let again = refresh(&app, &refresh_token, CHATGPT_ID).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text);
}

#[tokio::test]
async fn a_document_that_drops_the_refresh_grant_stops_refreshing() {
    let state = state_with(true);
    state
        .remote_mcp
        .cimd
        .fixture(CHATGPT_ID, &chatgpt_document("none"));
    let remote = state.remote_mcp.clone();
    let app = router(state);
    let code = cimd_code(&app).await;
    let reply = token_request(&app, &code_form(&code, &[("client_id", CHATGPT_ID)])).await;
    let refresh_token = reply.json()["refresh_token"].as_str().unwrap().to_owned();
    let mut no_refresh = chatgpt_document("none");
    no_refresh["grant_types"] = json!(["authorization_code"]);
    remote.cimd.fixture(CHATGPT_ID, &no_refresh);
    let reply = refresh(&app, &refresh_token, CHATGPT_ID).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
    assert_eq!(reply.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn a_signing_clients_grant_never_works_without_its_key() {
    let state = state_with(true);
    let cimd = &state.remote_mcp.cimd;
    cimd.fixture(CHATGPT_ID, &chatgpt_document("private_key_jwt"));
    cimd.fixture(CHATGPT_JWKS, &jwks());
    let remote = state.remote_mcp.clone();
    let app = router(state);
    let code = cimd_code(&app).await;
    let jwt_type = ("client_assertion_type", super::cimd::ASSERTION_TYPE);
    let signed = assertion(&claims("d-1"));
    let reply = token_request(
        &app,
        &code_form(&code, &[jwt_type, ("client_assertion", &signed)]),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let refresh_token = reply.json()["refresh_token"].as_str().unwrap().to_owned();
    // The document now says `none` (or someone serves one that does): the
    // refresh token, bound to a signing client, is not redeemable unsigned.
    remote.cimd.fixture(CHATGPT_ID, &chatgpt_document("none"));
    let reply = refresh(&app, &refresh_token, CHATGPT_ID).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
    assert_eq!(reply.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn a_private_key_jwt_client_must_sign_a_fresh_assertion() {
    let app = cimd_app("private_key_jwt");
    let code = cimd_code(&app).await;
    let jwt_type = ("client_assertion_type", super::cimd::ASSERTION_TYPE);
    // No assertion: refused, and the code is still good.
    let reply = token_request(&app, &code_form(&code, &[("client_id", CHATGPT_ID)])).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text);
    assert_eq!(reply.json()["error"], "invalid_client");
    // Wrong audience, wrong issuer, expired, or signed by another key.
    let mut wrong_aud = claims("a1");
    wrong_aud["aud"] = json!("https://elsewhere.example/token");
    let mut wrong_iss = claims("a2");
    wrong_iss["iss"] = json!("https://claude.ai/oauth/client.json");
    let mut expired = claims("a3");
    expired["exp"] = json!(1_000_000);
    let forged = {
        let good = assertion(&claims("a4"));
        let (input, _) = good.rsplit_once('.').unwrap();
        format!(
            "{input}.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 64])
        )
    };
    for bad in [
        assertion(&wrong_aud),
        assertion(&wrong_iss),
        assertion(&expired),
        forged,
    ] {
        let form = code_form(&code, &[jwt_type, ("client_assertion", &bad)]);
        let reply = token_request(&app, &form).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text);
    }
    // A good assertion (client_id only inside it, issuer as audience).
    let mut good = claims("ok-1");
    good["aud"] = json!([ORIGIN]);
    let good = assertion(&good);
    let reply = token_request(
        &app,
        &code_form(&code, &[jwt_type, ("client_assertion", &good)]),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let refresh_token = reply.json()["refresh_token"].as_str().unwrap().to_owned();
    // The same assertion again is a replay, even for a refresh.
    let reused = token_request(
        &app,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            jwt_type,
            ("client_assertion", &good),
        ],
    )
    .await;
    assert_eq!(reused.status, StatusCode::UNAUTHORIZED, "{}", reused.text);
    let fresh = assertion(&claims("ok-2"));
    let reply = token_request(
        &app,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            ("client_id", CHATGPT_ID),
            jwt_type,
            ("client_assertion", &fresh),
        ],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
}

#[tokio::test]
async fn documents_off_the_allowlist_or_not_naming_themselves_are_refused() {
    let state = state_with(true);
    let mut other = chatgpt_document("none");
    other["client_id"] = json!("https://chatgpt.com/oauth/someone-else.json");
    state
        .remote_mcp
        .cimd
        .fixture("https://chatgpt.com/oauth/liar.json", &other);
    let app = router(state);
    for client_id in [
        "https://evil.example/client.json",
        "https://chatgpt.com/oauth/liar.json",
        "https://127.0.0.1/client.json",
    ] {
        let reply = get(&app, &cimd_authorize_uri(client_id)).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{client_id}");
        assert!(reply.headers.get(header::LOCATION).is_none());
    }
    // A redirect the document does not list never leaves the page.
    let app = cimd_app("none");
    let uri = cimd_authorize_uri(CHATGPT_ID).replace(
        &url::form_urlencoded::byte_serialize(CHATGPT_REDIRECT.as_bytes()).collect::<String>(),
        &url::form_urlencoded::byte_serialize(REDIRECT.as_bytes()).collect::<String>(),
    );
    let reply = get(&app, &uri).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    // DCR still works next to it.
    let _ = connect(&app, "decide", "decide").await;
}

// ---- MCP 2026-07-28: stateless, no initialize --------------------------------

async fn modern(
    app: &Router,
    token: &str,
    method: &str,
    params: Value,
    headers: &[(&str, &str)],
) -> Reply {
    let mut params = params;
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "openai-mcp", "version": "1.0.0"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let mut request = Request::post("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", method);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = json!({"jsonrpc": "2.0", "id": "r1", "method": method, "params": params});
    send(app, request.body(Body::from(body.to_string())).unwrap()).await
}

#[tokio::test]
async fn a_modern_client_discovers_and_calls_without_initialize() {
    let app = router(state_with(true));
    let token = connect(&app, "decide", "decide").await;
    let reply = modern(&app, &token, "server/discover", json!({}), &[]).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let result = &reply.json()["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"][0], "2026-07-28");
    assert!(result["supportedVersions"]
        .as_array()
        .unwrap()
        .contains(&json!("2025-06-18")));
    assert!(result["capabilities"]["tools"].is_object());
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "tend"
    );
    assert!(result["instructions"].as_str().is_some());
    let reply = modern(&app, &token, "tools/list", json!({}), &[]).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    assert_eq!(reply.json()["result"]["resultType"], "complete");
    assert!(!reply.json()["result"]["tools"]
        .as_array()
        .unwrap()
        .is_empty());
    let reply = modern(
        &app,
        &token,
        "tools/call",
        json!({"name": "list_decisions", "arguments": {}}),
        &[("mcp-name", "list_decisions")],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    assert_eq!(reply.json()["result"]["resultType"], "complete");
    assert!(reply.json()["result"]["content"].is_array());
    // Base64 sentinel names decode before comparing.
    let encoded = format!(
        "=?base64?{}?=",
        base64::engine::general_purpose::STANDARD.encode("list_decisions")
    );
    let reply = modern(
        &app,
        &token,
        "tools/call",
        json!({"name": "list_decisions", "arguments": {}}),
        &[("mcp-name", &encoded)],
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    // An unknown method is a modern 404 with a JSON-RPC body.
    let reply = modern(&app, &token, "nope/never", json!({}), &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["error"]["code"], -32601);
    // A legacy client still initializes, and is answered without resultType.
    let reply = rpc(
        &app,
        &token,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    )
    .await;
    assert_eq!(reply.json()["result"]["protocolVersion"], "2025-06-18");
    assert!(reply.json()["result"].get("resultType").is_none());
}

#[tokio::test]
async fn modern_headers_must_agree_with_the_body() {
    let app = router(state_with(true));
    let token = connect(&app, "decide", "decide").await;
    let reply = modern(
        &app,
        &token,
        "tools/call",
        json!({"name": "list_decisions", "arguments": {}}),
        &[("mcp-name", "get_home")],
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"]["code"], -32020);
    // The body's version disagrees with the header's.
    let body = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {
        "_meta": {"io.modelcontextprotocol/protocolVersion": "2099-01-01"}}});
    let reply = send(
        &app,
        Request::post("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"]["code"], -32022);
    assert_eq!(reply.json()["error"]["data"]["requested"], "2099-01-01");
    // An unknown header version names what is supported.
    let reply = send(
        &app,
        Request::post("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("mcp-protocol-version", "2099-01-01")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"]["data"]["supported"][0], "2026-07-28");
    // Unauthenticated, a modern request gets the OAuth challenge.
    let reply = send(
        &app,
        Request::post("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header("mcp-protocol-version", "2026-07-28")
            .body(Body::from(
                json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover"}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

/// One online control host `mini` whose `tend work options` names two
/// pipelines and a registered folder, an agent working in `/w/tend`, and
/// a launcher that records what it was asked to start.
async fn work_start_app() -> (
    Router,
    Arc<std::sync::Mutex<Vec<crate::work_control::WorkUpRequest>>>,
) {
    let now = "2026-11-16T00:00:00Z";
    work_start_app_with(
        json!([{
            "kind": "claude_code", "agent_session_id": "s1", "pane": "%3", "cwd": "/w/tend",
            "state": "idle", "started_at": now, "last_activity_at": now, "state_entered_at": now
        }]),
        false,
    )
    .await
}

/// A work-start dashboard whose one remote host `mini` runs `agents`;
/// `followups` turns on `allow_session_followup` (and the host can address
/// one session).
async fn work_start_app_with(
    agents: Value,
    followups: bool,
) -> (
    Router,
    Arc<std::sync::Mutex<Vec<crate::work_control::WorkUpRequest>>>,
) {
    let capabilities = [
        crate::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY,
        crate::fleet::FLEET_AGENT_PUBLIC_VIEW_CAPABILITY,
    ];
    work_start_app_on(&capabilities, agents, followups).await
}

/// [`work_start_app_with`], the host advertising exactly `capabilities`.
async fn work_start_app_on(
    capabilities: &[&str],
    agents: Value,
    followups: bool,
) -> (
    Router,
    Arc<std::sync::Mutex<Vec<crate::work_control::WorkUpRequest>>>,
) {
    use crate::fleet::{FleetCommandResult, FleetOperation};
    let store = Arc::new(crate::fleet::FleetStore::new());
    let now = "2026-11-16T00:00:00Z";
    let host: crate::fleet::FleetHostSnapshot = serde_json::from_value(json!({
        "alias": "mini", "local": false, "ssh_target": "jiun@mini", "labels": {}, "annotations": {},
        "mode": "control", "state": "online",
        "capabilities": capabilities,
        "remote": {
            "revision": 1, "observed_at": now, "sessions": [], "backends": [], "panes": [],
            "agents": agents,
        }
    }))
    .unwrap();
    store.upsert_host(host).await;
    let (runtime, mut commands) = crate::fleet::FleetRuntime::new(store);
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            let result = match command.operation {
                FleetOperation::WorkCommand { .. } => {
                    let mut result = FleetCommandResult::accepted("options");
                    result.command_exit_code = Some(0);
                    result.command_stdout = Some(
                        json!({
                            "config_path": "/home/x/.config/tend/config.toml",
                            "pipelines": [
                                {"name": "solo", "description": "one implementer\nand more", "agents": [{"prompt": "secret prompt"}]},
                                {"name": "pair-review", "agents": []},
                                {"name": "리뷰 \"two\" \\ é", "agents": []}
                            ],
                            "routes": [],
                            "work_projects": [
                                "/w/approved", "/w/프로젝트 \"q\"",
                                "/r/kestrel-xreq_0123456789abcdef_8_x",
                            ],
                        })
                        .to_string(),
                    );
                    Ok(result)
                }
                other => Err(format!("unexpected {other:?}")),
            };
            let _ = command.reply.send(result);
        }
    });
    let launched: Arc<std::sync::Mutex<Vec<crate::work_control::WorkUpRequest>>> = Arc::default();
    let seen = launched.clone();
    let runner: crate::dashboard::devices::WorkUpRunner = Arc::new(move |request| {
        seen.lock().unwrap().push(request);
        Box::pin(async { Ok(json!({"work": "x"})) })
    });
    let mut config = DashboardConfig::loopback_default();
    config.token = Some(TOKEN.into());
    config.remote_mcp_origin = Some(ORIGIN.to_owned());
    config.allow_work_start = true;
    config.allow_session_followup = followups;
    let state = AppState::new(
        crate::Store::shared(),
        Arc::new(config),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
            60,
        ))),
        crate::session::PtySessionBackend::shared(),
    )
    .with_fleet(Some(runtime))
    .with_work_up(runner);
    (router(state), launched)
}

#[tokio::test]
async fn a_model_discovers_the_pipelines_and_folders_start_work_accepts() {
    let (app, launched) = work_start_app().await;
    let operate = connect(&app, "", "operate").await;
    // The descriptions point from start_work to list_work_options.
    let reply = rpc(&app, &operate, "tools/list", json!({})).await;
    let tools = reply.json()["result"]["tools"].clone();
    let described = |name: &str| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()["description"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(described("start_work").contains("list_work_options"));

    let options =
        content(&tool(&app, &operate, "list_work_options", json!({"host": "mini"})).await);
    let odd_name = "리뷰 \"two\" \\ é";
    let odd_folder = "/w/프로젝트 \"q\"";
    assert_eq!(
        options,
        json!({
            "host": "mini", "allow_work_start": true,
            "pipelines": [{"name": "solo", "description": "one implementer"}, {"name": "pair-review"}, {"name": odd_name}],
            "projects": ["/w/approved", odd_folder, "/w/tend"],
            "projects_total": 3, "projects_truncated": false,
            "total": 3, "truncated": false,
        })
    );
    let text = options.to_string();
    assert!(!text.contains("config_path") && !text.contains("secret prompt"));

    // A guessed pipeline is refused with the valid values to retry with.
    let wrong = tool(
        &app,
        &operate,
        "start_work",
        json!({"idempotency_key": uuid::Uuid::new_v4().to_string(), "host": "mini",
               "project": "/w/tend", "pipeline": "claude_code", "request": "fix the login"}),
    )
    .await;
    assert_eq!(wrong["isError"], true, "{wrong}");
    let refusal = content(&wrong);
    assert_eq!(refusal["status"], 400);
    assert_eq!(
        refusal["error"],
        "pipeline must be one of the host's pipelines"
    );
    assert_eq!(
        refusal["valid_pipelines"],
        json!(["solo", "pair-review", odd_name])
    );
    assert_eq!(
        refusal["valid_projects"],
        json!(["/w/approved", odd_folder, "/w/tend"])
    );
    // So is a folder no agent uses.
    let wrong = tool(
        &app,
        &operate,
        "start_work",
        json!({"idempotency_key": uuid::Uuid::new_v4().to_string(), "host": "mini",
               "project": "/Users/june/elsewhere", "pipeline": "solo", "request": "fix the login"}),
    )
    .await;
    let refusal = content(&wrong);
    assert_eq!(
        refusal["error"],
        "project must be one of the folders listed for this host"
    );
    assert_eq!(
        refusal["valid_pipelines"],
        json!(["solo", "pair-review", odd_name])
    );
    assert!(launched.lock().unwrap().is_empty(), "nothing started");

    // Retrying with listed values starts the work.
    let pipeline = options["pipelines"][2]["name"].as_str().unwrap();
    let project = options["projects"][1].as_str().unwrap();
    let started = tool(
        &app,
        &operate,
        "start_work",
        json!({"idempotency_key": uuid::Uuid::new_v4().to_string(), "host": "mini",
               "project": project, "pipeline": pipeline, "request": "fix the login"}),
    )
    .await;
    assert_eq!(started["isError"], false, "{started}");
    assert_eq!(content(&started)["state"], "started");
    let sent = launched.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].pipeline.as_deref(), Some(odd_name));
    assert_eq!(
        sent[0].cwd.as_deref(),
        Some(std::path::Path::new(odd_folder))
    );
}

fn agent_in(session: &str, pane: &str, cwd: &str, at: &str) -> Value {
    json!({
        "kind": "claude_code", "agent_session_id": session, "pane": pane, "cwd": cwd,
        "state": "idle", "started_at": at, "last_activity_at": at, "state_entered_at": at
    })
}

fn start_args(project: &str) -> Value {
    json!({"idempotency_key": uuid::Uuid::new_v4().to_string(), "host": "mini",
           "project": project, "pipeline": "solo", "request": "fix the login"})
}

/// The phone case: the project's folder was the 13th
/// or later one its agents use, so `start_work` refused it ("must be one of
/// the folders listed") and the model started the work in the home folder,
/// which was listed. Now every such folder can be found and is accepted,
/// a refused one names the folders like it, and the home folder needs the
/// person's explicit choice.
#[tokio::test]
#[allow(clippy::too_many_lines)] // the whole 12/21 sequence, step by step
async fn a_folder_past_the_first_twelve_is_found_and_never_rerouted_home() {
    let mut agents = vec![agent_in("home", "%1", "/Users/sam", "2026-12-21T11:00:00Z")];
    for n in 0..13 {
        agents.push(agent_in(
            &format!("p{n}"),
            &format!("%{}", n + 10),
            &format!("/Users/sam/workspace/p{n:02}"),
            &format!("2026-12-21T10:{:02}:00Z", 50 - n),
        ));
    }
    // The oldest activity: cut from the first page.
    agents.push(agent_in(
        "kestrel",
        "%40",
        "/Users/sam/workspace/kestrel",
        "2026-12-20T00:00:00Z",
    ));
    let (app, launched) = work_start_app_with(json!(agents), false).await;
    let operate = connect(&app, "", "operate").await;

    let options =
        content(&tool(&app, &operate, "list_work_options", json!({"host": "mini"})).await);
    let listed = options["projects"].as_array().unwrap();
    assert_eq!(listed.len(), 12, "{options}");
    assert!(!listed.contains(&json!("/Users/sam/workspace/kestrel")));
    assert_eq!(options["projects_truncated"], true, "{options}");
    assert_eq!(options["projects_total"], 2 + 1 + 13 + 1, "{options}");

    // A search finds it among all of them.
    let found = content(
        &tool(
            &app,
            &operate,
            "list_work_options",
            json!({"host": "mini", "query": "KESTREL"}),
        )
        .await,
    );
    assert_eq!(
        found["projects"],
        json!(["/Users/sam/workspace/kestrel"]),
        "{found}"
    );
    assert_eq!(found["projects_matched"], 1);
    assert_eq!(found["projects_truncated"], false);
    for query in [json!("kong\u{7}bu"), json!("k".repeat(201))] {
        let bad = tool(
            &app,
            &operate,
            "list_work_options",
            json!({"host": "mini", "query": query}),
        )
        .await;
        assert_eq!(content(&bad)["status"], 400, "{bad}");
    }

    // A near miss is refused with the folders named like it, and the home
    // folder is refused without the person's choice: nothing starts.
    let near = content(
        &tool(
            &app,
            &operate,
            "start_work",
            start_args("/Users/sam/kestrel"),
        )
        .await,
    );
    assert_eq!(
        near["error"],
        "project must be one of the folders listed for this host"
    );
    assert_eq!(
        near["similar_projects"],
        json!(["/Users/sam/workspace/kestrel"]),
        "{near}"
    );
    assert_eq!(near["projects_truncated"], true);
    assert!(near["hint"]
        .as_str()
        .unwrap()
        .contains("never fall back to the home folder"));
    let home = tool(&app, &operate, "start_work", start_args("/Users/sam")).await;
    assert_eq!(home["isError"], true, "{home}");
    assert_eq!(content(&home)["status"], 400);
    assert!(content(&home)["error"]
        .as_str()
        .unwrap()
        .contains("home folder"));
    assert!(launched.lock().unwrap().is_empty(), "nothing started");

    // The folder past the first page starts, as chosen.
    let started = tool(
        &app,
        &operate,
        "start_work",
        start_args("/Users/sam/workspace/kestrel"),
    )
    .await;
    assert_eq!(content(&started)["state"], "started", "{started}");
    // The home folder starts only when the person chose it.
    let mut chosen = start_args("/Users/sam/");
    chosen["project"] = json!("/Users/sam");
    chosen["confirm_home"] = json!(true);
    let home = tool(&app, &operate, "start_work", chosen).await;
    assert_eq!(content(&home)["state"], "started", "{home}");
    let sent = launched.lock().unwrap();
    let cwds: Vec<_> = sent.iter().map(|r| r.cwd.clone().unwrap()).collect();
    assert_eq!(
        cwds,
        [
            std::path::PathBuf::from("/Users/sam/workspace/kestrel"),
            std::path::PathBuf::from("/Users/sam"),
        ]
    );
}

#[test]
fn home_folders_are_told_from_projects() {
    use super::tools::home_folder_for_test as home;
    for path in [
        "/Users/sam",
        "/Users/sam/",
        "/home/sam",
        "/root",
        "/var/home/sam",
        "/export/home/sam",
        "/mnt/c/Users/sam",
        "C:\\Users\\sam",
        "C:\\USERS\\sam",
        "c:/users/sam",
        "\\\\?\\C:\\Users\\sam",
    ] {
        assert!(home(path), "{path}");
    }
    for path in [
        "/Users/sam/workspace/kestrel",
        "/Users",
        "/Users/Shared",
        "/home",
        "/w/tend",
        "/mnt/data/Users/x",
        "C:\\Users\\sam\\src",
    ] {
        assert!(!home(path), "{path}");
    }
}

/// A start in a folder where a session already runs offers that session
/// to continue with `send_followup`; `new_session` starts another, and a
/// retry of that start returns its first outcome.
#[tokio::test]
async fn start_work_offers_the_session_already_running_in_that_folder() {
    let now = "2026-12-21T11:00:00Z";
    let (app, launched) = work_start_app_with(
        json!([
            agent_in("s1", "%3", "/w/tend", now),
            agent_in("other", "%4", "/w/elsewhere", now),
        ]),
        true,
    )
    .await;
    let operate = connect(&app, "", "operate").await;
    let offered = tool(&app, &operate, "start_work", start_args("/w/tend")).await;
    assert_eq!(offered["isError"], true, "{offered}");
    let offered = content(&offered);
    assert_eq!(offered["status"], 409);
    let sessions = offered["existing_sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{offered}");
    assert_eq!(sessions[0]["session_id"], "s1");
    assert!(sessions[0]["followup"]
        .as_str()
        .unwrap()
        .starts_with("available"));
    let hint = offered["hint"].as_str().unwrap();
    assert!(hint.contains("send_followup"));
    // An app with an old tool list learns why it does not have the tool.
    assert!(hint.contains("old tool list"), "{hint}");
    assert!(launched.lock().unwrap().is_empty(), "nothing started");

    // The person wants a separate session: it starts, once.
    let mut separate = start_args("/w/tend");
    separate["new_session"] = json!(true);
    let started = tool(&app, &operate, "start_work", separate.clone()).await;
    assert_eq!(content(&started)["state"], "started", "{started}");
    separate.as_object_mut().unwrap().remove("new_session");
    let again = tool(&app, &operate, "start_work", separate).await;
    assert_eq!(content(&again)["state"], "started", "{again}");
    assert_eq!(launched.lock().unwrap().len(), 1, "a retry starts nothing");

    // A folder no session runs in starts directly.
    let fresh = tool(&app, &operate, "start_work", start_args("/w/approved")).await;
    assert_eq!(content(&fresh)["state"], "started", "{fresh}");
    assert_eq!(launched.lock().unwrap().len(), 2);
}

/// Work just started in a folder, whose agents do not show yet: the same
/// request under a new key, or from another app, starts nothing more. A
/// refused start holds nothing.
#[tokio::test]
async fn start_work_starts_once_while_the_new_session_does_not_show_yet() {
    for followups in [true, false] {
        let (app, launched) = work_start_app_with(json!([]), followups).await;
        let first = connect(&app, "", "operate").await;
        let second = connect(&app, "", "operate").await;
        let mut wrong = start_args("/w/approved");
        wrong["pipeline"] = json!("nope");
        let refused = tool(&app, &first, "start_work", wrong).await;
        assert_eq!(content(&refused)["status"], 400, "{refused}");

        // At once, from two apps: one starts.
        let (a, b) = tokio::join!(
            tool(&app, &first, "start_work", start_args("/w/approved")),
            tool(&app, &second, "start_work", start_args("/w/approved")),
        );
        let started = [&a, &b]
            .iter()
            .filter(|answer| content(answer)["state"] == "started")
            .count();
        assert_eq!(started, 1, "{a} {b}");
        assert_eq!(launched.lock().unwrap().len(), 1);
        let other = [&a, &b]
            .into_iter()
            .map(content)
            .find(|answer| answer["state"] != "started")
            .unwrap();
        assert_eq!(other["status"], 409, "{other}");
        let named = other.get("recent_start").is_some();
        let hint = other["hint"].as_str().unwrap();
        assert_eq!(hint.contains("do not start it again"), named, "{other}");

        // Later, under a new key.
        let again = tool(&app, &first, "start_work", start_args("/w/approved/")).await;
        let again = content(&again);
        assert_eq!(again["status"], 409, "{again}");
        assert_eq!(
            again["recent_start"]["work"],
            json!(launched.lock().unwrap()[0].work)
        );
        let hint = again["hint"].as_str().unwrap();
        assert_eq!(hint.contains("send_followup"), followups, "{hint}");
        assert_eq!(launched.lock().unwrap().len(), 1, "nothing more started");

        // The person wants a separate one.
        let mut separate = start_args("/w/approved");
        separate["new_session"] = json!(true);
        let started = tool(&app, &second, "start_work", separate).await;
        assert_eq!(content(&started)["state"], "started", "{started}");
        assert_eq!(launched.lock().unwrap().len(), 2);
    }
}

/// A session in one of the project's worktrees is offered, after those in
/// the folder itself. One in another folder inside it is another project's.
#[tokio::test]
async fn start_work_offers_sessions_in_the_projects_worktrees() {
    let now = "2026-12-21T11:00:00Z";
    let copy = "/w/tend/.claude/worktrees/login";
    let (app, launched) = work_start_app_with(
        json!([
            agent_in("copy", "%3", copy, now),
            agent_in("inner", "%4", "/w/tend/other-app", now),
            agent_in("own", "%5", "/w/tend", now),
            agent_in("beside", "%6", "/w/tend2/.claude/worktrees/x", now),
            agent_in("nowhere", "%7", "", now),
        ]),
        true,
    )
    .await;
    let operate = connect(&app, "", "operate").await;
    let offered = tool(&app, &operate, "start_work", start_args("/w/tend")).await;
    let offered = content(&offered);
    let sessions = offered["existing_sessions"].as_array().unwrap();
    let ids: Vec<_> = sessions.iter().map(|s| s["session_id"].clone()).collect();
    assert_eq!(ids, ["own", "copy"], "{offered}");
    assert!(sessions[0].get("folder").is_none(), "{offered}");
    assert_eq!(sessions[1]["folder"], copy);
    assert!(launched.lock().unwrap().is_empty(), "nothing started");

    // A session whose folder is not known is in no folder, not in `/`.
    let mut root = start_args("/");
    root["confirm_home"] = json!(true);
    let root = tool(&app, &operate, "start_work", root).await;
    assert!(content(&root).get("existing_sessions").is_none(), "{root}");
}

/// An offered session's title is the one its Fleet answer shows: a title
/// holding an external participant's wake is left out whole, also when the
/// wake starts past where a title is cut.
#[tokio::test]
async fn an_offered_sessions_title_is_classified_before_it_is_cut() {
    let now = "2026-12-21T11:00:00Z";
    let mut plain = agent_in("plain", "%3", "/w/tend", now);
    plain["ai_title"] = json!("Fix the login timeout");
    plain["public_omit"] = json!([]);
    // Private by its own host's word, and one that host never classified.
    let mut private = agent_in("private", "%5", "/w/tend", now);
    private["ai_title"] = json!("PRIVATE-START of a quarterly plan");
    private["public_omit"] = json!(["ai_title"]);
    let mut unlisted = agent_in("unlisted", "%6", "/w/tend", now);
    unlisted["ai_title"] = json!("PRIVATE-START without a list");
    let mut woken = agent_in("woken", "%4", "/w/tend", now);
    woken["ai_title"] = json!(format!(
        "{}[tend:d1] @muse{}an update on your assignment.",
        "PRIVATE-START ".repeat(10),
        crate::collaboration::EXTERNAL_NOTICE_MARK
    ));
    woken["public_omit"] = json!([]);
    let agents = json!([plain, woken, private, unlisted]);
    let (app, launched) = work_start_app_with(agents, true).await;
    let operate = connect(&app, "", "operate").await;
    let offered = tool(&app, &operate, "start_work", start_args("/w/tend")).await;
    let content = content(&offered);
    let sessions = content["existing_sessions"].as_array().unwrap();
    let title = |id: &str| {
        let row = sessions.iter().find(|row| row["session_id"] == id);
        row.unwrap_or_else(|| panic!("{id} is offered: {offered}"))
            .get("title")
            .cloned()
    };
    assert_eq!(title("plain"), Some(json!("Fix the login timeout")));
    for id in ["woken", "private", "unlisted"] {
        assert_eq!(title(id), None, "{id}");
    }
    assert!(!offered.to_string().contains("PRIVATE-START"), "{offered}");
    assert!(launched.lock().unwrap().is_empty(), "nothing started");
}

/// A host too old to classify its agents: the session is still offered, its
/// title is not, whatever list its record carries.
#[tokio::test]
async fn an_older_hosts_session_is_offered_without_its_title() {
    let mut agent = agent_in("s1", "%3", "/w/tend", "2026-12-21T11:00:00Z");
    agent["ai_title"] = json!("Fix the login timeout");
    agent["public_omit"] = json!([]);
    let session = [crate::fleet::FLEET_COLLABORATION_SESSION_CAPABILITY];
    let (app, launched) = work_start_app_on(&session, json!([agent]), true).await;
    let operate = connect(&app, "", "operate").await;
    let offered = tool(&app, &operate, "start_work", start_args("/w/tend")).await;
    let offered = content(&offered);
    let sessions = offered["existing_sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{offered}");
    assert_eq!(sessions[0]["session_id"], "s1");
    assert!(sessions[0].get("title").is_none(), "{offered}");
    assert!(launched.lock().unwrap().is_empty(), "nothing started");
}

/// A folder named after an external participant's request, an agent's or a
/// registered one, is never listed, found, suggested or started in.
#[tokio::test]
async fn a_folder_naming_an_external_request_stays_hidden() {
    let now = "2026-12-21T11:00:00Z";
    let hidden = "/w/kestrel-xreq_0123456789abcdef_9_x";
    let (app, launched) = work_start_app_with(
        json!([
            agent_in("s1", "%3", hidden, now),
            agent_in("s2", "%4", "/w/kestrel-app", now),
        ]),
        true,
    )
    .await;
    let operate = connect(&app, "", "operate").await;
    let found = tool(
        &app,
        &operate,
        "list_work_options",
        json!({"host": "mini", "query": "kestrel"}),
    )
    .await;
    let options = content(&found);
    assert_eq!(options["projects"], json!(["/w/kestrel-app"]), "{found}");
    assert_eq!(options["projects_matched"], 1, "{found}");
    // The two registered folders it may see and the ordinary agent's.
    assert_eq!(options["projects_total"], 3, "{found}");
    let refused = tool(&app, &operate, "start_work", start_args("/other/kestrel")).await;
    assert_eq!(
        content(&refused)["similar_projects"],
        json!(["/w/kestrel-app"])
    );
    for answer in [&found, &refused] {
        assert!(!answer.to_string().contains("xreq_"), "{answer}");
    }
    // Naming it starts nothing and confirms no session there.
    let named = tool(&app, &operate, "start_work", start_args(hidden)).await;
    let named = content(&named);
    assert_eq!(named["status"], 400, "{named}");
    assert!(named.get("existing_sessions").is_none(), "{named}");
    assert!(launched.lock().unwrap().is_empty(), "nothing started");
}

/// Every page of `list_work_options`, its final envelopes within the cap.
#[test]
fn work_options_keep_names_and_folders_exact_and_fit() {
    use super::compact::{work_options, Page, MAX_LIMIT, MAX_RESULT_BYTES};
    // Multibyte and escaped, near the per-value limit, many of them.
    let names: Vec<String> = (0..120)
        .map(|i| format!("파이프 \"{i}\" \\ {}", "é".repeat(300)))
        .collect();
    let pipelines: Vec<Value> = names
        .iter()
        .map(|name| json!({"name": name, "description": "설명 ".repeat(2000), "agents": 3}))
        .chain(std::iter::once(json!({"name": "x".repeat(5000)})))
        .collect();
    let folders: Vec<String> = (0..12)
        .map(|i| format!("/w/{i}/\"폴더\"\\{}", "p".repeat(400)))
        .collect();
    let options = json!({"pipelines": pipelines, "projects": folders, "allow_work_start": true});
    let mut seen = Vec::new();
    let mut offset = 0;
    let mut pages = 0;
    loop {
        let out = work_options(
            &options,
            Page {
                offset,
                limit: MAX_LIMIT,
            },
        );
        let result = super::tools::result_for_test(&out);
        assert_eq!(result["structuredContent"], out, "fit left the page as is");
        assert!(result.to_string().len() <= MAX_RESULT_BYTES);
        assert_eq!(out["projects"], json!(folders), "every folder, exactly");
        assert_eq!(out["total"], 120);
        assert_eq!(out["not_listable"], 1, "the over-long name is counted");
        for p in out["pipelines"].as_array().unwrap() {
            seen.push(p["name"].as_str().unwrap().to_owned());
        }
        pages += 1;
        match out.get("next_cursor").and_then(Value::as_str) {
            Some(next) => offset = next[1..].parse().unwrap(),
            None => break,
        }
    }
    assert!(pages > 1);
    assert_eq!(seen, names, "every listable name, exactly, once");

    // Twelve folders near the limit, every byte escaped twice on the wire:
    // some are left out and counted, never shortened, and the result fits.
    let long: Vec<String> = (0..12)
        .map(|i| format!("/{i}{}", "\\\"".repeat(500)))
        .collect();
    let out = work_options(
        &json!({"pipelines": [{"name": "solo"}], "projects": long}),
        Page {
            offset: 0,
            limit: MAX_LIMIT,
        },
    );
    let result = super::tools::result_for_test(&out);
    assert_eq!(result["structuredContent"], out);
    assert!(result.to_string().len() <= MAX_RESULT_BYTES);
    let shown = out["projects"].as_array().unwrap();
    assert!(!shown.is_empty() && shown.len() < 12);
    assert!(shown.iter().all(|p| long.iter().any(|l| p == l.as_str())));
    assert_eq!(out["not_listable"], json!(12 - shown.len()));
    assert_eq!(out["pipelines"], json!([{"name": "solo"}]));
}

/// `state_with(true)` with follow-ups set as given, a fake host `mini`
/// whose session `s1` is idle, and an audit log.
async fn followup_state(
    allow: bool,
    audit: std::path::PathBuf,
) -> (AppState, crate::dashboard::devices::followup_tests::Host) {
    use crate::dashboard::devices::followup_tests::agent;
    followup_state_with(allow, audit, json!([agent("s1", "%3", "idle")])).await
}

async fn followup_state_with(
    allow: bool,
    audit: std::path::PathBuf,
    agents: Value,
) -> (AppState, crate::dashboard::devices::followup_tests::Host) {
    use crate::dashboard::devices::followup_tests::{fleet, with_decision_queue};
    let (runtime, store, host) = fleet(agents).await;
    with_decision_queue(&store).await;
    let mut config = DashboardConfig::loopback_default();
    config.token = Some(TOKEN.into());
    config.remote_mcp_origin = Some(ORIGIN.to_owned());
    config.allow_session_followup = allow;
    let state = AppState::new(
        crate::Store::shared(),
        Arc::new(config),
        Arc::new(crate::tmux::scanner::PaneCache::new(Duration::from_secs(
            60,
        ))),
        crate::session::PtySessionBackend::shared(),
    )
    .with_fleet(Some(runtime))
    .with_decision_audit(Some(audit));
    (state, host)
}

#[tokio::test]
async fn follow_ups_need_operate_and_the_operators_switch() {
    let dir = tempfile::tempdir().unwrap();
    let args = || {
        json!({"idempotency_key": uuid::Uuid::new_v4().to_string(), "host": "mini",
               "session_id": "s1", "text": "SECRET-FOLLOWUP-TEXT"})
    };
    // Off: not listed, and a call says what is needed.
    let (state, host) = followup_state(false, dir.path().join("off.ndjson")).await;
    let app = router(state);
    let operate = connect(&app, "", "operate").await;
    let names = tool_names(&app, &operate).await;
    assert!(!names.iter().any(|n| n.contains("followup")), "{names:?}");
    let refused = tool(&app, &operate, "send_followup", args()).await;
    assert_eq!(refused["isError"], true);
    assert_eq!(refused["structuredContent"]["status"], 501);
    assert!(refused.to_string().contains("allow_session_followup"));

    // On: listed for operate only; a decide client is refused by name.
    let (state, on_host) = followup_state(true, dir.path().join("on.ndjson")).await;
    let app = router(state);
    let decide = connect(&app, "", "decide").await;
    assert!(!tool_names(&app, &decide)
        .await
        .iter()
        .any(|n| n.contains("followup")));
    let refused = tool(&app, &decide, "send_followup", args()).await;
    assert_eq!(refused["structuredContent"]["status"], 403, "{refused}");
    let operate = connect(&app, "", "operate").await;
    let names = tool_names(&app, &operate).await;
    assert!(names.ends_with(&["send_followup".to_owned(), "get_followup".to_owned()]));
    let init = rpc(
        &app,
        &operate,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    )
    .await;
    assert!(init.json()["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("never sent elsewhere"));
    assert_eq!(host.lock().unwrap().sends.len(), 0);
    assert_eq!(on_host.lock().unwrap().sends.len(), 0);
}

#[tokio::test]
async fn work_revision_round_trips_through_mcp_and_home() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _) = followup_state(true, dir.path().join("audit.ndjson")).await;
    let app = router(state);
    let token = connect(&app, "", "operate").await;
    let work = json!({"id":uuid::Uuid::new_v4().to_string(),"revision":1,"owner_epoch":1});
    let args = json!({"idempotency_key":uuid::Uuid::new_v4().to_string(), "host":"mini",
        "session_id":"s1","text":"check work","work":work});
    let sent = tool(&app, &token, "send_followup", args).await;
    assert_eq!(sent["structuredContent"]["work"], work, "{sent}");
    let board = tool(&app, &token, "get_home", json!({})).await;
    assert_eq!(
        board["structuredContent"]["followup_work"]["items"][0]["work"], work,
        "{board}"
    );
}

#[tokio::test]
async fn a_follow_up_through_mcp_reaches_the_idle_session_once() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("audit.ndjson");
    let (state, host) = followup_state(true, log.clone()).await;
    let app = router(state);
    let token = connect(&app, "", "operate").await;
    let key = uuid::Uuid::new_v4().to_string();
    let args = json!({"idempotency_key": key, "host": "mini", "session_id": "s1",
                      "text": "SECRET-FOLLOWUP-TEXT"});
    let sent = tool(&app, &token, "send_followup", args.clone()).await;
    assert_eq!(sent["isError"], false, "{sent}");
    assert_eq!(sent["structuredContent"]["state"], "delivered");
    let id = sent["structuredContent"]["id"].as_str().unwrap().to_owned();
    let again = tool(&app, &token, "send_followup", args).await;
    assert_eq!(again["structuredContent"]["id"], id.as_str());
    let read = tool(&app, &token, "get_followup", json!({"id": id})).await;
    assert_eq!(read["structuredContent"]["state"], "delivered", "{read}");
    assert_eq!(host.lock().unwrap().sends.len(), 1, "a retry sends nothing");

    // Gone: failed with guidance, as a tool error.
    let gone = tool(
        &app,
        &token,
        "send_followup",
        json!({"idempotency_key": uuid::Uuid::new_v4().to_string(), "host": "mini",
               "session_id": "ended", "text": "x"}),
    )
    .await;
    assert_eq!(gone["isError"], true);
    assert_eq!(gone["structuredContent"]["reason"], "session_ended");
    assert!(gone["structuredContent"]["handoff"]["options"].is_array());

    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        !text.contains("SECRET-FOLLOWUP-TEXT"),
        "no text in the audit"
    );
    let tools: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["action"] == "mcp_tool")
        .collect();
    assert_eq!(tools[0]["tool"], "send_followup");
    assert_eq!(tools[0]["target"]["session_id"], "s1");
    assert_eq!(tools[0]["target"]["host"], "mini");
    // A retry reads as the same call, without the key.
    let print = &tools[0]["target"]["key_fingerprint"];
    assert_eq!(print.as_str().unwrap().len(), 12);
    assert_eq!(&tools[1]["target"]["key_fingerprint"], print);
    assert!(tools.iter().all(|line| !line.to_string().contains(&key)));
    let read = tools.iter().find(|t| t["tool"] == "get_followup").unwrap();
    assert_eq!(read["target"]["id"], id.as_str());
}

/// A client can put a secret in any field by mistake; the audit file must not
/// keep it, whichever tool and field it was and whatever its form, while real
/// names stay readable.
#[tokio::test]
async fn a_secret_in_any_field_of_a_refused_call_is_not_kept_in_the_audit() {
    const SECRETS: [&str; 7] = [
        "sk-live-PLANTED-0123456789",
        "/tmp/PRIVATE-NOTE",
        r"C:\PRIVATE-NOTE",
        "5ec2e700-aaaa-4bbb-8ccc-0123456789ab",
        "dispatch-5ec2e700-aaaa-4bbb-8ccc-0123456789ab",
        "rv_5ec2e700aaaa4bbb8ccc0123456789ab",
        "req_5ec2e700aaaa_1",
    ];
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("audit.ndjson");
    let (state, _host) = followup_state(true, log.clone()).await;
    let app = router(state);
    let token = connect(&app, "", "operate").await;
    let listed = rpc(&app, &token, "tools/list", json!({})).await.json();
    let tools = listed["result"]["tools"].as_array().unwrap();
    let real = |field: &str| match field {
        "host" => "mini".to_owned(),
        "session_id" => "s1".to_owned(),
        "project" => "/w/api".to_owned(),
        _ => uuid::Uuid::new_v4().to_string(),
    };
    let mut planted = 0;
    let mut refused = 0;
    let mut seen = std::fs::read_to_string(&log).unwrap().len();
    for tool_def in tools {
        let name = tool_def["name"].as_str().unwrap();
        let fields: Vec<&String> = tool_def["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        for (field, secret) in fields
            .iter()
            .flat_map(|field| SECRETS.map(|secret| (field, secret)))
        {
            let as_json = json!(secret).to_string().trim_matches('"').to_owned();
            // The planted field alone, then beside otherwise plausible ones.
            let mut full = serde_json::Map::new();
            for other in &fields {
                full.insert((*other).clone(), json!(real(other)));
            }
            full.insert((*field).clone(), json!(secret));
            for args in [json!({(field.as_str()): secret}), Value::Object(full)] {
                let answer = rpc(
                    &app,
                    &token,
                    "tools/call",
                    json!({"name": name, "arguments": args}),
                )
                .await
                .json();
                planted += 1;
                let text = std::fs::read_to_string(&log).unwrap();
                let written = &text[seen..];
                seen = text.len();
                // What an accepted call names is real, its key included.
                if answer["result"]["isError"] != false {
                    refused += 1;
                    assert!(!written.contains(&as_json), "{name} {field}: {written}");
                }
            }
        }
    }
    assert!(refused > 200, "{refused} of {planted}");
    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|line: &Value| line["action"] == "mcp_tool")
        .collect();
    assert_eq!(lines.len(), planted);
    // Refused beside a planted value, a real host, session and folder read.
    for (field, name) in [("session_id", "s1"), ("project", "/w/api")] {
        assert!(lines.iter().any(|line| line["status"] != 200
            && line["target"]["host"] == "mini"
            && line["target"][field] == name));
    }
}

/// On a refused call an id reads as sent when Tend holds that very id, and
/// not when it only looks like one, nor when the known name is itself in the
/// form of a credential.
#[tokio::test]
async fn a_refused_call_keeps_the_ids_tend_holds() {
    use crate::dashboard::devices::followup_tests::agent;
    use crate::review::{ActorKind, NewReview, ReviewActor, ReviewTarget};
    const CREDENTIAL: &str = "sk-proj-0123456789abcdefghij";
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("audit.ndjson");
    let agents = json!([agent("s1", "%3", "idle"), agent(CREDENTIAL, "%4", "idle")]);
    let (state, _host) = followup_state_with(true, log.clone(), agents).await;
    let mailbox = CollaborationStore::in_memory(CollaborationOptions::default());
    let state = state
        .with_collaboration(Arc::clone(&mailbox))
        .with_reviews(crate::review::ReviewStore::in_memory());
    let asker: Participant = serde_json::from_value(json!({
        "agent_kind": "codex", "agent_session_id": "asker", "pane": "%9",
        "room": {"host": "tmux", "socket": "default", "window_id": "@1"},
        "state": "idle", "launch_purpose": "worker"
    }))
    .unwrap();
    let question = NewRequest {
        body: "Which region?".into(),
        human_action: Some(HumanAction::Choice),
        ..NewRequest::default()
    };
    let to = Participant::console(asker.room.clone());
    let question = mailbox.create(asker, to, question).await.unwrap().id;
    let review = NewReview {
        target: ReviewTarget::Session {
            provider: None,
            session_id: "s1".into(),
        },
        summary: "check".into(),
        anchor: None,
        idempotency_key: None,
        requested_by: ReviewActor {
            kind: ActorKind::Agent,
            label: None,
        },
        decision: None,
    };
    let review = state.reviews.create(review).await.unwrap().id;
    let app = router(state);
    let token = connect(&app, "", "operate").await;
    let last = || {
        let text = std::fs::read_to_string(&log).unwrap();
        let line: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_ne!(line["status"], 200, "{line}");
        line["target"].clone()
    };
    let unknown = format!("rv_{}", uuid::Uuid::new_v4().simple());
    for (id, kept) in [
        (question.as_str(), true),
        (&review, true),
        ("s1", true),
        (&unknown, false),
        (CREDENTIAL, false),
    ] {
        // No unit has any of these ids.
        let args = json!({"id": id, "review_key": "k"});
        tool(&app, &token, "mark_reviewed", args).await;
        let shown = last()["id"].as_str().unwrap().to_owned();
        assert_eq!(shown == id, kept, "{id}: {shown}");
        assert_eq!(shown.starts_with("<unrecognized:"), !kept, "{shown}");
    }
    let args = json!({"host": "nope", "session_id": CREDENTIAL});
    tool(&app, &token, "capture_agent", args).await;
    assert!(!std::fs::read_to_string(&log).unwrap().contains(CREDENTIAL));
}

/// A refused Looks Good: the unit on the board reads as sent, a key that is
/// not the one it shows does not.
#[tokio::test]
async fn a_refused_mark_keeps_the_unit_on_the_board_and_not_the_key() {
    use crate::event::{AgentEvent, AgentId, AgentKind};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("audit.ndjson");
    let state = state_with(true).with_decision_audit(Some(log.clone()));
    let id = AgentId {
        tmux_socket: None,
        kind: AgentKind::Codex,
        session_id: "done-1".into(),
        surface: None,
        pane: Some("%4".into()),
        cwd: Some("/w/tend".into()),
    };
    let at = time::OffsetDateTime::now_utc() - time::Duration::minutes(3);
    for event in [
        AgentEvent::Started { id: id.clone(), at },
        AgentEvent::PromptSubmitted {
            id: id.clone(),
            prompt: "fix the toast".into(),
            at,
        },
        AgentEvent::TurnStopped {
            id,
            response: Some("Toast fixed.".into()),
            recap: None,
            ai_title: None,
            last_input: None,
            background: None,
            idle_confirmed: true,
            at,
        },
    ] {
        state.store.apply(&event).await;
    }
    let app = router(state);
    let token = connect(&app, "", "operate").await;
    let home = content(&tool(&app, &token, "get_home", json!({"lane": "finished"})).await);
    let unit = home["page"][0]["items"][0]["id"].as_str().unwrap();
    let args = json!({"id": unit, "review_key": "/tmp/PRIVATE-NOTE"});
    let refused = tool(&app, &token, "mark_reviewed", args).await;
    assert_eq!(refused["structuredContent"]["status"], 409, "{refused}");
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(!text.contains("PRIVATE-NOTE"), "{text}");
    let marked = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["action"] == "home_reviewed")
        .unwrap();
    assert_eq!(marked["id"], unit);
}

#[tokio::test]
async fn a_waiting_agent_that_asked_in_prose_is_reached_by_following_the_tools() {
    // The owner's case: the session asked in prose whether to commit; no
    // formal question exists. Every step names the next one.
    use crate::dashboard::devices::followup_tests::agent;
    let mut asked = agent("s1", "%3", "idle");
    asked["awaiting_reply"] = json!({
        "question": "Should I commit these changes?",
        "since": "2026-12-07T00:00:00Z",
    });
    let dir = tempfile::tempdir().unwrap();
    let (state, host) =
        followup_state_with(true, dir.path().join("audit.ndjson"), json!([asked])).await;
    let app = router(state);
    let token = connect(&app, "", "operate").await;

    let listed = rpc(&app, &token, "tools/list", json!({})).await.json();
    let send = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "send_followup")
        .unwrap()["description"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(send.contains("asked something in prose without a formal question"));
    assert!(send.contains("start_work only creates new sessions"));

    // The queue says how the waiting agent is answered.
    let queue = tool(&app, &token, "list_decisions", json!({})).await;
    let items = queue["structuredContent"]["items"]
        .as_array()
        .unwrap()
        .clone();
    let waiting = items
        .iter()
        .find(|item| item["kind"] == "agent_waiting")
        .unwrap_or_else(|| panic!("{queue}"));
    assert_eq!(waiting["id"], "s1");
    assert_eq!(
        waiting["answer_with"],
        json!({"tool": "send_followup", "host": "mini", "session_id": "s1"})
    );
    let read = tool(&app, &token, "get_decision", json!({"id": "s1"})).await;
    assert_eq!(
        read["structuredContent"]["answer_with"]["tool"],
        "send_followup"
    );
    assert!(read["structuredContent"]["note"]
        .as_str()
        .unwrap()
        .contains("send_followup"));

    // answer_decision refuses, naming the call to make instead.
    let refused = tool(
        &app,
        &token,
        "answer_decision",
        json!({"id": "s1", "generation": 0, "answer": "yes, commit and open a PR"}),
    )
    .await;
    assert_eq!(refused["isError"], true);
    let usage = &refused["structuredContent"]["use"];
    assert_eq!(usage["tool"], "send_followup", "{refused}");
    assert_eq!(usage["arguments"]["host"], "mini");
    assert_eq!(usage["arguments"]["session_id"], "s1");
    assert!(refused["structuredContent"]["hint"]
        .as_str()
        .unwrap()
        .contains("old tool list"));

    // The host's agent rows say it can be reached.
    let agents = tool(&app, &token, "list_hosts", json!({"host": "mini"})).await;
    let row = &agents["structuredContent"]["agents"][0];
    assert_eq!(row["session_id"], "s1");
    assert!(
        row["followup"].as_str().unwrap().starts_with("available"),
        "{row}"
    );

    // Following the refusal's arguments delivers it to that session.
    let mut arguments = usage["arguments"].clone();
    arguments["text"] = json!("Yes: commit, push and open a PR.");
    arguments["idempotency_key"] = json!(uuid::Uuid::new_v4().to_string());
    let delivered = tool(&app, &token, "send_followup", arguments).await;
    assert_eq!(
        delivered["structuredContent"]["state"], "delivered",
        "{delivered}"
    );
    let host = host.lock().unwrap();
    assert_eq!(host.sends.len(), 1);
    assert_eq!(host.sends[0].2.as_deref(), Some("s1"));
    assert!(host.sends[0].1.body.contains("open a PR."));
}

#[tokio::test]
async fn without_follow_ups_a_waiting_agent_says_why() {
    use crate::dashboard::devices::followup_tests::agent;
    let mut asked = agent("s1", "%3", "idle");
    asked["awaiting_reply"] = json!({"question": "Commit?", "since": "2026-12-07T00:00:00Z"});
    let dir = tempfile::tempdir().unwrap();
    let (state, _) =
        followup_state_with(false, dir.path().join("audit.ndjson"), json!([asked])).await;
    let app = router(state);
    let operate = connect(&app, "", "operate").await;
    let queue = tool(&app, &operate, "list_decisions", json!({})).await;
    let waiting = &queue["structuredContent"]["items"][0];
    assert!(waiting["answer_with"]
        .as_str()
        .unwrap()
        .contains("allow_session_followup"));
    let agents = tool(&app, &operate, "list_hosts", json!({"host": "mini"})).await;
    assert!(agents["structuredContent"]["agents"][0]["followup"]
        .as_str()
        .unwrap()
        .contains("off"));
    let refused = tool(
        &app,
        &operate,
        "answer_decision",
        json!({"id": "s1", "generation": 0, "answer": "yes"}),
    )
    .await;
    assert!(refused.to_string().contains("only in its own terminal"));
}

/// The tool names one connection sees on every protocol path: after a
/// legacy `initialize` at each version (then `tools/list` carrying that
/// version), and on the modern stateless path (`server/discover`, then
/// `tools/list`). Every path must list the same tools.
async fn tool_names_on_every_path(app: &Router, token: &str) -> Vec<String> {
    let names = |reply: &Reply| -> Vec<String> {
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        reply.json()["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("no tools: {}", reply.text))
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let mut seen = Vec::new();
    for version in super::tools::PROTOCOL_VERSIONS {
        let init = rpc(
            app,
            token,
            "initialize",
            json!({"protocolVersion": version}),
        )
        .await;
        assert_eq!(init.json()["result"]["protocolVersion"], version);
        let body = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
        let reply = send(
            app,
            Request::post("/mcp")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("mcp-protocol-version", version)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        seen.push((version.to_owned(), names(&reply)));
    }
    let discover = modern(app, token, "server/discover", json!({}), &[]).await;
    assert_eq!(discover.status, StatusCode::OK, "{}", discover.text);
    let reply = modern(app, token, "tools/list", json!({}), &[]).await;
    seen.push(("2026-07-28".to_owned(), names(&reply)));
    let first = seen[0].1.clone();
    for (version, names) in &seen {
        assert_eq!(names, &first, "{version} lists other tools");
    }
    first
}

/// A client that does not see `list_work_options`, `send_followup` or
/// `get_followup` is not being refused them by the server: with `operate`
/// and `allow_session_followup` every protocol path lists all three (a
/// client like `ChatGPT` caches the list it read when it connected).
#[tokio::test]
async fn every_protocol_path_lists_the_same_tools_per_scope_and_switch() {
    const NEWER: [&str; 3] = ["list_work_options", "send_followup", "get_followup"];
    let dir = tempfile::tempdir().unwrap();
    let has = |names: &[String], name: &str| names.iter().any(|n| n == name);

    let (state, _) = followup_state(true, dir.path().join("on.ndjson")).await;
    let app = router(state);
    let operate = tool_names_on_every_path(&app, &connect(&app, "", "operate").await).await;
    for name in NEWER {
        assert!(has(&operate, name), "{name} missing: {operate:?}");
    }
    assert_eq!(
        operate.len(),
        super::tools::list(crate::dashboard::devices::Scope::Operate, true).len()
    );
    // Read and decide see none of the operate tools, follow-ups or not.
    let read = tool_names_on_every_path(&app, &connect(&app, "read", "read").await).await;
    let decide = tool_names_on_every_path(&app, &connect(&app, "", "decide").await).await;
    for name in NEWER
        .iter()
        .chain(&["start_work", "capture_agent", "mark_reviewed"])
    {
        assert!(!has(&read, name), "read lists {name}");
        assert!(!has(&decide, name), "decide lists {name}");
    }
    assert!(!has(&read, "answer_decision"));
    assert!(has(&decide, "answer_decision"));
    for name in ["get_home", "list_decisions", "get_decision", "list_hosts"] {
        assert!(has(&read, name) && has(&decide, name), "{name}");
    }

    // The switch off hides only the two follow-up tools.
    let (state, _) = followup_state(false, dir.path().join("off.ndjson")).await;
    let app = router(state);
    let off = tool_names_on_every_path(&app, &connect(&app, "", "operate").await).await;
    let expected: Vec<String> = operate
        .iter()
        .filter(|name| !name.ends_with("_followup"))
        .cloned()
        .collect();
    assert_eq!(off, expected);
    assert!(has(&off, "list_work_options"));
}
