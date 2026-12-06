//! Static dashboard assets, embedded into the binary at compile time.
//!
//! The frontend is a self-contained vanilla-ES2022 bundle under
//! `src/dashboard/web/` — no transpile, no minification, no build
//! step. `rust-embed` bakes those files into the binary so the daemon
//! has zero filesystem dependencies at runtime.
//!
//! Routes:
//!
//! - `GET /`, `/explore`, `/explore/messages`, `/settings` — the shell (`home.html`)
//! - `GET /workbench`   — the shell too, so the retired workbench's links
//!   (`/workbench#pane=…`) reach its link adapter (`legacy-link.mjs`)
//! - `GET /welcome`     — the landing for visitors asked to sign in (`welcome.html`)
//! - `GET /static/{path}` — any embedded file by relative path
//! - `GET /favicon.ico` — the app icon (`pwa/icon-192.png`)
//!
//! These two routes are intentionally **not** behind the bearer-token
//! middleware. The HTML/JS/CSS payloads are non-sensitive (they hold no
//! data — they only know how to fetch it from `/api/*`); putting them
//! behind auth would prevent the only practical way to bootstrap the
//! token in a browser, since `EventSource` can't set headers either. The
//! token bootstrap path is documented in the JS: `#token=...` in the URL
//! *fragment* (which never reaches the server) → localStorage →
//! `Authorization: Bearer …` on every `/api/*` request thereafter. The
//! `/api/*` routes remain auth-gated, which is the actual data
//! boundary. They are additionally wrapped by a DNS-rebinding `Host`
//! guard in `server.rs`.

use axum::{
    extract::Path,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "src/dashboard/web/"]
struct WebAssets;

/// Build the static asset router. Mount with `.merge()` *outside* the
/// auth layer so HTML/CSS/JS load before the user has stored their
/// token.
pub fn router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        // The dashboard's address opens Home, as Tend for Mac opens on it.
        // A visitor who may read but not operate gets the shell read-only;
        // one whose reads answer 401 is sent to /welcome.
        .route("/", get(home_handler))
        .route("/explore", get(home_handler))
        // Explore → Messages, the collaboration reader (explore-messages.mjs).
        .route("/explore/messages", get(home_handler))
        .route("/settings", get(home_handler))
        // The retired workbench's address: the shell's link adapter maps
        // its fragment (`#pane=…`, `#session=…`, `#message=…`) to Explore
        // or Messages, and anything else to Home.
        .route("/workbench", get(home_handler))
        // The landing (product, docs, sign-in) for a visitor the dashboard
        // asks to authenticate.
        .route("/welcome", get(welcome_handler))
        .route("/static/{*path}", get(static_handler))
        // Browsers, favicon services and connector lists (a remote MCP
        // client's) ask the origin's root for its icon: the app icon.
        .route("/favicon.ico", get(favicon_handler))
}

/// The app icon a `/favicon.ico` request gets (a PNG, labelled as one).
const FAVICON: &str = "pwa/icon-192.png";

async fn favicon_handler(headers: HeaderMap) -> Response {
    conditional(&headers, FAVICON, ASSET_CACHE_CONTROL, || {
        serve_asset(FAVICON)
    })
}

async fn home_handler(headers: HeaderMap) -> Response {
    page_for(&headers, "home.html")
}

async fn welcome_handler(headers: HeaderMap) -> Response {
    page_for(&headers, "welcome.html")
}

/// A page, or `304` when the browser already holds this build's copy.
pub(super) fn page_for(headers: &HeaderMap, path: &str) -> Response {
    conditional(headers, path, ASSET_CACHE_CONTROL, || serve_page(path))
}

async fn static_handler(Path(path): Path<String>, headers: HeaderMap) -> Response {
    // This build's path names exactly these bytes: cache it for good.
    if let Some(file) = current_build_file(&path) {
        return conditional(&headers, file, IMMUTABLE_CACHE_CONTROL, || {
            immutable(serve_asset(file))
        });
    }
    // An unversioned or older build's path: the bytes behind it change
    // with an upgrade, so caches revalidate it against this build.
    let file = unversioned(&path);
    conditional(&headers, file, ASSET_CACHE_CONTROL, || serve_asset(file))
}

/// `no-cache` asks every cache to revalidate with the daemon. It is not
/// enough on its own: a CDN in front of tendd can rewrite it (Cloudflare's
/// Browser Cache TTL turns it into `max-age=14400`), so browsers kept the
/// previous build's `home.mjs` next to the new `home.html` for hours after
/// an upgrade. Pages therefore also link assets under a build-specific
/// path (`serve_page`).
const ASSET_CACHE_CONTROL: &str = "no-cache";

