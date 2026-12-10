//! OAuth 2.1 for remote MCP clients: metadata, registration, the
//! authorization code flow with PKCE, and the token exchange. Approval is
//! device pairing (see the module above).
use super::{cimd, Code, ExternalCode, Pending, CODE_TTL, MAX_PENDING, REQUEST_TTL};
use crate::dashboard::devices::{self, Poll, Scope};
use crate::dashboard::external;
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
    /// Registered for the `refresh_token` grant. Absent from (and so not
    /// changing) the ids of clients registered without it, and of every
    /// client registered before refresh tokens existed.
    #[serde(rename = "g", default, skip_serializing_if = "std::ops::Not::not")]
    pub refresh: bool,
    /// Registered as a confidential client: it holds a secret
    /// ([`client_secret`]) and must present it at the token endpoint.
    /// Absent for a public client (and every id registered before).
    #[serde(rename = "c", default, skip_serializing_if = "std::ops::Not::not")]
    pub confidential: bool,
    /// A fresh random value per registration, so two registrations with
    /// the same metadata are two clients, with two secrets. Absent from ids
    /// registered before it existed.
    #[serde(rename = "i", default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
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

/// A confidential client's secret: derived from its `client_id` with its
/// own key (from the dashboard token), so nothing is stored, a restart
/// keeps it and rotating the token voids it with the id.
fn client_secret(state: &AppState, client_id: &str) -> Option<String> {
    let token = state.config.token.as_deref()?;
    let key = sha256(&format!("tend remote-mcp client secret v1\n{token}"));
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).ok()?;
    mac.update(client_id.as_bytes());
    Some(format!("tms_{}", b64(&mac.finalize().into_bytes())))
}

/// The key that tags refresh tokens ([`devices::RefreshKey`]): derived
/// from the dashboard token, which the device store never holds.
fn refresh_key(state: &AppState) -> Option<devices::RefreshKey> {
    let token = state.config.token.as_deref()?;
    Some(sha256(&format!("tend remote-mcp refresh tag v1\n{token}")))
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
pub(super) fn redirect_ok(uri: &str) -> bool {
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

pub(super) fn clean_client_name(name: Option<&str>) -> String {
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
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ADVERTISED_AUTH_METHODS,
        "token_endpoint_auth_signing_alg_values_supported": cimd::SIGNING_ALGS,
        "client_id_metadata_document_supported": true,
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

/// Token endpoint authentication methods. `none`: a public client, PKCE
/// only. `client_secret_basic` / `client_secret_post`: a confidential
/// client, issued a secret at registration ([`client_secret`]) that it must
/// present at the token endpoint (either way is accepted), on top of PKCE.
/// Cloud hosts (`ChatGPT` among them) look for the secret methods.
const AUTH_METHODS: [&str; 3] = ["client_secret_basic", "client_secret_post", "none"];
/// What the metadata advertises: [`AUTH_METHODS`] for registered clients,
/// and `private_key_jwt` for a metadata document client ([`cimd`]).
const ADVERTISED_AUTH_METHODS: [&str; 4] = [
    "client_secret_basic",
    "client_secret_post",
    "none",
    "private_key_jwt",
];

/// A client as `/authorize` and `/token` see it: registered (a `tmc_` id)
/// or described by its metadata document (an `https` id, [`cimd`]).
pub(super) struct Known {
    pub client: Client,
    pub document: Option<cimd::Document>,
}

/// What a device and its refresh tokens are bound to: the client and, for
/// a document client that signs its requests, that it must. A document
/// that later drops `private_key_jwt` no longer matches, so a grant made
/// to a signing client never becomes redeemable without its key.
pub(super) fn client_binding(client_id: &str, known: Option<&Known>) -> String {
    let signs = known
        .and_then(|known| known.document.as_ref())
        .is_some_and(|doc| doc.private_key_jwt);
    if signs {
        client_ref(&format!("{client_id}\nprivate_key_jwt"))
    } else {
        client_ref(client_id)
    }
}

/// The client `client_id` names, or why not.
pub(super) async fn known_client(state: &AppState, client_id: &str) -> Result<Known, String> {
    if cimd::is_url(client_id) {
        let document = state.remote_mcp.cimd.document(client_id).await?;
        return Ok(Known {
            client: Client {
                name: document.name.clone(),
                redirect_uris: document.redirect_uris.clone(),
                refresh: document.refresh,
                confidential: false,
                nonce: None,
            },
            document: Some(document),
        });
    }
    client(state, client_id)
        .map(|client| Known {
            client,
            document: None,
        })
        .ok_or_else(|| {
            "This client is not registered here (or registered before the dashboard token changed). Connect it again from its app.".to_owned()
        })
}

/// `POST /oauth/register` (RFC 7591): public or confidential clients, the
/// authorization code grant and, if asked for, refresh tokens. Nothing is
/// stored; see [`client`] and [`client_secret`].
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
        .is_some_and(|method| !AUTH_METHODS.contains(&method))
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
            "token_endpoint_auth_method none, client_secret_basic or client_secret_post; the authorization code grant (and refresh tokens)",
        );
    }
    if !state.remote_mcp.allow_registration() {
        return oauth_error(
            StatusCode::TOO_MANY_REQUESTS,
            "temporarily_unavailable",
            "too many registrations; try again in a few minutes",
        );
    }
    let refresh = body
        .grant_types
        .as_ref()
        .is_some_and(|grants| grants.iter().any(|g| g == "refresh_token"));
    let auth_method = body
        .token_endpoint_auth_method
        .clone()
        .unwrap_or_else(|| "none".to_owned());
    let client = Client {
        name: clean_client_name(body.client_name.as_deref()),
        redirect_uris: body.redirect_uris,
        refresh,
        confidential: auth_method != "none",
        nonce: Some(uuid::Uuid::new_v4().simple().to_string()),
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
            "redirect_hosts": hosts, "refresh": refresh,
            "auth_method": auth_method, "status": 201,
        }),
    )
    .await;
    registered(&state, &id, &client, &auth_method)
}

