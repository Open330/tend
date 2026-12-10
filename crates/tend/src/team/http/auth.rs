//! Team sign-in through the team service's own `OpenID` Connect client.
//!
//! The browser runs the authorization-code flow (PKCE S256, `state`,
//! `nonce`) against the configured issuer and comes back with a team
//! session cookie. That session identifies a Tend team user: the verified
//! `(issuer, subject)` mapped to an internal `user_id`
//! ([`membership::sign_in`]). It authorizes nothing by itself. Every team
//! endpoint still checks workspace membership, so removing a member takes
//! effect on their next request whatever the session's age.
//!
//! This is deliberately a separate credential from the local dashboard's:
//! its own OIDC registration and callback URI, its own cookie names and its
//! own in-memory session store. A dashboard operator or viewer session is
//! never consulted here, and a team session never reaches the dashboard.
//! The provider plumbing (discovery, URL validation, cookie parsing, ID
//! token checks) is shared with the dashboard through [`oidc`].
//!
//! Nothing secret leaves this module: subjects and emails are not logged,
//! errors say what failed without echoing provider responses, and every
//! `/auth/*` response is `no-store` with `no-referrer`, so the callback's
//! code and state never reach a cache or a `Referer`.

use super::{AppState, HttpError};
use crate::dashboard::oidc;
use crate::team::membership::{self, OidcIdentity, VerifiedEmail};
use axum::{
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Router,
};
use openidconnect::{
    core::CoreAuthenticationFlow, AuthorizationCode, CsrfToken, EmptyAdditionalClaims, Nonce,
    PkceCodeChallenge, PkceCodeVerifier, Scope, TokenResponse,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

/// Absolute session lifetime. Membership is re-checked per request, so this
/// only bounds how long a signed-in identity is trusted without the provider.
const SESSION_TTL: Duration = Duration::from_secs(8 * 3600);
/// Time from leaving for the provider to coming back.
const LOGIN_TTL: Duration = Duration::from_secs(300);
const MAX_SESSIONS: usize = 1024;
/// One account cannot crowd others out of the session store.
const MAX_SESSIONS_PER_USER: usize = 8;
const MAX_PENDING_LOGINS: usize = 64;
/// Concurrent provider round trips (discovery and code exchange).
const LOGIN_SLOTS: usize = 4;
const MAX_CODE_BYTES: usize = 4096;
const MAX_STATE_BYTES: usize = 256;
/// Fixed: the team web app has one entry point, so there is no caller-chosen
/// redirect to validate.
const SIGNED_IN_REDIRECT: &str = "/";

/// `/auth/*` serves only redirects and short error pages.
const AUTH_CSP: &str =
    "default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

type Failure = (StatusCode, &'static str);

/// A signed-in team user. Carries the verified identity it was issued for;
/// authorization comes from membership, not from this value.
#[derive(Debug, Clone)]
pub(super) struct Session {
    pub(super) user_id: String,
    pub(super) issuer: String,
    pub(super) subject: String,
    /// Present only when the provider marked it verified.
    pub(super) email: Option<VerifiedEmail>,
    expires: Instant,
}

struct PendingLogin {
    /// Binds the flow to the browser that started it.
    browser: String,
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    expires: Instant,
}

#[derive(Default)]
struct Registry {
    sessions: HashMap<String, Session>,
    logins: HashMap<String, PendingLogin>,
}

impl Registry {
    fn prune(&mut self, now: Instant) {
        self.sessions.retain(|_, session| session.expires > now);
        self.logins.retain(|_, login| login.expires > now);
    }
}

/// Team sign-in state. A std mutex, never held across `.await`, keeps
/// [`session`] synchronous for handlers and middleware.
pub(super) struct Auth {
    issuer: String,
    origin: String,
    secure: bool,
    provider: oidc::Provider,
    registry: Mutex<Registry>,
    login_slots: Semaphore,
}

impl Auth {
    /// `public_url` is the team service's own origin; the provider must allow
    /// `{public_url}/auth/callback`. HTTPS is required except on loopback.
    pub(super) fn new(
        public_url: &str,
        issuer: &str,
        client_id: &str,
        client_secret_env: Option<&str>,
    ) -> Result<Self, String> {
        oidc::validate_provider(public_url, issuer, client_id, client_secret_env)?;
        let origin = oidc::origin(public_url);
        Ok(Self {
            issuer: issuer.to_owned(),
            provider: oidc::Provider::new(
                issuer,
                client_id,
                client_secret_env,
                format!("{origin}/auth/callback"),
            ),
            secure: oidc::is_https(public_url),
            origin,
            registry: Mutex::new(Registry::default()),
            login_slots: Semaphore::new(LOGIN_SLOTS),
        })
    }

    /// `(session, login flow)` cookie names. `__Host-` pins them to this
    /// exact origin over HTTPS; plain-HTTP loopback gets obviously-dev
    /// names. None of them collide with the dashboard's `tend-op*` cookies.
    fn cookie_names(&self) -> (&'static str, &'static str) {
        if self.secure {
            ("__Host-tend-team", "__Host-tend-team-login")
        } else {
            ("tend-team-dev", "tend-team-login-dev")
        }
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        // Entries are inserted whole, so a panic elsewhere cannot leave one
        // half written.
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The live session named by this request's team cookie.
    pub(super) fn session(&self, headers: &HeaderMap) -> Option<Session> {
        let secret = oidc::cookie(headers, self.cookie_names().0)?;
        let mut registry = self.registry();
        let session = registry.sessions.get(&secret)?;
        if session.expires > Instant::now() {
            return Some(session.clone());
        }
        registry.sessions.remove(&secret);
        None
    }

    fn cookie(&self, response: &mut Response, session: bool, value: &str, max_age: Duration) {
        let (session_name, flow_name) = self.cookie_names();
        // Lax permits the provider's top-level callback and the redirect to
        // the board. Browser writes also require the exact team Origin.
        let name = if session { session_name } else { flow_name };
        let secure = if self.secure { "; Secure" } else { "" };
        let text = format!(
            "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
            max_age.as_secs()
        );
        response
            .headers_mut()
            .append(header::SET_COOKIE, text.parse().expect("generated cookie"));
    }

    /// Start the flow: remember `state` → (browser, nonce, PKCE verifier)
    /// and send the browser to the provider.
    async fn begin(&self) -> Result<Response, Failure> {
        let _permit = self
            .login_slots
            .try_acquire()
            .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "sign-in is busy; try again"))?;
        let (client, _) = self
            .provider
            .client::<EmptyAdditionalClaims>()
            .await
            .map_err(|()| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the sign-in provider is unavailable",
                )
            })?;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, csrf, nonce) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .add_scope(Scope::new("email".into()))
            .add_extra_param("prompt", "select_account")
            .set_pkce_challenge(challenge)
            .url();
        let browser = oidc::random_secret();
        {
            let mut registry = self.registry();
            let now = Instant::now();
            registry.prune(now);
            if registry.logins.len() >= MAX_PENDING_LOGINS {
                return Err((StatusCode::TOO_MANY_REQUESTS, "too many pending sign-ins"));
            }
            registry.logins.insert(
                csrf.secret().clone(),
                PendingLogin {
                    browser: browser.clone(),
                    nonce,
                    verifier,
                    expires: now + LOGIN_TTL,
                },
            );
        }
        let mut response = Redirect::to(url.as_str()).into_response();
        self.cookie(&mut response, false, &browser, LOGIN_TTL);
        Ok(response)
    }

    /// Finish the flow: consume the pending login, exchange the code, verify
    /// the ID token and map the identity to a team user.
    async fn complete(
        &self,
        db: &Arc<Mutex<rusqlite::Connection>>,
        headers: &HeaderMap,
        query: CallbackQuery,
    ) -> Result<Response, Failure> {
        let (Some(code), Some(flow_state)) = (query.code, query.state) else {
            return Err((StatusCode::UNAUTHORIZED, "sign-in was cancelled or refused"));
        };
        if code.is_empty() || code.len() > MAX_CODE_BYTES || flow_state.len() > MAX_STATE_BYTES {
            return Err((StatusCode::BAD_REQUEST, "invalid sign-in response"));
        }
        let browser = oidc::cookie(headers, self.cookie_names().1)
            .ok_or((StatusCode::UNAUTHORIZED, "sign-in expired; start again"))?;
        let _permit = self
            .login_slots
            .try_acquire()
            .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "sign-in is busy; try again"))?;
        // A state value is single-use whether or not the exchange succeeds.
        let pending = {
            let mut registry = self.registry();
            let valid = registry.logins.get(&flow_state).is_some_and(|flow| {
                flow.expires > Instant::now()
                    && bool::from(flow.browser.as_bytes().ct_eq(browser.as_bytes()))
            });
            if !valid {
                return Err((StatusCode::UNAUTHORIZED, "invalid sign-in state"));
            }
            registry.logins.remove(&flow_state).expect("checked flow")
        };
        let verified = self.verify(&code, &pending).await?;

        let db = Arc::clone(db);
        let identity = verified.clone();
        let user_id = tokio::task::spawn_blocking(move || {
            let mut conn = db.lock().unwrap_or_else(PoisonError::into_inner);
            membership::sign_in(
                &mut conn,
                &OidcIdentity {
                    issuer: &identity.issuer,
                    subject: &identity.subject,
                    email: identity.email.clone(),
                },
                time::OffsetDateTime::now_utc(),
            )
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;

        tracing::info!(%user_id, "team account signed in");
        let secret = self.start_session(
            headers,
            Session {
                user_id,
                issuer: verified.issuer,
                subject: verified.subject,
                email: verified.email,
                expires: Instant::now() + SESSION_TTL,
            },
        );
        let mut response = Redirect::to(SIGNED_IN_REDIRECT).into_response();
        self.cookie(&mut response, false, "", Duration::ZERO);
        self.cookie(&mut response, true, &secret, SESSION_TTL);
        Ok(response)
    }

    async fn verify(&self, code: &str, flow: &PendingLogin) -> Result<Verified, Failure> {
        const INVALID: Failure = (StatusCode::UNAUTHORIZED, "sign-in verification failed");
        let (client, http) = self
            .provider
            .client::<EmptyAdditionalClaims>()
            .await
            .map_err(|()| INVALID)?;
        let tokens = client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|_| INVALID)?
            .set_pkce_verifier(PkceCodeVerifier::new(flow.verifier.secret().clone()))
            .request_async(&http)
            .await
            .map_err(|_| INVALID)?;
        let token = tokens.id_token().ok_or(INVALID)?;
        let verifier = client.id_token_verifier();
        // Signature, issuer, audience, expiry and nonce.
        let claims = token.claims(&verifier, &flow.nonce).map_err(|_| INVALID)?;
        oidc::check_access_token_hash(&tokens, token, claims.access_token_hash(), &verifier)
            .map_err(|()| INVALID)?;
        let issuer = claims.issuer().as_str();
        // Discovery already pins the issuer; refuse a mismatch outright so
        // users are only ever keyed by the configured issuer.
        if issuer != self.issuer {
            return Err(INVALID);
        }
        let subject = claims.subject().as_str();
        if subject.is_empty() || subject.len() > 255 || subject.chars().any(char::is_control) {
            return Err(INVALID);
        }
        Ok(Verified {
            issuer: issuer.to_owned(),
            subject: subject.to_owned(),
            email: VerifiedEmail::from_claims(
                claims.email().map(|email| email.as_str()),
                claims.email_verified(),
            ),
        })
    }

    fn start_session(&self, headers: &HeaderMap, session: Session) -> String {
        let secret = oidc::random_secret();
        let mut registry = self.registry();
        registry.prune(Instant::now());
        // Replace this browser's previous session rather than keeping a
        // fixation target alive next to the new one.
        if let Some(previous) = oidc::cookie(headers, self.cookie_names().0) {
            registry.sessions.remove(&previous);
        }
        evict_oldest(&mut registry.sessions, MAX_SESSIONS_PER_USER, |other| {
            other.user_id == session.user_id
        });
        evict_oldest(&mut registry.sessions, MAX_SESSIONS, |_| true);
        registry.sessions.insert(secret.clone(), session);
        secret
    }

    fn logout(&self, headers: &HeaderMap) -> Response {
        // Sign-out must originate from the team web app.
        let same_origin = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            == Some(self.origin.as_str());
        if !same_origin {
            return plain_error(
                headers,
                (StatusCode::FORBIDDEN, "same-origin request required"),
            );
        }
        if let Some(secret) = oidc::cookie(headers, self.cookie_names().0) {
            self.registry().sessions.remove(&secret);
        }
        let mut response = Redirect::to(SIGNED_IN_REDIRECT).into_response();
        self.cookie(&mut response, true, "", Duration::ZERO);
        response
    }
}