/// `/static/v/<this build>/…` never changes under its URL: a new build
/// links a new path. Browsers and a CDN keep it for a year and do not
/// revalidate, so a warm page view sends no request for its modules.
const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

/// The validator every embedded file's response carries: the build id,
/// which changes with any file or response header contract
/// ([`asset_build_id`]), so a match means the cached copy is this one.
fn build_etag() -> &'static str {
    static ETAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ETAG.get_or_init(|| format!("\"{}\"", asset_build_id()))
}

/// Whether the request's `If-None-Match` names this build (or `*`).
fn matches_build(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|tag| tag.trim().trim_start_matches("W/"))
        .any(|tag| tag == "*" || tag == build_etag())
}

/// The embedded file at `path`: 404 when there is none, `304 Not
/// Modified` (with the headers the full response would carry) when the
/// browser holds this build's copy, else `full()`.
fn conditional(
    headers: &HeaderMap,
    path: &str,
    cache_control: &'static str,
    full: impl FnOnce() -> Response,
) -> Response {
    if WebAssets::get(path).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches_build(headers) {
        return full();
    }
    (
        StatusCode::NOT_MODIFIED,
        [
            (header::ETAG, build_etag()),
            (header::CACHE_CONTROL, cache_control),
            (header::CONTENT_SECURITY_POLICY, policy_for(path)),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
    )
        .into_response()
}

/// The file under `/static/v/<this build>/<file>`; `None` for an
/// unversioned path or another build's.
fn current_build_file(path: &str) -> Option<&str> {
    path.strip_prefix("v/")?
        .strip_prefix(asset_build_id())?
        .strip_prefix('/')
}

/// A successful response for this build's path, marked immutable.
fn immutable(mut response: Response) -> Response {
    if response.status() == StatusCode::OK {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
        );
    }
    response
}

/// Identifies this build's embedded web assets: a digest of every file's
/// content hash and of the headers they are served with, so it changes
/// exactly when any asset or its response contract does. A cache holding
/// `/static/v/<id>/…` for a year, or revalidating a page against it, never
/// keeps an older policy.
fn asset_build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for contract in [
            HOME_POLICY,
            FRAME_POLICY,
            ASSET_CACHE_CONTROL,
            IMMUTABLE_CACHE_CONTROL,
        ] {
            contract.hash(&mut hasher);
        }
        for path in WebAssets::iter() {
            path.hash(&mut hasher);
            if let Some(file) = WebAssets::get(&path) {
                file.metadata.sha256_hash().hash(&mut hasher);
            }
        }
        format!("{:012x}", hasher.finish() & 0xffff_ffff_ffff)
    })
}

/// `/static/v/<build>/home.mjs` is `/static/home.mjs`. Any build id is
/// accepted: a page cached from an older build still loads (current) files.
fn unversioned(path: &str) -> &str {
    path.strip_prefix("v/")
        .and_then(|rest| rest.split_once('/'))
        .map_or(path, |(_, file)| file)
}

/// Serve an HTML page with its `/static/` links moved under this build's
/// path. Relative module imports inside those scripts resolve under the
/// same prefix, so one new build id changes every asset URL the page uses.
/// No dashboard page may be framed by another site.
pub(super) const FRAME_POLICY: &str = "frame-ancestors 'none'";

/// The shell (`home.html`) and `/welcome` are written for a strict policy:
/// their own scripts and styles only, no inline code, no other origin. The
/// share page (`share.html`) and the other static files only get
/// [`FRAME_POLICY`].
pub(super) const HOME_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'";

fn policy_for(path: &str) -> &'static str {
    if matches!(path, "home.html" | "welcome.html") {
        HOME_POLICY
    } else {
        FRAME_POLICY
    }
}