/// The registration's answer: the metadata as registered and, for a
/// confidential client, its secret.
fn registered(state: &AppState, id: &str, client: &Client, auth_method: &str) -> Response {
    let grant_types: &[&str] = if client.refresh {
        &["authorization_code", "refresh_token"]
    } else {
        &["authorization_code"]
    };
    let mut answer = json!({
        "client_id": id,
        "client_id_issued_at": time::OffsetDateTime::now_utc().unix_timestamp(),
        "client_name": client.name,
        "redirect_uris": client.redirect_uris,
        "grant_types": grant_types,
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
    });
    if client.confidential {
        let Some(secret) = client_secret(state, id) else {
            return oauth_error(
                StatusCode::NOT_FOUND,
                "invalid_request",
                "remote MCP is unavailable",
            );
        };
        answer["client_secret"] = json!(secret);
        answer["client_secret_expires_at"] = json!(0);
    }
    (StatusCode::CREATED, Json(answer)).into_response()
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
.host{{font:700 1.75rem/1.2 -apple-system,system-ui,sans-serif;margin:1rem 0 .25rem}}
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
    let known = match known_client(&state, client_id).await {
        Ok(known) => known,
        Err(why) => {
            audit(
                &state,
                json!({
                    "by": "remote_mcp", "action": "mcp_client_unknown",
                    "client": client_ref(client_id), "status": 400,
                }),
            )
            .await;
            return refusal_page(&why);
        }
    };
    let binding = client_binding(client_id, Some(&known));
    let client = known.client;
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
    // A metadata document client is shown by its document's host (checked
    // above); a registered one by where it returns to.
    let verified = known.document.is_some();
    let host = known
        .document
        .map_or_else(|| redirect_host(&redirect_uri), |doc| doc.host);
    let device_name = format!("{} · {host}", client.name);
    if state.remote_mcp.inner().pending.len() >= MAX_PENDING {
        return redirect_error(&redirect_uri, "temporarily_unavailable", st, &iss);
    }
    let Some((device_code, user_code, _, _)) =
        state
            .devices
            .request_for_client(&device_name, "mcp", scope, Some(binding.clone()))
    else {
        return redirect_error(&redirect_uri, "temporarily_unavailable", st, &iss);
    };
    let request = random_secret();
    state.remote_mcp.inner().pending.push(Pending {
        request_hash: sha256(&request),
        device_code,
        user_code: user_code.clone(),
        client_id: client_id.to_owned(),
        binding,
        client_name: client.name.clone(),
        host: host.clone(),
        verified,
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
            "redirect_host": host, "verified": verified, "scope": scope, "status": 200,
        }),
    )
    .await;
    let who = Who {
        name: &client.name,
        host: &host,
        verified,
    };
    waiting_page(&state, &request, &user_code, &who, scope)
}