const UNAVAILABLE: Failure = (
    StatusCode::SERVICE_UNAVAILABLE,
    "team storage is unavailable; try again",
);

/// Make room for one more session matching `filter` by dropping the ones
/// that expire first.
fn evict_oldest(
    sessions: &mut HashMap<String, Session>,
    limit: usize,
    filter: impl Fn(&Session) -> bool,
) {
    loop {
        let matching = || sessions.iter().filter(|(_, session)| filter(session));
        if matching().count() < limit {
            return;
        }
        let oldest = matching()
            .min_by_key(|(_, session)| session.expires)
            .map(|(key, _)| key.clone())
            .expect("at least `limit` sessions");
        sessions.remove(&oldest);
    }
}

#[derive(Clone)]
struct Verified {
    issuer: String,
    subject: String,
    email: Option<VerifiedEmail>,
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

/// The signed-in team user for this request, or
/// [`HttpError::Unauthorized`].
pub(super) fn session(headers: &HeaderMap, state: &AppState) -> Result<Session, HttpError> {
    state.auth.session(headers).ok_or(HttpError::Unauthorized)
}

/// `GET /auth/login`, `GET /auth/callback`, `POST /auth/logout`. Mounted
/// outside any session requirement: this is how a browser gets one.
pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route(
            "/auth/logout",
            post(logout).layer(DefaultBodyLimit::max(1024)),
        )
        .layer(middleware::from_fn(security_headers))
}

