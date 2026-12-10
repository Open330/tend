//! Team-only HTTP listener. Its router has no dashboard or host control routes.

mod auth;
mod board;
#[cfg(test)]
mod tests;
mod work;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use rusqlite::Connection;

use super::{TeamError, TeamResult};
use crate::dashboard::oidc;

pub struct Config<'a> {
    pub bind: SocketAddr,
    pub public_url: &'a str,
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub client_secret_env: Option<&'a str>,
    pub owner_subject: &'a str,
    pub database: &'a Path,
}

#[derive(Clone)]
struct AppState {
    auth: Arc<auth::Auth>,
    db: Arc<Mutex<Connection>>,
    origin: String,
    owner_subject: String,
}

impl AppState {
    async fn db<T: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Connection) -> TeamResult<T> + Send + 'static,
    ) -> Result<T, HttpError> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = db.lock().map_err(|_| HttpError::Unavailable)?;
            task(&mut conn).map_err(HttpError::from)
        })
        .await
        .map_err(|_| HttpError::Unavailable)?
    }
}

#[derive(Debug)]
enum HttpError {
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    Invalid(&'static str),
    Unavailable,
}

impl From<TeamError> for HttpError {
    fn from(error: TeamError) -> Self {
        match error {
            TeamError::Forbidden => Self::Forbidden,
            TeamError::NotFound => Self::NotFound,
            TeamError::Conflict => Self::Conflict,
            TeamError::Invalid(message) => Self::Invalid(message),
            TeamError::Storage(error) => {
                tracing::warn!(%error, "team database operation failed");
                Self::Unavailable
            }
        }
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "Sign in to Tend Team."),
            Self::Forbidden => (StatusCode::FORBIDDEN, "Team access denied."),
            Self::NotFound => (StatusCode::NOT_FOUND, "Team record not found."),
            Self::Conflict => (StatusCode::CONFLICT, "Conflicting team record."),
            Self::Invalid(message) => (StatusCode::BAD_REQUEST, message),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "Team service unavailable."),
        }
        .into_response()
    }
}

pub async fn serve(config: Config<'_>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if !config.bind.ip().is_loopback() {
        return Err("team service must bind to loopback; use a TLS reverse proxy".into());
    }
    if config.owner_subject.trim().is_empty() {
        return Err("team service requires an initial owner subject".into());
    }
    let auth = auth::Auth::new(
        config.public_url,
        config.issuer,
        config.client_id,
        config.client_secret_env,
    )?;
    let origin = oidc::origin(config.public_url);
    prepare_database(config.database)?;
    let state = AppState {
        auth: Arc::new(auth),
        db: Arc::new(Mutex::new(super::open(config.database)?)),
        origin,
        owner_subject: config.owner_subject.to_owned(),
    };
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    axum::serve(listener, router(state)).await?;
    Ok(())
}

fn prepare_database(path: &Path) -> std::io::Result<()> {
    // SQLite cannot set the initial file mode itself. The service operator
    // provides the containing private data directory.
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let metadata = options.open(path)?.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "team database must be a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "team database must be owner-only",
            ));
        }
    }
    Ok(())
}

fn router(state: AppState) -> Router {
    Router::new()
        .merge(auth::routes())
        .merge(board::routes())
        .merge(work::routes())
        .layer(DefaultBodyLimit::max(24 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            request_policy,
        ))
        .with_state(state)
}

async fn request_policy(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let cli_route = request.uri().path().starts_with("/api/cli/");
    let permitted = host.is_some_and(|host| oidc::matches_host(&state.origin, host))
        && if cli_route {
            !headers.contains_key(header::ORIGIN) && !headers.contains_key(header::COOKIE)
        } else {
            request.method().is_safe() || origin == Some(state.origin.as_str())
        };
    let mut response = if permitted {
        next.run(request).await
    } else {
        HttpError::Forbidden.into_response()
    };
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"),
    ] {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    response
        .headers_mut()
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    response
}