/// Who is asking, as the waiting page shows it.
struct Who<'a> {
    name: &'a str,
    /// The metadata document's host (verified) or the redirect host.
    host: &'a str,
    verified: bool,
}

fn waiting_page(
    state: &AppState,
    request: &str,
    user_code: &str,
    who: &Who<'_>,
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
            r#"<p class="host">{host}</p>
<p class="muted">{how}</p>
<p><strong>{name}</strong> asks to {what}.</p>
<p>On a computer where you're signed in to <a href="{origin}/">your Tend dashboard</a>, open <strong>Access ▸ Pair a device</strong> and enter:</p>
<p class="code">{shown}</p>
<p class="muted">Check that the name and address are the ones you're connecting. This page continues by itself once you approve, and expires in 10 minutes. Nothing is shared until you approve.</p>"#,
            name = escape(who.name),
            host = escape(who.host),
            how = if who.verified {
                "Client identity checked against the document this site publishes for it."
            } else {
                "A self-registered client, returning to this site when approved."
            },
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
    binding: String,
    client_name: String,
    host: String,
    verified: bool,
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
        binding: pending.binding.clone(),
        client_name: pending.client_name.clone(),
        host: pending.host.clone(),
        verified: pending.verified,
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
            let who = Who {
                name: &claimed.client_name,
                host: &claimed.host,
                verified: claimed.verified,
            };
            waiting_page(
                &state,
                &query.request,
                &claimed.user_code,
                &who,
                claimed.scope,
            )
        }
        Poll::Issued(device, token) => {
            finish(&state, &hash);
            issue_code(&state, claimed, &device, token).await
        }
        Poll::External { name, kind } => {
            finish(&state, &hash);
            issue_external_code(&state, claimed, &name, &kind).await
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
        binding: claimed.binding.clone(),
        redirect_uri: claimed.redirect_uri.clone(),
        redirect_given: claimed.redirect_given,
        challenge: claimed.challenge.clone(),
        scope: device.scope,
        created_at: device.created_at,
        expires: Instant::now() + CODE_TTL,
        external: None,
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
    redirect_with_code(state, &claimed, &code)
}

/// The key that tags external refresh tokens ([`external::RefreshKey`]):
/// derived from the dashboard token, so it is never stored with the
/// participants and rotating the token voids every external refresh family.
/// A separate derivation from the device refresh key, so the two families
/// can never collide.
fn external_refresh_key(state: &AppState) -> Option<external::RefreshKey> {
    let token = state.config.token.as_deref()?;
    Some(sha256(&format!("tend external refresh tag v1\n{token}")))
}