async fn login(State(state): State<AppState>, headers: HeaderMap) -> Response {
    state
        .auth
        .begin()
        .await
        .unwrap_or_else(|failure| plain_error(&headers, failure))
}

async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> Response {
    state
        .auth
        .complete(&state.db, &headers, query)
        .await
        .unwrap_or_else(|failure| plain_error(&headers, failure))
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    state.auth.logout(&headers)
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", AUTH_CSP),
    ] {
        response.headers_mut().insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    response
}

/// A short page for browsers following the redirect chain, plain text
/// otherwise. The message is always one of this module's constants.
fn plain_error(headers: &HeaderMap, (status, message): Failure) -> Response {
    let wants_html = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"));
    if !wants_html {
        return (status, message).into_response();
    }
    let body = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Sign-in failed · Tend team</title><main><h1>Sign-in could not be completed</h1><p>{}.</p><p><a href=\"/auth/login\">Sign in again</a></p></main></html>",
        message.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    );
    (status, Html(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::oidc::testing::{provider, signed_token};
    use serde_json::{json, Value};
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };

    const PUBLIC: &str = "https://team.example.com";

    fn db() -> Arc<Mutex<rusqlite::Connection>> {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        membership::init(&conn).unwrap();
        Arc::new(Mutex::new(conn))
    }

    fn set_cookie<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|value| value.starts_with(&format!("{name}=")))
    }

    fn pair(set_cookie: &str) -> String {
        set_cookie.split(';').next().unwrap().to_owned()
    }

    fn with_cookie(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        headers
    }

    struct Flow {
        browser: String,
        state: String,
        nonce: String,
        authorize: url::Url,
    }

    async fn begin(auth: &Auth) -> Flow {
        let response = auth.begin().await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let authorize =
            url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let query: HashMap<_, _> = authorize.query_pairs().into_owned().collect();
        let flow = set_cookie(&response, "__Host-tend-team-login").unwrap();
        for attribute in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/"] {
            assert!(flow.contains(attribute), "{flow}");
        }
        Flow {
            browser: pair(flow),
            state: query["state"].clone(),
            nonce: query["nonce"].clone(),
            authorize,
        }
    }

    fn claims(provider: &MockServer, nonce: &str, subject: &str, verified: bool) -> Value {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        json!({"iss":provider.uri(), "sub":subject, "aud":"tend-team", "iat":now, "exp":now+300,
               "nonce":nonce, "email":"Dev@Example.com", "email_verified":verified})
    }

    async fn mount_token(provider: &MockServer, claims: &Value) {
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"access_token":"test-access", "token_type":"Bearer", "id_token":signed_token(claims)}),
            ))
            .up_to_n_times(1)
            .mount(provider)
            .await;
    }

    fn callback_query(flow: &Flow) -> CallbackQuery {
        CallbackQuery {
            code: Some("test-code".into()),
            state: Some(flow.state.clone()),
        }
    }

    fn auth(provider: &MockServer) -> Auth {
        Auth::new(PUBLIC, &provider.uri(), "tend-team", None).unwrap()
    }

    #[test]
    fn configuration_requires_https_except_loopback() {
        assert!(Auth::new(
            "http://team.example.com",
            "https://id.example.com",
            "c",
            None
        )
        .is_err());
        assert!(Auth::new(PUBLIC, "http://id.example.com", "c", None).is_err());
        assert!(Auth::new(
            "https://team.example.com/app",
            "https://id.example.com",
            "c",
            None
        )
        .is_err());
        assert!(Auth::new(PUBLIC, "https://id.example.com", " ", None).is_err());
        assert!(Auth::new(PUBLIC, "https://id.example.com", "c", Some("bad name")).is_err());
        let dev = Auth::new("http://127.0.0.1:7979", "https://id.example.com", "c", None).unwrap();
        assert_eq!(dev.cookie_names(), ("tend-team-dev", "tend-team-login-dev"));
        assert_eq!(dev.origin, "http://127.0.0.1:7979");
    }

    #[tokio::test]
    async fn signs_in_maps_the_user_and_signs_out() {
        let provider = provider().await;
        let auth = auth(&provider);
        let db = db();
        let flow = begin(&auth).await;
        let query: HashMap<_, _> = flow.authorize.query_pairs().into_owned().collect();
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["redirect_uri"], format!("{PUBLIC}/auth/callback"));
        assert!(query["scope"].split(' ').any(|scope| scope == "email"));

        mount_token(
            &provider,
            &claims(&provider, &flow.nonce, "dev-subject", true),
        )
        .await;
        let response = auth
            .complete(&db, &with_cookie(&flow.browser), callback_query(&flow))
            .await
            .unwrap();
        assert_eq!(response.headers()[header::LOCATION], "/");
        assert!(set_cookie(&response, "__Host-tend-team-login")
            .unwrap()
            .contains("Max-Age=0"));
        let issued = set_cookie(&response, "__Host-tend-team").unwrap();
        for attribute in ["HttpOnly", "Secure", "SameSite=Lax", "Path=/"] {
            assert!(issued.contains(attribute), "{issued}");
        }
        let cookie = pair(issued);
        let headers = with_cookie(&cookie);

        // PKCE: the verifier sent at exchange matches the challenge.
        let requests = provider.received_requests().await.unwrap();
        let exchange = requests.iter().find(|r| r.url.path() == "/token").unwrap();
        let form: HashMap<_, _> = url::form_urlencoded::parse(&exchange.body)
            .into_owned()
            .collect();
        let verifier = PkceCodeVerifier::new(form["code_verifier"].clone());
        assert_eq!(
            PkceCodeChallenge::from_code_verifier_sha256(&verifier).as_str(),
            query["code_challenge"]
        );

        let session = auth.session(&headers).unwrap();
        assert_eq!(session.subject, "dev-subject");
        assert_eq!(session.issuer, provider.uri());
        assert_eq!(session.email.as_ref().unwrap().as_str(), "dev@example.com");
        let stored: String = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT user_id FROM team_users WHERE subject = 'dev-subject'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(session.user_id, stored);

        // The state was single-use.
        assert_eq!(
            auth.complete(&db, &with_cookie(&flow.browser), callback_query(&flow))
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );

        // A dashboard operator cookie with the same value is not a team session.
        let secret = cookie.split_once('=').unwrap().1;
        assert!(auth
            .session(&with_cookie(&format!("__Host-tend-op={secret}")))
            .is_none());

        let mut cross = headers.clone();
        cross.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        assert_eq!(auth.logout(&cross).status(), StatusCode::FORBIDDEN);
        assert!(auth.session(&headers).is_some());
        let mut same = headers.clone();
        same.insert(header::ORIGIN, PUBLIC.parse().unwrap());
        let out = auth.logout(&same);
        assert_eq!(out.status(), StatusCode::SEE_OTHER);
        assert!(set_cookie(&out, "__Host-tend-team")
            .unwrap()
            .contains("Max-Age=0"));
        assert!(auth.session(&headers).is_none());
    }

    #[tokio::test]
    async fn unverified_email_signs_in_without_an_email() {
        let provider = provider().await;
        let auth = auth(&provider);
        let db = db();
        let flow = begin(&auth).await;
        mount_token(
            &provider,
            &claims(&provider, &flow.nonce, "unverified", false),
        )
        .await;
        let response = auth
            .complete(&db, &with_cookie(&flow.browser), callback_query(&flow))
            .await
            .unwrap();
        let cookie = pair(set_cookie(&response, "__Host-tend-team").unwrap());
        let session = auth.session(&with_cookie(&cookie)).unwrap();
        assert!(session.email.is_none());
        let stored: Option<String> = db
            .lock()
            .unwrap()
            .query_row("SELECT email FROM team_users", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, None);
    }

    #[tokio::test]
    async fn refuses_another_browser_a_wrong_nonce_and_a_missing_flow() {
        let provider = provider().await;
        let auth = auth(&provider);
        let db = db();

        let flow = begin(&auth).await;
        let other = with_cookie("__Host-tend-team-login=someone-else");
        assert_eq!(
            auth.complete(&db, &other, callback_query(&flow))
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
        // A mismatched browser leaves the flow to its owner, whose wrong
        // nonce then fails verification and burns it.
        mount_token(&provider, &claims(&provider, "not-the-nonce", "x", true)).await;
        assert_eq!(
            auth.complete(&db, &with_cookie(&flow.browser), callback_query(&flow))
                .await
                .unwrap_err(),
            (StatusCode::UNAUTHORIZED, "sign-in verification failed")
        );
        assert!(auth.registry().sessions.is_empty());
        let users: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM team_users", [], |row| row.get(0))
            .unwrap();
        assert_eq!(users, 0);

        let cancelled = CallbackQuery {
            code: None,
            state: Some(flow.state.clone()),
        };
        assert_eq!(
            auth.complete(&db, &with_cookie(&flow.browser), cancelled)
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
        let oversized = CallbackQuery {
            code: Some("x".repeat(MAX_CODE_BYTES + 1)),
            state: Some(flow.state),
        };
        assert_eq!(
            auth.complete(&db, &with_cookie(&flow.browser), oversized)
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            auth.complete(&db, &HeaderMap::new(), callback_query(&begin(&auth).await))
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn sessions_expire_and_are_capped_per_user() {
        let auth = Auth::new(PUBLIC, "https://id.example.com", "c", None).unwrap();
        let make = |user: &str, ttl: Duration| Session {
            user_id: user.into(),
            issuer: "https://id.example.com".into(),
            subject: user.into(),
            email: None,
            expires: Instant::now() + ttl,
        };
        let first = auth.start_session(&HeaderMap::new(), make("a", SESSION_TTL));
        for _ in 1..MAX_SESSIONS_PER_USER + 3 {
            auth.start_session(&HeaderMap::new(), make("a", SESSION_TTL));
        }
        auth.start_session(&HeaderMap::new(), make("b", SESSION_TTL));
        {
            let registry = auth.registry();
            let of = |user: &str| {
                registry
                    .sessions
                    .values()
                    .filter(|s| s.user_id == user)
                    .count()
            };
            assert_eq!(of("a"), MAX_SESSIONS_PER_USER);
            assert_eq!(of("b"), 1);
        }
        assert!(auth
            .session(&with_cookie(&format!("__Host-tend-team={first}")))
            .is_none());

        // Signing in again from the same browser replaces its session.
        let old = auth.start_session(&HeaderMap::new(), make("c", SESSION_TTL));
        let old_cookie = with_cookie(&format!("__Host-tend-team={old}"));
        let new = auth.start_session(&old_cookie, make("c", SESSION_TTL));
        assert!(auth.session(&old_cookie).is_none());
        assert!(auth
            .session(&with_cookie(&format!("__Host-tend-team={new}")))
            .is_some());

        let expired = auth.start_session(&HeaderMap::new(), make("d", Duration::ZERO));
        assert!(auth
            .session(&with_cookie(&format!("__Host-tend-team={expired}")))
            .is_none());
    }
}