pub(super) fn serve_page(path: &str) -> Response {
    let Some(file) = WebAssets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let html = String::from_utf8_lossy(&file.data)
        .replace("/static/", &format!("/static/v/{}/", asset_build_id()));
    // Every page holds controls (prompts, decisions), so none may be framed
    // by another site: a frame could trick a signed-in operator into a
    // click that carries the page's own Origin and header.
    (
        [
            (header::CONTENT_TYPE, mime_for(path)),
            (header::CACHE_CONTROL, ASSET_CACHE_CONTROL),
            (header::ETAG, build_etag()),
            (header::CONTENT_SECURITY_POLICY, policy_for(path)),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
        html,
    )
        .into_response()
}

pub(super) fn serve_asset(path: &str) -> Response {
    match WebAssets::get(path) {
        Some(file) => {
            let mime = mime_for(path);
            (
                // Framing headers on every asset, not just the canonical
                // pages: `/static/home.html` is the same page as `/home`.
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, ASSET_CACHE_CONTROL),
                    (header::ETAG, build_etag()),
                    (header::CONTENT_SECURITY_POLICY, policy_for(path)),
                    (header::X_FRAME_OPTIONS, "DENY"),
                ],
                file.data.into_owned(),
            )
                .into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Tiny extension → MIME map. Avoids pulling in the `mime_guess` crate
/// for the handful of content types we actually serve.
fn mime_for(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("");
    match ext {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_assets_include_the_pages_and_their_modules() {
        // If these blow up the build will too, but assert here so the
        // intent is documented and a missing file fails one focused
        // test instead of a nebulous binary bloat.
        for page in [
            "home.html",
            "home.mjs",
            "home.css",
            "share.html",
            "share.mjs",
        ] {
            assert!(WebAssets::get(page).is_some(), "missing {page}");
        }
        assert!(WebAssets::get("collaboration-model.mjs").is_some());
        assert!(WebAssets::get("operator-enroll.mjs").is_some());
        assert!(WebAssets::get("operators-admin.mjs").is_some());
        assert!(WebAssets::get("pane-stream.mjs").is_some());
        assert!(WebAssets::get("legacy-link.mjs").is_some());
        assert!(WebAssets::get("landing.mjs").is_some());
        assert!(WebAssets::get("welcome.html").is_some());
        assert!(WebAssets::get("welcome.mjs").is_some());
        assert!(WebAssets::get("sign-in.mjs").is_some());
        assert!(WebAssets::get("landing-film.mjs").is_some());
        assert!(WebAssets::get("landing-frames.mjs").is_some());
        for mac in ["mac-icon", "mac-watch", "mac-inbox"] {
            assert!(
                WebAssets::get(&format!("landing/{mac}.webp")).is_some(),
                "missing {mac}"
            );
        }
        assert!(WebAssets::get("landing.css").is_some());
        // The tab icon and the installed-app icons (scripts/brand/tend_icons.py).
        for icon in [
            "favicon.svg",
            "manifest.webmanifest",
            "pwa/icon-192.png",
            "pwa/icon-512.png",
            "pwa/maskable-512.png",
            "pwa/apple-touch-icon.png",
        ] {
            assert!(WebAssets::get(icon).is_some(), "missing {icon}");
        }
        assert!(WebAssets::get("fonts/LICENSE-nerd-fonts-symbols.txt").is_some());
        // The retired workbench (wave 9) is gone from the binary.
        for gone in [
            "index.html",
            "main.js",
            "style.css",
            "pane-drawer.mjs",
            "topology-model.mjs",
            "work-model.mjs",
            "workspace-rail.mjs",
            "fleet-view.mjs",
        ] {
            assert!(WebAssets::get(gone).is_none(), "still embedded: {gone}");
        }
        for shot in ["board", "collaboration", "agents"] {
            for scheme in ["light", "dark"] {
                let path = format!("landing/{shot}-{scheme}.webp");
                assert!(WebAssets::get(&path).is_some(), "missing {path}");
            }
        }
    }

    #[test]
    fn assets_tell_caches_to_revalidate() {
        for path in [
            "home.html",
            "home.mjs",
            "home.css",
            "landing/board-light.webp",
        ] {
            let response = serve_asset(path);
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "no-cache",
                "{path}"
            );
        }
    }

    #[test]
    fn nerd_font_symbols_are_embedded_and_served_as_woff2() {
        let path = "fonts/tend-nerd-symbols.woff2";
        let file = WebAssets::get(path).expect("bundled Nerd Font symbols");
        assert_eq!(&file.data[..4], b"wOF2", "not a woff2 file");
        let response = serve_asset(path);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "font/woff2");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        // Every stylesheet that renders pane output falls back to it.
        for css in ["home.css", "share.css"] {
            let text = String::from_utf8(WebAssets::get(css).unwrap().data.into_owned()).unwrap();
            assert!(
                text.contains("url(\"/static/fonts/tend-nerd-symbols.woff2\")"),
                "{css}"
            );
            assert!(
                text.contains("unicode-range: U+E000-F8FF, U+F0000-FFFFF"),
                "{css}"
            );
        }
    }

    #[test]
    fn pages_link_assets_under_this_builds_path_and_those_paths_resolve() {
        let id = asset_build_id();
        assert_eq!(id.len(), 12);
        assert_eq!(id, asset_build_id(), "stable within a build");
        assert_eq!(unversioned(&format!("v/{id}/home.mjs")), "home.mjs");
        assert_eq!(
            unversioned("v/older/landing/board-dark.webp"),
            "landing/board-dark.webp"
        );
        assert_eq!(unversioned("home.mjs"), "home.mjs");
        assert_eq!(unversioned("v"), "v");
        let versioned = serve_asset(unversioned(&format!("v/{id}/home.mjs")));
        assert_eq!(versioned.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn home_html_points_every_static_link_at_the_build_path() {
        use http_body_util::BodyExt as _;
        let response = serve_page("home.html");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(body.to_vec()).unwrap();
        let prefix = format!("/static/v/{}/", asset_build_id());
        assert!(html.contains(&format!("{prefix}home.mjs")));
        assert!(html.contains(&format!("{prefix}home.css")));
        assert!(!html.replace(&prefix, "").contains("/static/"));
    }

    async fn get(uri: &str, if_none_match: Option<&str>) -> Response {
        use tower::ServiceExt as _;
        let mut request = axum::http::Request::builder().uri(uri);
        if let Some(tag) = if_none_match {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        router::<()>()
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn this_builds_paths_are_immutable_and_everything_else_revalidates() {
        let id = asset_build_id();
        let etag = format!("\"{id}\"");
        // A page view's modules: cached for a year, never revalidated; the
        // validator stays for an explicit conditional request.
        for file in ["home.mjs", "home.css", "landing/board-dark.webp"] {
            let uri = format!("/static/v/{id}/{file}");
            let response = get(&uri, None).await;
            assert_eq!(response.status(), StatusCode::OK, "{file}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable",
                "{file}"
            );
            assert_eq!(response.headers()[header::ETAG], etag.as_str(), "{file}");
            assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
            let response = get(&uri, Some(&etag)).await;
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{file}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable",
                "{file}"
            );
            assert_eq!(response.headers()[header::ETAG], etag.as_str(), "{file}");
        }
        // Pages, unversioned paths and an older build's path change with an
        // upgrade: `no-cache` plus the build's ETag, and 304 for a match,
        // carrying the same policy headers as the full response.
        for uri in [
            "/",
            "/explore",
            "/settings",
            "/welcome",
            "/static/home.mjs",
            "/static/v/0123456789ab/home.mjs",
        ] {
            let full = get(uri, None).await;
            assert_eq!(full.status(), StatusCode::OK, "{uri}");
            assert_eq!(full.headers()[header::CACHE_CONTROL], "no-cache");
            assert_eq!(full.headers()[header::ETAG], etag.as_str(), "{uri}");
            let response = get(uri, Some(&etag)).await;
            assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{uri}");
            for name in [
                header::ETAG,
                header::CACHE_CONTROL,
                header::CONTENT_SECURITY_POLICY,
                header::X_FRAME_OPTIONS,
            ] {
                assert_eq!(
                    response.headers()[&name],
                    full.headers()[&name],
                    "{uri} {name}"
                );
            }
            let weak = format!("\"other\", W/{etag}");
            assert_eq!(
                get(uri, Some(&weak)).await.status(),
                StatusCode::NOT_MODIFIED,
                "{uri}"
            );
            // Another build's copy is sent again, in full.
            assert_eq!(
                get(uri, Some("\"0123456789ab\"")).await.status(),
                StatusCode::OK,
                "{uri}"
            );
        }
        // A missing file stays 404 whatever validator the request names.
        for uri in [
            format!("/static/v/{id}/missing.mjs"),
            "/static/missing.mjs".to_owned(),
            "/static/v/0123456789ab/missing.mjs".to_owned(),
        ] {
            for tag in [None, Some(etag.as_str()), Some("*")] {
                assert_eq!(
                    get(&uri, tag).await.status(),
                    StatusCode::NOT_FOUND,
                    "{uri} {tag:?}"
                );
            }
        }
    }

    #[test]
    fn mime_table_covers_served_extensions() {
        assert_eq!(mime_for("foo.html"), "text/html; charset=utf-8");
        assert_eq!(mime_for("foo.js"), "application/javascript; charset=utf-8");
        assert_eq!(mime_for("foo.mjs"), "application/javascript; charset=utf-8");
        assert_eq!(mime_for("foo.css"), "text/css; charset=utf-8");
        assert_eq!(mime_for("landing/shot.webp"), "image/webp");
        assert_eq!(mime_for("foo.jpg"), "image/jpeg");
        assert_eq!(mime_for("fonts/foo.woff2"), "font/woff2");
        assert_eq!(
            mime_for("manifest.webmanifest"),
            "application/manifest+json"
        );
        assert_eq!(mime_for("foo.unknown"), "application/octet-stream");
    }
}