/// Record the owner's external approval behind a one-time code and send the
/// browser back. Nothing is minted here: the participant and its `tex_`/`ter_`
/// credential are created only when the client exchanges the code
/// ([`issue_external_token`]), so an unexchanged code leaves no participant
/// occupying a slot. No device exists; `principal=external` is bound to the
/// code and, at exchange, to the credential.
async fn issue_external_code(
    state: &AppState,
    claimed: Claimed,
    name: &str,
    kind: &str,
) -> Response {
    if external_refresh_key(state).is_none() {
        return refusal_page("Remote MCP is unavailable.");
    }
    let kind = match kind {
        "human" => external::ParticipantKind::Human,
        _ => external::ParticipantKind::Agent,
    };
    let code = random_secret();
    state.remote_mcp.inner().codes.push(Code {
        hash: sha256(&code),
        // Placeholders: an external code never issues a device token.
        token: String::new(),
        device_id: String::new(),
        client_id: claimed.client_id.clone(),
        binding: claimed.binding.clone(),
        redirect_uri: claimed.redirect_uri.clone(),
        redirect_given: claimed.redirect_given,
        challenge: claimed.challenge.clone(),
        scope: Scope::Read,
        created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        expires: Instant::now() + CODE_TTL,
        external: Some(ExternalCode {
            participant_name: name.to_owned(),
            participant_kind: kind,
        }),
    });
    audit(
        state,
        json!({
            "by": "remote_mcp", "action": "external_participant_approved",
            "name": name, "kind": kind.as_str(), "client": client_ref(&claimed.client_id),
            "principal": "external", "status": 303,
        }),
    )
    .await;
    redirect_with_code(state, &claimed, &code)
}

/// Send the browser back to the client's redirect URI with the code.
fn redirect_with_code(state: &AppState, claimed: &Claimed, code: &str) -> Response {
    let mut url = url::Url::parse(&claimed.redirect_uri).expect("validated redirect_uri");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("code", code);
        if let Some(st) = &claimed.state {
            q.append_pair("state", st);
        }
        q.append_pair("iss", origin(state));
    }
    Redirect::to(url.as_str()).into_response()
}

