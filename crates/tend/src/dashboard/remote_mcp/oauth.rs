//! OAuth 2.1 for remote MCP clients: metadata, registration, the
//! authorization code flow with PKCE, and the token exchange. Approval is
//! device pairing (see the module above).
use super::{Code, Pending, CODE_TTL, MAX_PENDING, REQUEST_TTL};
use crate::dashboard::devices::{self, Poll, Scope};
use crate::dashboard::server::AppState;
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Json, Redirect, Response},
};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::time::Instant;

const CLIENT_PREFIX: &str = "tmc_";
const MAX_REDIRECT_URIS: usize = 4;
const MAX_REDIRECT_URI_BYTES: usize = 300;
const MAX_CLIENT_NAME_CHARS: usize = 40;
const SCOPES: [&str; 3] = ["read", "decide", "operate"];

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub(super) fn sha256(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

fn same(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

fn random_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub(super) fn origin(state: &AppState) -> &str {
    state
        .config
        .remote_mcp_origin
        .as_deref()
        .expect("remote MCP routes exist only with an origin")
}

/// `{origin}/mcp`, the protected resource.
pub(super) fn resource(state: &AppState) -> String {
    format!("{}/mcp", origin(state))
}

async fn audit(state: &AppState, entry: serde_json::Value) {
    devices::audit_entry(state, entry).await;
}

/// A registered client, as its `client_id` carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Client {
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "r")]
    pub redirect_uris: Vec<String>,
}

/// The key that signs client ids: derived from the dashboard token, so a
/// restart keeps registrations and rotating the token voids them.
fn client_mac(state: &AppState) -> Option<Hmac<Sha256>> {
    let token = state.config.token.as_deref()?;
    let key = sha256(&format!("tend remote-mcp client id v1\n{token}"));
    Hmac::<Sha256>::new_from_slice(&key).ok()
}

fn client_id(state: &AppState, client: &Client) -> Option<String> {
    let payload = b64(&serde_json::to_vec(client).ok()?);
    let mut mac = client_mac(state)?;
    mac.update(payload.as_bytes());
    let tag = mac.finalize().into_bytes();
    Some(format!("{CLIENT_PREFIX}{payload}.{}", b64(&tag[..16])))
}

