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
    let reply = post_json(
        app,
        "/oauth/register",
        None,
        &json!({"client_name": "ChatGPT", "redirect_uris": [REDIRECT]}),
    )
    .await;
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
        json!(["authorization_code"])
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
        json!({"redirect_uris": [REDIRECT], "token_endpoint_auth_method": "client_secret_basic"}),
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
    let reply = get(&app, "/mcp").await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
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
    let nameless = rpc(&app, &token, "tools/call", json!({})).await;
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
    assert_eq!(lines[0]["target"]["project"], "/p");
    assert_eq!(lines[0]["target"]["pipeline"], "x");
    assert_eq!(lines[0]["target"]["idempotency_key"], key.as_str());
    assert_eq!(lines[1]["tool"], "send_prompt");
    assert_eq!(lines[1]["status"], 404);
    assert!(lines[2]["tool"].is_null());
    assert_eq!(lines[2]["status"], 400);
    // The client reference is the one the approval and issuance lines name.
    let issued = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["action"] == "mcp_token_issued")
        .unwrap();
    assert_eq!(issued["client"], client.as_str());
}