/// Remove the devices of codes that expired unexchanged — a device minted at
/// approval but never handed to a client. An expired external code mints
/// nothing (its participant is created only at exchange), so it just drops in
/// [`super::RemoteMcp::prune`] with nothing to clean up.
async fn remove_expired(state: &AppState) {
    let pruned = state.remote_mcp.prune();
    for id in pruned.devices {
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

/// The client credentials a token request carries: `client_id` and
/// `client_secret` in the form, or as HTTP Basic user and password
/// (RFC 6749 §2.3.1, each form-urlencoded). `Err` when the form and the
/// header disagree or the header is malformed. A `Bearer` header is not
/// client authentication and is ignored here.
fn presented_credentials(
    headers: &HeaderMap,
    form: &std::collections::HashMap<String, String>,
) -> Result<(String, Option<String>), ()> {
    let decode = |part: &str| -> String {
        url::form_urlencoded::parse(format!("v={part}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    let basic = match headers.get(header::AUTHORIZATION) {
        None => None,
        Some(value) => {
            let value = value.to_str().map_err(|_| ())?;
            match value.split_once(' ') {
                Some((scheme, encoded)) if scheme.eq_ignore_ascii_case("basic") => {
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(encoded.trim())
                        .map_err(|_| ())?;
                    let decoded = String::from_utf8(decoded).map_err(|_| ())?;
                    let (user, password) = decoded.split_once(':').ok_or(())?;
                    Some((decode(user), decode(password)))
                }
                _ => None,
            }
        }
    };
    let form_id = form.get("client_id").filter(|id| !id.is_empty());
    let form_secret = form.get("client_secret").filter(|s| !s.is_empty());
    match basic {
        Some((id, password)) => {
            if form_id.is_some_and(|form| *form != id) || form_secret.is_some() {
                return Err(());
            }
            Ok((id, Some(password).filter(|p| !p.is_empty())))
        }
        None => Ok((form_id.cloned().unwrap_or_default(), form_secret.cloned())),
    }
}

/// A confidential client must present its secret; a public client's
/// request needs none (anything it sends is ignored).
fn client_authenticated(state: &AppState, client_id: &str, secret: Option<&str>) -> bool {
    match client(state, client_id) {
        Some(registered) if registered.confidential => {
            match (secret, client_secret(state, client_id)) {
                (Some(given), Some(expected)) => same(given.as_bytes(), expected.as_bytes()),
                _ => false,
            }
        }
        _ => true,
    }
}

fn invalid_client(description: &str) -> Response {
    let mut response = oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", description);
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        header::HeaderValue::from_static("Basic realm=\"tend\""),
    );
    response
}

/// Authenticate the token request's client: its secret (a registered
/// confidential client), its `private_key_jwt` assertion (a metadata
/// document client that declares it), or nothing (a public client). The
/// client as known, if it is (an unknown `tmc_` id fails later, at its
/// code); `Err` is the answer to send.
async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    form: &std::collections::HashMap<String, String>,
) -> Result<(String, Option<Known>), Box<Response>> {
    let assertion = form.get("client_assertion").filter(|a| !a.is_empty());
    if assertion.is_some()
        && form.get("client_assertion_type").map(String::as_str) != Some(cimd::ASSERTION_TYPE)
    {
        return Err(Box::new(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "client_assertion_type must be urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
        )));
    }
    let Ok((mut client_id, secret)) = presented_credentials(headers, form) else {
        return Err(Box::new(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "client credentials in the form and in Basic authentication disagree, or the header is malformed",
        )));
    };
    if client_id.is_empty() {
        if let Some(named) = assertion.and_then(|a| cimd::assertion_client(a)) {
            client_id = named;
        }
    }
    let client = client_ref(&client_id);
    let refused = |why: String| async move {
        audit(
            state,
            json!({
                "by": "remote_mcp", "action": "mcp_client_auth_failed",
                "client": client, "status": 401,
            }),
        )
        .await;
        Err(Box::new(invalid_client(&why)))
    };
    if !cimd::is_url(&client_id) {
        if !client_authenticated(state, &client_id, secret.as_deref()) {
            return refused("this client must authenticate with its client secret".into()).await;
        }
        let known = known_client(state, &client_id).await.ok();
        return Ok((client_id, known));
    }
    let known = match known_client(state, &client_id).await {
        Ok(known) => known,
        Err(why) => return refused(why).await,
    };
    if let Some(document) = known.document.as_ref().filter(|d| d.private_key_jwt) {
        let Some(assertion) = assertion else {
            return refused("this client authenticates with private_key_jwt".into()).await;
        };
        let origin = origin(state);
        let audiences = [
            format!("{origin}/oauth/token"),
            origin.to_owned(),
            format!("{origin}/"),
        ];
        if let Err(why) = state
            .remote_mcp
            .cimd
            .verify_assertion(&client_id, document, assertion, &audiences)
            .await
        {
            return refused(why).await;
        }
    }
    Ok((client_id, Some(known)))
}

/// `POST /oauth/token`: the authorization code and PKCE verifier for the
/// device token, once; or, for a client registered for it, a refresh token
/// for a new device token and refresh token ([`devices::Refresh`]).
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
    // Cheap checks first: a malformed request never costs a metadata fetch.
    let grant_field = match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => "code",
        Some("refresh_token") => "refresh_token",
        _ => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "authorization_code or refresh_token",
            )
        }
    };
    if form.get(grant_field).is_none_or(String::is_empty) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the grant's code or refresh_token is missing",
        );
    }
    let (client_id, known) = match authenticate(&state, &headers, &form).await {
        Ok(client) => client,
        Err(response) => return *response,
    };
    let known = known.as_ref();
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => exchange_code(&state, &form, &client_id, known).await,
        Some("refresh_token") => refresh_grant(&state, &form, &client_id, known).await,
        _ => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "authorization_code or refresh_token",
        ),
    }
}

