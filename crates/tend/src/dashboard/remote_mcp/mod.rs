//! Remote MCP: a cloud agent host (a `ChatGPT` or `Claude.ai` custom
//! connector, any MCP client that speaks Streamable HTTP and OAuth 2.1) can
//! read Tend's decisions, answer them, and — when the operator grants it —
//! start new work.
//!
//! Off unless `[dashboard] remote_mcp = true` (`docs/REMOTE_MCP.md`); when
//! off none of these routes exist.
//!
//! # No new authority
//!
//! A remote MCP client **is a paired device**. The OAuth flow is device
//! pairing behind an OAuth face:
//!
//! 1. The client registers itself (`POST /oauth/register`, RFC 7591). Its
//!    `client_id` is self-describing (name and redirect URIs) and signed
//!    with a key derived from the dashboard token, so nothing is stored and
//!    a restart keeps it valid; rotating the token voids every one.
//!    Or its `client_id` is an `https` URL on an allowed host whose
//!    metadata document describes it (CIMD, [`cimd`]): nothing registered.
//! 2. The person's browser opens `GET /oauth/authorize` (PKCE `S256`
//!    required). tendd opens a device pairing request for the client
//!    (platform `mcp`, named after the client and its redirect host) and
//!    shows its user code. Nothing is granted yet.
//! 3. An operator approves that code in the dashboard (**Access ▸ Pair a
//!    device**), exactly as for a phone, granting `read`, `decide` or
//!    `operate` up to what the client asked.
//! 4. The authorize page, polling `GET /oauth/authorize/wait`, collects the
//!    device token, keeps it behind a one-time authorization code (60 s)
//!    and sends the browser back to the client's redirect URI.
//! 5. The client exchanges code and PKCE verifier at `POST /oauth/token` for
//!    the device token (`tdv_…`), once. An unexchanged code's device is
//!    removed when the code expires, and a wrong verifier burns both.
//!
//! 6. A client registered for the `refresh_token` grant also gets a
//!    rotating refresh token, and its device token then lasts an hour; a
//!    refresh replaces both for the same device, scope and approval, and
//!    never outlives the device (`devices::refresh`).
//!
//! The access token is the device token: `POST /mcp` authenticates it like
//! any device route, every tool is one call to an existing device route
//! made with that same token (see [`tools`]), and removing the device in
//! **Access** revokes it. No operator route, raw pane input, Fleet command
//! or secret is reachable. The one way text reaches an agent is a
//! follow-up (`send_followup`, only with `[dashboard]
//! allow_session_followup`): queued for the one named live session and
//! delivered by its host's collaboration mailbox when that session is idle
//! (`devices::followup`). Every tool call is an audit line (device, approver,
//! tool, target and status, never a body), and calls are rate-limited per
//! device.
//!
//! # Endpoints
//!
//! | Route | What |
//! | --- | --- |
//! | `GET /.well-known/oauth-protected-resource[/mcp]` | RFC 9728 metadata |
//! | `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata (`/.well-known/openid-configuration` is deliberately 404) |
//! | `POST /oauth/register` | dynamic client registration (public, or confidential with a derived secret) |
//! | `GET /oauth/authorize` | starts a pairing request, shows its code |
//! | `GET /oauth/authorize/wait` | the waiting page; redirects once approved |
//! | `POST /oauth/token` | `authorization_code` + PKCE → the device token; `refresh_token` |
//! | `POST /mcp` | MCP JSON-RPC (Streamable HTTP, JSON responses only; 2025-06-18 `initialize` or stateless 2026-07-28) |

mod cimd;
mod compact;
mod oauth;
#[cfg(test)]
mod tests;
mod tools;

use crate::dashboard::devices::Scope;
use crate::dashboard::server::AppState;
use axum::{
    extract::DefaultBodyLimit,
    http::{header, HeaderValue},
    middleware,
    response::Response,
    routing::{get, post},
    Router,
};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a pairing request started by `/oauth/authorize` waits.
const REQUEST_TTL: Duration = Duration::from_secs(10 * 60);
/// How long an authorization code lives before its device is removed.
const CODE_TTL: Duration = Duration::from_secs(60);
/// Registrations accepted per [`REGISTRATION_WINDOW`], from anyone.
const MAX_REGISTRATIONS: usize = 20;
const REGISTRATION_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Tool calls per device per minute.
pub(in crate::dashboard) const MAX_CALLS_PER_MINUTE: usize = 600;
/// Authorization requests waiting at once (the device registry caps its
/// own pending requests too).
const MAX_PENDING: usize = 16;

/// A pairing request opened by `/oauth/authorize`, keyed by the secret its
/// waiting page holds.
struct Pending {
    request_hash: [u8; 32],
    device_code: String,
    user_code: String,
    client_id: String,
    /// The client and how it authenticates ([`oauth::client_binding`]).
    binding: String,
    client_name: String,
    /// What the waiting page shows: the metadata document's host for a
    /// document client (`verified`), else the redirect URI's host.
    host: String,
    verified: bool,
    redirect_uri: String,
    /// Whether `/authorize` named the redirect URI (the exchange must then
    /// repeat it, RFC 6749 §4.1.3).
    redirect_given: bool,
    challenge: String,
    state: Option<String>,
    scope: Scope,
    expires: Instant,
    /// A waiting page is polling the device registry for this request now:
    /// another poll of the same request waits its turn, so two overlapping
    /// polls can never both act on (or drop) one approval.
    polling: bool,
}