/// The client a `client_id` names, if this dashboard signed it.
pub(super) fn client(state: &AppState, client_id: &str) -> Option<Client> {
    let (payload, tag) = client_id.strip_prefix(CLIENT_PREFIX)?.split_once('.')?;
    let tag = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(tag)
        .ok()?;
    let mut mac = client_mac(state)?;
    mac.update(payload.as_bytes());
    let expected = mac.finalize().into_bytes();
    if !same(&expected[..16], &tag) {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A short, stable reference to a client for audit lines.
pub(super) fn client_ref(client_id: &str) -> String {
    let hash = sha256(client_id);
    hash[..6].iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// An acceptable redirect URI: `https`, or `http` to this machine for a
/// native client; no fragment, no credentials, bounded.
fn redirect_ok(uri: &str) -> bool {
    if uri.len() > MAX_REDIRECT_URI_BYTES {
        return false;
    }
    let Ok(url) = url::Url::parse(uri) else {
        return false;
    };
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    let scheme = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    scheme
        && url.host().is_some()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn redirect_host(uri: &str) -> String {
    url::Url::parse(uri)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

fn clean_client_name(name: Option<&str>) -> String {
    let name: String = name
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CLIENT_NAME_CHARS)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "MCP client".into()
    } else {
        name.to_owned()
    }
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        Json(json!({ "error": error, "error_description": description })),
    )
        .into_response()
}

/// `GET /.well-known/oauth-protected-resource[/mcp]` (RFC 9728).
pub(super) async fn resource_metadata(State(state): State<AppState>) -> Response {
    Json(json!({
        "resource": resource(&state),
        "authorization_servers": [origin(&state)],
        "scopes_supported": SCOPES,
        "bearer_methods_supported": ["header"],
        "resource_name": "Tend",
        "resource_documentation": "https://github.com/Open330/tend/blob/main/docs/REMOTE_MCP.md",
    }))
    .into_response()
}

/// `GET /.well-known/oauth-authorization-server` (RFC 8414).
pub(super) async fn server_metadata(State(state): State<AppState>) -> Response {
    let origin = origin(&state);
    Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        // ChatGPT's connector check expects these advertised (as Linear,
        // Notion and Atlassian do). Clients that ask for a secret method are
        // registered as public PKCE clients (RFC 7591 §3.2.1), and no refresh
        // token is issued: a client re-connects when its access expires.
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"],
        "scopes_supported": SCOPES,
        "authorization_response_iss_parameter_supported": true,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct Registration {
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    grant_types: Option<Vec<String>>,
    #[serde(default)]
    response_types: Option<Vec<String>>,
}

/// `POST /oauth/register` (RFC 7591): public clients only, the
/// authorization code grant only. Nothing is stored; see [`client`].
pub(super) async fn register(State(state): State<AppState>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Registration>(&body) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "expected a JSON client registration",
        );
    };
    if body.redirect_uris.is_empty()
        || body.redirect_uris.len() > MAX_REDIRECT_URIS
        || !body.redirect_uris.iter().all(|uri| redirect_ok(uri))
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uris: 1 to 4 https URIs (http only to localhost), no fragment",
        );
    }
    if body
        .token_endpoint_auth_method
        .as_deref()
        .is_some_and(|method| {
            !matches!(
                method,
                "none" | "client_secret_post" | "client_secret_basic"
            )
        })
        || body.grant_types.as_ref().is_some_and(|grants| {
            grants
                .iter()
                .any(|g| g != "authorization_code" && g != "refresh_token")
        })
        || body
            .response_types
            .as_ref()
            .is_some_and(|types| types.iter().any(|t| t != "code"))
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "only public clients (token_endpoint_auth_method none) using the authorization code grant",
        );
    }
    if !state.remote_mcp.allow_registration() {
        return oauth_error(
            StatusCode::TOO_MANY_REQUESTS,
            "temporarily_unavailable",
            "too many registrations; try again in a few minutes",
        );
    }
    let client = Client {
        name: clean_client_name(body.client_name.as_deref()),
        redirect_uris: body.redirect_uris,
    };
    let Some(id) = client_id(&state, &client) else {
        return oauth_error(
            StatusCode::NOT_FOUND,
            "invalid_request",
            "remote MCP is unavailable",
        );
    };
    let hosts: Vec<String> = client
        .redirect_uris
        .iter()
        .map(|u| redirect_host(u))
        .collect();
    audit(
        &state,
        json!({
            "by": "remote_mcp", "action": "mcp_client_registered",
            "client": client_ref(&id), "client_name": client.name,
            "redirect_hosts": hosts, "status": 201,
        }),
    )
    .await;
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": id,
            "client_id_issued_at": time::OffsetDateTime::now_utc().unix_timestamp(),
            "client_name": client.name,
            "redirect_uris": client.redirect_uris,
            "grant_types": ["authorization_code"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub(super) struct AuthorizeQuery {
    #[serde(default)]
    response_type: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    redirect_uri: Option<String>,
    #[serde(default)]
    code_challenge: Option<String>,
    #[serde(default)]
    code_challenge_method: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    resource: Option<String>,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// A page of its own: no script, framing refused.
fn page(status: StatusCode, title: &str, body: &str, refresh: Option<&str>) -> Response {
    let refresh = refresh.map_or_else(String::new, |url| {
        format!(
            r#"<meta http-equiv="refresh" content="3;url={}">"#,
            escape(url)
        )
    });
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">{refresh}
<title>{title} · Tend</title>
<style>body{{font:16px/1.5 -apple-system,system-ui,sans-serif;max-width:34rem;margin:3rem auto;padding:0 1rem;color:#1d1d1f}}
.code{{font:600 2rem/1.2 ui-monospace,monospace;letter-spacing:.15em;margin:1rem 0}}
.muted{{color:#6e6e73}}@media(prefers-color-scheme:dark){{body{{background:#1d1d1f;color:#f5f5f7}}.muted{{color:#a1a1a6}}}}</style>
</head><body><h1>{title}</h1>{body}</body></html>"#,
        title = escape(title),
    );
    let mut response = (status, Html(html)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; form-action 'none'",
        ),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    response
}

fn refusal_page(message: &str) -> Response {
    page(
        StatusCode::BAD_REQUEST,
        "Can't connect",
        &format!("<p>{}</p>", escape(message)),
        None,
    )
}

/// Send the browser back to the client with an OAuth error.
fn redirect_error(redirect_uri: &str, error: &str, state: Option<&str>, iss: &str) -> Response {
    let mut url = url::Url::parse(redirect_uri).expect("validated redirect_uri");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("error", error);
        if let Some(state) = state {
            query.append_pair("state", state);
        }
        query.append_pair("iss", iss);
    }
    Redirect::to(url.as_str()).into_response()
}

/// The widest known scope asked for: the ceiling of what the operator may
/// grant. Cloud hosts rarely send a scope, so none (or none known) is
/// `operate`: the approval then offers operate as an opt-in (unticked, it
/// grants `decide`). A client that asks for less is never granted more.
fn requested_scope(scope: Option<&str>) -> Scope {
    scope
        .unwrap_or("")
        .split_whitespace()
        .filter(|s| SCOPES.contains(s))
        .map(Scope::from_stored)
        .max()
        .unwrap_or(Scope::Operate)
}

fn challenge_ok(challenge: &str) -> bool {
    (43..=128).contains(&challenge.len())
        && challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// `GET /oauth/authorize`: check the request, open a pairing request for
/// the client and show its code. The approval happens in the dashboard.
pub(super) async fn authorize(
    State(state): State<AppState>,
    Query(query): Query<AuthorizeQuery>,
) -> Response {
    remove_expired(&state).await;
    // Until the client and its redirect URI check out, errors stay here:
    // never redirect to a URI this dashboard has not seen registered.
    let Some(client_id) = query.client_id.as_deref() else {
        return refusal_page("The request names no client.");
    };
    let Some(client) = client(&state, client_id) else {
        return refusal_page(
            "This client is not registered here (or registered before the dashboard token changed). Connect it again from its app.",
        );
    };
    let redirect_uri = match query.redirect_uri.as_deref() {
        Some(uri) if client.redirect_uris.iter().any(|r| r == uri) => uri.to_owned(),
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        _ => return refusal_page("The redirect address is not one this client registered."),
    };
    let iss = super::oauth::origin(&state).to_owned();
    let st = query.state.as_deref();
    if query.response_type.as_deref() != Some("code") {
        return redirect_error(&redirect_uri, "unsupported_response_type", st, &iss);
    }
    let challenge = match (
        query.code_challenge.as_deref(),
        query.code_challenge_method.as_deref(),
    ) {
        (Some(challenge), Some("S256")) if challenge_ok(challenge) => challenge.to_owned(),
        _ => return redirect_error(&redirect_uri, "invalid_request", st, &iss),
    };
    if let Some(target) = query.resource.as_deref() {
        let target = target.trim_end_matches('/');
        if target != resource(&state) && target != iss {
            return redirect_error(&redirect_uri, "invalid_target", st, &iss);
        }
    }
    let scope = requested_scope(query.scope.as_deref());
    let host = redirect_host(&redirect_uri);
    let device_name = format!("{} · {host}", client.name);
    if state.remote_mcp.inner().pending.len() >= MAX_PENDING {
        return redirect_error(&redirect_uri, "temporarily_unavailable", st, &iss);
    }
    let Some((device_code, user_code, _, _)) =
        state
            .devices
            .request_for_client(&device_name, "mcp", scope, Some(client_ref(client_id)))
    else {
        return redirect_error(&redirect_uri, "temporarily_unavailable", st, &iss);
    };
    let request = random_secret();
    state.remote_mcp.inner().pending.push(Pending {
        request_hash: sha256(&request),
        device_code,
        user_code: user_code.clone(),
        client_id: client_id.to_owned(),
        client_name: client.name.clone(),
        redirect_uri: redirect_uri.clone(),
        redirect_given: query.redirect_uri.is_some(),
        challenge,
        state: query.state.clone(),
        scope,
        expires: Instant::now() + REQUEST_TTL,
        polling: false,
    });
    audit(
        &state,
        json!({
            "by": "remote_mcp", "action": "mcp_authorization_requested",
            "client": client_ref(client_id), "client_name": client.name,
            "redirect_host": host, "scope": scope, "status": 200,
        }),
    )
    .await;
    waiting_page(&state, &request, &user_code, &client.name, &host, scope)
}

fn waiting_page(
    state: &AppState,
    request: &str,
    user_code: &str,
    client_name: &str,
    host: &str,
    scope: Scope,
) -> Response {
    let shown = format!("{}-{}", &user_code[..4], &user_code[4..]);
    let what = match scope {
        Scope::Read => "read what needs you",
        Scope::Decide => "read and answer what needs you",
        Scope::Operate => {
            "read and answer what needs you and, if you allow it when approving, see your hosts and start new work"
        }
    };
    let wait = format!("/oauth/authorize/wait?request={request}");
    page(
        StatusCode::OK,
        "Approve this connection in Tend",
        &format!(
            r#"<p><strong>{name}</strong> (returning to <strong>{host}</strong>) asks to {what}.</p>
<p>On a computer where you're signed in to <a href="{origin}/">your Tend dashboard</a>, open <strong>Access ▸ Pair a device</strong> and enter:</p>
<p class="code">{shown}</p>
<p class="muted">Check that the name and address are the ones you're connecting. This page continues by itself once you approve, and expires in 10 minutes. Nothing is shared until you approve.</p>"#,
            name = escape(client_name),
            host = escape(host),
            origin = escape(origin(state)),
        ),
        Some(&wait),
    )
}

#[derive(Deserialize)]
pub(super) struct WaitQuery {
    request: String,
}

/// What a waiting page's poll copies out of its request, so the poll needs
/// nothing from the list afterwards.
pub(super) struct Claimed {
    pub(super) device_code: String,
    user_code: String,
    client_id: String,
    client_name: String,
    redirect_uri: String,
    redirect_given: bool,
    challenge: String,
    state: Option<String>,
    scope: Scope,
}

/// Take this request's poll slot: `Ok(None)` while another poll of it is in
/// flight, `Err(())` when there is no such request.
pub(super) fn claim(state: &AppState, hash: &[u8; 32]) -> Result<Option<Claimed>, ()> {
    let mut inner = state.remote_mcp.inner();
    let pending = inner
        .pending
        .iter_mut()
        .find(|pending| same(&pending.request_hash, hash))
        .ok_or(())?;
    if pending.polling {
        return Ok(None);
    }
    pending.polling = true;
    Ok(Some(Claimed {
        device_code: pending.device_code.clone(),
        user_code: pending.user_code.clone(),
        client_id: pending.client_id.clone(),
        client_name: pending.client_name.clone(),
        redirect_uri: pending.redirect_uri.clone(),
        redirect_given: pending.redirect_given,
        challenge: pending.challenge.clone(),
        state: pending.state.clone(),
        scope: pending.scope,
    }))
}

/// Give the poll slot back (still waiting, or a store error to retry).
fn release(state: &AppState, hash: &[u8; 32]) {
    if let Some(pending) = state
        .remote_mcp
        .inner()
        .pending
        .iter_mut()
        .find(|pending| same(&pending.request_hash, hash))
    {
        pending.polling = false;
    }
}

/// Drop the request: its approval was collected, or it is gone.
pub(super) fn finish(state: &AppState, hash: &[u8; 32]) {
    state
        .remote_mcp
        .inner()
        .pending
        .retain(|pending| !same(&pending.request_hash, hash));
}

/// `GET /oauth/authorize/wait`: still waiting (the same page), or approved
/// (back to the client with a code), or gone. One poll of a request runs at
/// a time ([`claim`]); an overlapping one just shows the page again.
pub(super) async fn wait(
    State(state): State<AppState>,
    Query(query): Query<WaitQuery>,
) -> Response {
    remove_expired(&state).await;
    let hash = sha256(&query.request);
    let again = format!("/oauth/authorize/wait?request={}", query.request);
    let claimed =
        match claim(&state, &hash) {
            Err(()) => return refusal_page(
                "This request expired or was already used. Start connecting again from the app.",
            ),
            Ok(None) => {
                return page(
                    StatusCode::OK,
                    "Approve this connection in Tend",
                    "<p>Checking…</p>",
                    Some(&again),
                )
            }
            Ok(Some(claimed)) => claimed,
        };
    match state.devices.poll(&claimed.device_code) {
        Poll::Pending => {
            release(&state, &hash);
            waiting_page(
                &state,
                &query.request,
                &claimed.user_code,
                &claimed.client_name,
                &redirect_host(&claimed.redirect_uri),
                claimed.scope,
            )
        }
        Poll::Issued(device, token) => {
            finish(&state, &hash);
            issue_code(&state, claimed, &device, token).await
        }
        Poll::Invalid => {
            finish(&state, &hash);
            refusal_page("This request expired. Start connecting again from the app.")
        }
        Poll::Full => {
            release(&state, &hash);
            refusal_page(
                "This dashboard has as many paired devices as it allows; remove one in Access, then try again.",
            )
        }
        Poll::Storage(message) => {
            release(&state, &hash);
            tracing::warn!(%message, "dashboard device store failed");
            page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Can't connect",
                "<p>The device store is unavailable. Try again shortly.</p>",
                Some(&again),
            )
        }
    }
}

/// Keep the device token behind a one-time code and send the browser back.
pub(super) async fn issue_code(
    state: &AppState,
    claimed: Claimed,
    device: &devices::Device,
    token: String,
) -> Response {
    let code = random_secret();
    state.remote_mcp.inner().codes.push(Code {
        hash: sha256(&code),
        token,
        device_id: device.id.clone(),
        client_id: claimed.client_id.clone(),
        redirect_uri: claimed.redirect_uri.clone(),
        redirect_given: claimed.redirect_given,
        challenge: claimed.challenge,
        scope: device.scope,
        created_at: device.created_at,
        expires: Instant::now() + CODE_TTL,
    });
    audit(
        state,
        json!({
            "by": devices::Device::label(&device.name, &device.id),
            "action": "mcp_client_approved", "id": device.id,
            "client": client_ref(&claimed.client_id),
            "approved_by": device.approved_by, "scope": device.scope, "status": 303,
        }),
    )
    .await;
    let mut url = url::Url::parse(&claimed.redirect_uri).expect("validated redirect_uri");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("code", &code);
        if let Some(st) = &claimed.state {
            q.append_pair("state", st);
        }
        q.append_pair("iss", origin(state));
    }
    Redirect::to(url.as_str()).into_response()
}

/// Remove the devices of codes that expired unexchanged.
async fn remove_expired(state: &AppState) {
    for id in state.remote_mcp.prune() {
        if let Err(error) = state.devices.remove(&id) {
            tracing::warn!(%error, device = %id, "could not remove an unexchanged MCP device");
            continue;
        }
        audit(
            state,
            json!({
                "by": "remote_mcp", "action": "mcp_code_expired", "id": id, "status": 410,
            }),
        )
        .await;
    }
}

/// The client id a `client_secret_basic` client sends in the Authorization
/// header (RFC 6749 §2.3.1: form-encoded, then Base64). PKCE still binds the
/// code to it; the secret part is not used (clients are registered public).
fn basic_client_id(headers: &HeaderMap) -> Option<String> {
    use base64::Engine as _;
    let encoded = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Basic ")?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let pair = String::from_utf8(raw).ok()?;
    let (id, _) = pair.split_once(':')?;
    Some(
        url::form_urlencoded::parse(format!("x={id}").as_bytes())
            .next()
            .map_or_else(|| id.to_owned(), |(_, v)| v.into_owned()),
    )
}

/// `POST /oauth/token`: the authorization code and PKCE verifier for the
/// device token, once.
pub(super) async fn token(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    remove_expired(&state).await;
    let form: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(&body).into_owned().collect();
    let is_form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    if !is_form {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "send application/x-www-form-urlencoded",
        );
    }
    let field = |name: &str| form.get(name).map_or("", String::as_str);
    if field("grant_type") != "authorization_code" {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "only authorization_code",
        );
    }
    let hash = sha256(field("code"));
    let code = {
        let mut inner = state.remote_mcp.inner();
        let index = inner.codes.iter().position(|code| same(&code.hash, &hash));
        // Taken now, whatever follows: a code is tried once.
        index.map(|index| inner.codes.swap_remove(index))
    };
    let Some(code) = code else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "unknown, expired or used code",
        );
    };
    let verifier = field("code_verifier");
    let pkce = challenge_ok(verifier)
        && same(b64(&sha256(verifier)).as_bytes(), code.challenge.as_bytes());
    let basic_client = basic_client_id(&headers);
    let client_ok = if field("client_id").is_empty() {
        basic_client.as_deref() == Some(code.client_id.as_str())
    } else {
        field("client_id") == code.client_id
    };
    // Named at `/authorize`: repeated exactly (RFC 6749 §4.1.3). Not named:
    // absent, or the one registered URI it stood for.
    let redirect_ok = if code.redirect_given {
        form.get("redirect_uri") == Some(&code.redirect_uri)
    } else {
        field("redirect_uri").is_empty() || field("redirect_uri") == code.redirect_uri
    };
    if !(pkce && client_ok && redirect_ok) {
        // The code may have leaked: its device never becomes usable.
        let _ = state.devices.remove(&code.device_id);
        audit(
            &state,
            json!({
                "by": "remote_mcp", "action": "mcp_token_refused", "id": code.device_id,
                "client": client_ref(&code.client_id),
                "reason": if !pkce { "pkce" } else if !client_ok { "client" } else { "redirect_uri" },
                "status": 400,
            }),
        )
        .await;
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "the code does not match this client, redirect URI or verifier",
        );
    }
    let age = time::OffsetDateTime::now_utc().unix_timestamp() - code.created_at;
    audit(
        &state,
        json!({
            "by": "remote_mcp", "action": "mcp_token_issued", "id": code.device_id,
            "client": client_ref(&code.client_id), "scope": code.scope, "status": 200,
        }),
    )
    .await;
    Json(json!({
        "access_token": code.token,
        "token_type": "Bearer",
        "expires_in": (devices::MAX_LIFETIME - age).max(0),
        "scope": code.scope.as_str(),
    }))
    .into_response()
}