async fn exchange_code(
    state: &AppState,
    form: &std::collections::HashMap<String, String>,
    client_id: &str,
    known: Option<&Known>,
) -> Response {
    let field = |name: &str| form.get(name).map_or("", String::as_str);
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
    let client_ok = client_id == code.client_id && client_binding(client_id, known) == code.binding;
    // Named at `/authorize`: repeated exactly (RFC 6749 §4.1.3). Not named:
    // absent, or the one registered URI it stood for.
    let redirect_ok = if code.redirect_given {
        form.get("redirect_uri") == Some(&code.redirect_uri)
    } else {
        field("redirect_uri").is_empty() || field("redirect_uri") == code.redirect_uri
    };
    if !(pkce && client_ok && redirect_ok) {
        let reason = if !pkce {
            "pkce"
        } else if !client_ok {
            "client"
        } else {
            "redirect_uri"
        };
        refuse_code(state, &code, reason).await;
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "the code does not match this client, redirect URI or verifier",
        );
    }
    // An external authorization is minted and handed back (retry-safe) by its
    // own helper; a device authorization continues below.
    if code.external.is_some() {
        return exchange_external_code(state, code, known).await;
    }
    // A client registered for refresh tokens gets one, and a device token
    // that lasts an hour; any other keeps the device's own lifetime.
    let key = refresh_key(state).filter(|_| known.is_some_and(|known| known.client.refresh));
    let (expires_in, refresh) = if let Some(key) = key {
        match state.devices.start_refresh(&code.device_id, &key) {
            Ok(Some((refresh, expires_in))) => (expires_in, Some(refresh)),
            Ok(None) => {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "the device behind this code was removed",
                )
            }
            Err(error) => {
                // Nothing reached the client: its device never becomes usable.
                tracing::warn!(%error, "dashboard device store failed");
                let _ = state.devices.remove(&code.device_id);
                return oauth_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "temporarily_unavailable",
                    "the device store is unavailable; connect again",
                );
            }
        }
    } else {
        let age = time::OffsetDateTime::now_utc().unix_timestamp() - code.created_at;
        ((devices::MAX_LIFETIME - age).max(0), None)
    };
    audit(
        state,
        json!({
            "by": "remote_mcp", "action": "mcp_token_issued", "id": code.device_id,
            "client": client_ref(&code.client_id), "scope": code.scope,
            "refresh": refresh.is_some(), "status": 200,
        }),
    )
    .await;
    let mut answer = json!({
        "access_token": code.token,
        "token_type": "Bearer",
        "expires_in": expires_in,
        "scope": code.scope.as_str(),
    });
    if let Some(refresh) = refresh {
        answer["refresh_token"] = json!(refresh);
    }
    Json(answer).into_response()
}

/// A code that failed its PKCE/client/redirect check may have leaked: the
/// device behind it never becomes usable, and the refusal is audited (no
/// body). An external code mints nothing until a clean exchange, so a refused
/// one has no participant to revoke — dropping the code is enough.
async fn refuse_code(state: &AppState, code: &Code, reason: &str) {
    if code.external.is_some() {
        audit(
            state,
            json!({
                "by": "remote_mcp", "action": "external_token_refused",
                "client": client_ref(&code.client_id),
                "reason": reason, "principal": "external", "status": 400,
            }),
        )
        .await;
    } else {
        let _ = state.devices.remove(&code.device_id);
        audit(
            state,
            json!({
                "by": "remote_mcp", "action": "mcp_token_refused", "id": code.device_id,
                "client": client_ref(&code.client_id),
                "reason": reason, "status": 400,
            }),
        )
        .await;
    }
}

/// Exchange a verified external authorization code: mint the participant and
/// its `tex_`/`ter_` pair now (never at approval), so an unexchanged code
/// leaves no participant behind. No device, no scope — external authority is
/// engagement-scoped, and the "scope omitted means Operate" default never
/// applies here.
///
/// Retry-safe: the code was removed up-front (a code is tried once), but a
/// *transient* store failure means nothing was issued, so the code is put back
/// and the client may retry. A hard failure (the participant cap) stays
/// consumed. The participant is minted only after its durable write succeeds,
/// so a `temporarily_unavailable` never leaves a half-issued credential.
async fn exchange_external_code(
    state: &AppState,
    mut code: Code,
    known: Option<&Known>,
) -> Response {
    let wants_refresh = known.is_some_and(|known| known.client.refresh);
    let external = code
        .external
        .take()
        .expect("exchange_external_code is only called for an external code");
    let (response, restore) = issue_external_token(
        state,
        &code.client_id,
        &code.binding,
        wants_refresh,
        external,
    )
    .await;
    if let Some(external) = restore {
        // Nothing was issued durably; put the code back so a retry can try
        // again rather than seeing `invalid_grant` for a consumed code.
        code.external = Some(external);
        state.remote_mcp.inner().codes.push(code);
    }
    response
}