/// A device token waiting for its client to exchange the code.
struct Code {
    hash: [u8; 32],
    token: String,
    device_id: String,
    client_id: String,
    binding: String,
    redirect_uri: String,
    redirect_given: bool,
    challenge: String,
    scope: Scope,
    created_at: i64,
    expires: Instant,
    /// Set when the authorization was approved as an **external
    /// participant**, not a device: the approval *intent* (the name and kind
    /// the owner chose). The participant and its `tex_`/`ter_` credential are
    /// minted only when the client exchanges this code, so an unexchanged code
    /// leaves no participant behind — a restart drops the in-memory code and
    /// nothing durable was written. `token`/`device_id`/`scope` are then
    /// placeholders (no device exists); the external principal path never
    /// touches them.
    external: Option<ExternalCode>,
}

/// The external approval a one-time code carries: what the owner approved,
/// pending the client's exchange. `principal=external` is bound here (and in
/// the credential minted at exchange), so a device token never comes out of
/// an external code and vice versa. Nothing durable exists until exchange.
struct ExternalCode {
    participant_name: String,
    participant_kind: crate::dashboard::external::ParticipantKind,
}

#[derive(Default)]
struct Inner {
    pending: Vec<Pending>,
    codes: Vec<Code>,
    registrations: VecDeque<Instant>,
    calls: HashMap<String, VecDeque<Instant>>,
}

/// Devices to remove behind codes no client exchanged. An external code
/// holds no device and now mints nothing until exchange, so an unexchanged
/// external code needs no cleanup — dropping it is enough.
#[derive(Default)]
struct Pruned {
    devices: Vec<String>,
}

/// The OAuth flow's short-lived state. Nothing here outlives a restart: a
/// request or code in flight then simply starts again.
#[derive(Default)]
pub(in crate::dashboard) struct RemoteMcp {
    inner: Mutex<Inner>,
    /// Fetched client metadata documents and JWKS, and assertion ids seen.
    cimd: cimd::Cache,
}

impl RemoteMcp {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Drop expired requests and codes, handing back the devices behind
    /// expired codes for the caller to remove — a device minted at approval
    /// but never exchanged should not linger. An expired external code mints
    /// nothing (its participant is created only at exchange), so it just
    /// drops.
    fn prune(&self) -> Pruned {
        let now = Instant::now();
        let mut inner = self.inner();
        inner.pending.retain(|pending| pending.expires > now);
        let mut pruned = Pruned::default();
        inner.codes.retain(|code| {
            let keep = code.expires > now;
            if !keep && code.external.is_none() {
                pruned.devices.push(code.device_id.clone());
            }
            keep
        });
        pruned
    }

    /// Count one registration; `false` past [`MAX_REGISTRATIONS`].
    fn allow_registration(&self) -> bool {
        let now = Instant::now();
        let mut inner = self.inner();
        while inner
            .registrations
            .front()
            .is_some_and(|at| now.duration_since(*at) >= REGISTRATION_WINDOW)
        {
            inner.registrations.pop_front();
        }
        if inner.registrations.len() >= MAX_REGISTRATIONS {
            return false;
        }
        inner.registrations.push_back(now);
        true
    }

    /// Count one tool call by this device; `false` past
    /// [`MAX_CALLS_PER_MINUTE`].
    fn allow_call(&self, device: &str) -> bool {
        let now = Instant::now();
        let mut inner = self.inner();
        inner.calls.retain(|_, calls| {
            calls
                .back()
                .is_some_and(|at| now.duration_since(*at) < Duration::from_secs(60))
        });
        let calls = inner.calls.entry(device.to_owned()).or_default();
        while calls
            .front()
            .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60))
        {
            calls.pop_front();
        }
        if calls.len() >= MAX_CALLS_PER_MINUTE {
            return false;
        }
        calls.push_back(now);
        true
    }
}

async fn no_store(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

/// The routes, or none when `remote_mcp` is off.
pub(in crate::dashboard) fn routes(state: &AppState) -> Router<AppState> {
    if state.config.remote_mcp_origin.is_none() {
        return Router::new();
    }
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(oauth::resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::server_metadata),
        )
        // No `/.well-known/openid-configuration`: this is not an OpenID
        // provider (no ID tokens, no JWKS). ChatGPT reads that document when
        // it exists and refused the connector while it was the RFC 8414
        // document under an OpenID name; a 404 is what working servers send.
        .route(
            "/oauth/register",
            post(oauth::register).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route("/oauth/authorize", get(oauth::authorize))
        .route("/oauth/authorize/wait", get(oauth::wait))
        .route(
            "/oauth/token",
            post(oauth::token).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route(
            "/mcp",
            post(tools::mcp)
                .get(tools::get_mcp)
                .delete(tools::no_stream)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .layer(middleware::map_response(no_store))
}