/// Mint the external participant and its `tex_`/`ter_` credential, and hand the
/// pair back. No scope: an external credential is engagement-scoped, never a
/// device scope. A client registered only for `authorization_code` gets no
/// refresh token.
///
/// Returns the response and, when nothing was issued durably because of a
/// *transient* store failure, the [`ExternalCode`] intent so the caller can
/// put the code back for a retry. A success or a hard refusal (the participant
/// cap) returns `None`.
async fn issue_external_token(
    state: &AppState,
    client_id: &str,
    binding: &str,
    client_wants_refresh: bool,
    external: ExternalCode,
) -> (Response, Option<ExternalCode>) {
    let Some(key) = external_refresh_key(state) else {
        return (
            oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "remote MCP is unavailable",
            ),
            None,
        );
    };
    let minted = match state.external.approve_participant(
        &external.participant_name,
        external.participant_kind,
        binding,
        &key,
    ) {
        Ok(Some(minted)) => minted,
        Ok(None) => {
            return (
                oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "this dashboard has as many external participants as it allows; revoke one, then connect again",
                ),
                None,
            )
        }
        Err(error) => {
            // Nothing durable was written (the participant and its credential
            // are inserted in one transaction). Hand the code back so a retry
            // can try again instead of hitting `invalid_grant` for a consumed
            // code.
            tracing::warn!(%error, "external participant store failed");
            return (
                oauth_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "temporarily_unavailable",
                    "the external participant store is unavailable; try again",
                ),
                Some(external),
            );
        }
    };
    let (participant, credential) = minted;
    audit(
        state,
        json!({
            "by": "remote_mcp", "action": "external_token_issued",
            "participant": participant.id, "name": participant.name,
            "client": client_ref(client_id), "refresh": client_wants_refresh,
            "principal": "external", "status": 200,
        }),
    )
    .await;
    let mut answer = json!({
        "access_token": credential.access_token,
        "token_type": "Bearer",
        "expires_in": credential.expires_in,
    });
    // Only a client registered for the refresh grant gets a refresh token;
    // otherwise the refresh endpoint would reject the token it was handed.
    if client_wants_refresh {
        answer["refresh_token"] = json!(credential.refresh_token);
    }
    (Json(answer).into_response(), None)
}

/// `grant_type=refresh_token` (RFC 6749 §6): a new device token and refresh
/// token for the same device, scope and approval. A `scope` parameter is
/// ignored: the answer always carries the device's scope as it is now
/// (narrowed by **Limit**, never wider), and says which.
async fn refresh_grant(
    state: &AppState,
    form: &std::collections::HashMap<String, String>,
    client_id: &str,
    known: Option<&Known>,
) -> Response {
    let presented = form.get("refresh_token").map_or("", String::as_str);
    if presented.is_empty() || client_id.is_empty() {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "refresh_token and client_id are required",
        );
    }
    // An external refresh token (`ter_`) is traded in the external store,
    // never the device store: a device refresh token (`tdr_`) and an
    // external one never cross. The client binding still gates it.
    if presented.starts_with("ter_") {
        return external_refresh_grant(state, presented, client_id, known).await;
    }
    // Only a client this dashboard registered (and, if confidential,
    // authenticated above): rotating the dashboard token voids every
    // registration, and with it every refresh. A metadata document client
    // is known while its document still checks out.
    // It must still ask for refresh tokens, too.
    if !known.is_some_and(|known| known.client.refresh) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "this client is no longer registered here; connect again",
        );
    }
    let Some(key) = refresh_key(state) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "remote MCP is unavailable",
        );
    };
    let client = client_binding(client_id, known);
    match state.devices.refresh(presented, &client, &key) {
        devices::Refresh::Issued(device, token, refresh, expires_in) => {
            audit(
                state,
                json!({
                    "by": "remote_mcp", "action": "mcp_token_refreshed", "id": device.id,
                    "client": client, "scope": device.scope, "status": 200,
                }),
            )
            .await;
            Json(json!({
                "access_token": token,
                "token_type": "Bearer",
                "expires_in": expires_in,
                "refresh_token": refresh,
                "scope": device.scope.as_str(),
            }))
            .into_response()
        }
        devices::Refresh::Reused(id) => {
            // A replaced refresh token came back: it leaked, or the client
            // is confused. Either way the device is revoked.
            let removed = state.devices.remove(&id);
            if let Err(error) = &removed {
                tracing::warn!(%error, device = %id, "could not remove a device whose refresh token was reused");
            }
            audit(
                state,
                json!({
                    "by": "remote_mcp", "action": "mcp_refresh_reused", "id": id,
                    "client": client, "removed": removed.is_ok_and(|r| r), "status": 400,
                }),
            )
            .await;
            oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "this refresh token was already used; connect again",
            )
        }
        devices::Refresh::Invalid => {
            audit(
                state,
                json!({
                    "by": "remote_mcp", "action": "mcp_refresh_refused",
                    "client": client, "status": 400,
                }),
            )
            .await;
            oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "unknown, expired, used or revoked refresh token, or another client's",
            )
        }
        devices::Refresh::Storage(message) => {
            tracing::warn!(%message, "dashboard device store failed");
            oauth_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
                "the device store is unavailable; try again",
            )
        }
    }
}

/// Trade an external refresh token (`ter_`) for a new `tex_`/`ter_` pair.
/// The client binding gates it exactly as the device path does; a replay
/// voids the whole family. No scope is returned: external authority is
/// engagement-scoped.
async fn external_refresh_grant(
    state: &AppState,
    presented: &str,
    client_id: &str,
    known: Option<&Known>,
) -> Response {
    // Like the device path: only a client this dashboard still knows and
    // that registered for the refresh grant may refresh. A client that
    // dropped refresh (or an unknown id) is refused before the store.
    if !known.is_some_and(|known| known.client.refresh) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "this client is no longer registered here; connect again",
        );
    }
    let Some(key) = external_refresh_key(state) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "remote MCP is unavailable",
        );
    };
    let client = client_binding(client_id, known);
    match state.external.refresh(presented, &client, &key) {
        external::Refresh::Issued {
            participant_id,
            access_token,
            refresh_token,
            expires_in,
        } => {
            audit(
                state,
                json!({
                    "by": "remote_mcp", "action": "external_token_refreshed",
                    "participant": participant_id, "client": client,
                    "principal": "external", "status": 200,
                }),
            )
            .await;
            Json(json!({
                "access_token": access_token,
                "token_type": "Bearer",
                "expires_in": expires_in,
                "refresh_token": refresh_token,
            }))
            .into_response()
        }
        external::Refresh::Reused => {
            audit(
                state,
                json!({
                    "by": "remote_mcp", "action": "external_refresh_reused",
                    "client": client, "principal": "external", "status": 400,
                }),
            )
            .await;
            oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "this refresh token was already used; connect again",
            )
        }
        external::Refresh::Invalid => {
            audit(
                state,
                json!({
                    "by": "remote_mcp", "action": "external_refresh_refused",
                    "client": client, "principal": "external", "status": 400,
                }),
            )
            .await;
            oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_grant",
                "unknown, expired, used or revoked refresh token, or another client's",
            )
        }
        external::Refresh::Storage(message) => {
            tracing::warn!(%message, "external participant store failed");
            oauth_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
                "the external participant store is unavailable; try again",
            )
        }
    }
}
