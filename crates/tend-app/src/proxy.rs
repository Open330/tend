//! What the Home window may ask the dashboard for.
//!
//! The `WebView` loads Home from the app's own origin and every request it
//! makes comes here; the app forwards it over a proved connection and adds
//! the token, so the page never holds it. Only what reads, answers or
//! decides on Home is forwarded. Pane prompts, terminal input, Fleet
//! commands, work control and administration are refused even though the
//! token would allow them, and the page hides their controls in the app.
//! [`ROUTES`] is the whole decision; `docs/WINDOWS.md` gives the reasons.

use crate::client::{Client, ClientError, Response};

/// The scheme wry serves on Windows as `http://tend.localhost/`.
pub const SCHEME: &str = "tend";
/// The origin the page sees.
pub const ORIGIN: &str = "http://tend.localhost";

/// What the window may do with one path of the dashboard's API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Forwarded as a read (`GET`, `HEAD`).
    Get,
    /// Forwarded as a write (`POST`).
    Post,
    /// A `POST` forwarded only when its body answers a permission request
    /// with `deny` ([`denies`]).
    PostDeny,
    /// Never forwarded, whatever the method.
    Refused,
}

/// Every API path Home's scripts name, `*` standing for one segment. A test
/// reads those scripts and fails on a path that is not listed here, so a new
/// route is decided, not forwarded or refused by accident.
pub const ROUTES: &[(&str, Rule)] = &[
    // Reading Home.
    ("/api/health", Rule::Get),
    ("/api/home", Rule::Get),
    ("/api/fleet", Rule::Get),
    ("/api/decisions", Rule::Get),
    ("/api/decisions/history", Rule::Get),
    ("/api/decisions/reviews/*/evidence", Rule::Get),
    // Asks what became of a decision already sent; sends nothing.
    ("/api/decisions/submissions", Rule::Post),
    // Answering and deciding what Home lists.
    ("/api/decisions/requests/*", Rule::Post),
    ("/api/decisions/reviews/*", Rule::Post),
    ("/api/decisions/provider-permissions/*", Rule::PostDeny),
    ("/api/decisions/keep", Rule::Post),
    ("/api/decisions/seen", Rule::Post),
    ("/api/decisions/close-unanswerable", Rule::Post),
    ("/api/decisions/older", Rule::Post),
    // Putting a card off, or noting that it is seen.
    ("/api/decisions/later", Rule::Post),
    ("/api/decisions/outside", Rule::Post),
    ("/api/decisions/triage", Rule::Post),
    ("/api/home/dismiss-seen", Rule::Post),
    ("/api/home/reviewed", Rule::Post),
    // Refused. Without /api/access the page hides Explore, Settings, pane
    // links and Start Work.
    ("/api/access", Rule::Refused),
    // Pane output, pane prompts and terminal input.
    ("/api/panes/*/output", Rule::Refused),
    ("/api/panes/*/output/stream", Rule::Refused),
    ("/api/panes/*/prompt", Rule::Refused),
    ("/api/panes/*/abort", Rule::Refused),
    // Types a result's choice into the asking agent: terminal input.
    ("/api/home/tell", Rule::Refused),
    // The record of words typed to a pane: follows a refused prompt.
    ("/api/home/instruction", Rule::Refused),
    // Work control: starting, steering, assigning and finishing tasks.
    ("/api/work-control/up", Rule::Refused),
    ("/api/work-control/prompt", Rule::Refused),
    ("/api/work-control/task-options", Rule::Refused),
    ("/api/work-control/task-preview", Rule::Refused),
    ("/api/work-control/task-start", Rule::Refused),
    // `taskPath` builds `/api/tasks/{workspace}/{work}/{pr,commit,cleanup}`.
    ("/api/tasks/*/*/*", Rule::Refused),
    ("/api/home/assign-self", Rule::Refused),
    // Explore's collaboration messages.
    ("/api/collaboration", Rule::Refused),
    ("/api/works", Rule::Refused),
    // Sign-in belongs to a browser; the app already holds the token.
    ("/auth/login", Rule::Refused),
    ("/auth/logout", Rule::Refused),
    ("/auth/enroll", Rule::Refused),
    // Access, device, sharing and external-participant administration.
    ("/api/devices", Rule::Refused),
    ("/api/devices/lookup", Rule::Refused),
    ("/api/devices/approve", Rule::Refused),
    ("/api/devices/pairing-qr", Rule::Refused),
    ("/api/devices/remove-all", Rule::Refused),
    ("/api/devices/*/remove", Rule::Refused),
    ("/api/devices/*/limit", Rule::Refused),
    ("/api/operators", Rule::Refused),
    ("/api/operators/*/remove", Rule::Refused),
    ("/api/viewers", Rule::Refused),
    ("/api/viewers/*/remove", Rule::Refused),
    ("/api/shares", Rule::Refused),
    ("/api/shares/status", Rule::Refused),
    ("/api/shares/check", Rule::Refused),
    ("/api/shares/*/revoke", Rule::Refused),
    ("/api/external/assignments", Rule::Refused),
    ("/api/external/engagements", Rule::Refused),
    ("/api/external/engagements/*/revoke", Rule::Refused),
    ("/api/external/outbound", Rule::Refused),
    ("/api/external/outbound/*/result", Rule::Refused),
    ("/api/external/outbound/*/status", Rule::Refused),
    ("/api/external/outbound/*/renew", Rule::Refused),
    ("/api/external/participants", Rule::Refused),
    ("/api/external/participants/link", Rule::Refused),
    ("/api/external/participants/*/revoke", Rule::Refused),
    ("/api/external/participants/*/standing-text", Rule::Refused),
    (
        "/api/external/participants/*/end-standing-text",
        Rule::Refused,
    ),
];

/// The rule for `path` (no query), if [`ROUTES`] lists it.
fn rule(path: &str) -> Option<Rule> {
    ROUTES
        .iter()
        .find(|(pattern, _)| {
            let mut segments = path.split('/');
            pattern
                .split('/')
                .all(|want| match (want, segments.next()) {
                    ("*", Some(got)) => single_segment(got),
                    (want, got) => got == Some(want),
                })
                && segments.next().is_none()
        })
        .map(|(_, rule)| *rule)
}

/// Whether the Home window may send this request.
#[must_use]
pub fn allowed(method: &str, path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or("");
    if path.contains("..") || path.contains('\\') || path.contains("//") {
        return false;
    }
    match method {
        "GET" | "HEAD" => {
            matches!(path, "/home" | "/needs")
                || rule(path) == Some(Rule::Get)
                || path.strip_prefix("/static/").is_some_and(asset_path)
        }
        "POST" => matches!(rule(path), Some(Rule::Post | Rule::PostDeny)),
        _ => false,
    }
}

/// Whether `body` denies a permission request. Allowing one lets the agent
/// run the command, which the app does not forward. The fields are the
/// daemon's own, so an extra or repeated one is refused here as there.
fn denies(body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Answer {
        #[serde(rename = "session_id")]
        _session_id: String,
        choice: String,
    }
    serde_json::from_slice::<Answer>(body).is_ok_and(|answer| answer.choice == "deny")
}

fn single_segment(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// An asset name: letters, digits and `_ - . /`, no `%` (so nothing is
/// decoded into a separator or a dot segment later).
fn asset_path(rest: &str) -> bool {
    !rest.is_empty()
        && rest.len() <= 200
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

/// The largest request body the window may send (a decision is a few
/// hundred bytes; an answer is capped at 16 KiB by the page).
pub const BODY_LIMIT: usize = 64 * 1024;

/// Whether a navigation inside the window stays in the window: only the
/// app origin's Home pages. Parsed, so `http://tend.localhost.evil/` and
/// `http://user@tend.localhost/` do not pass.
#[must_use]
pub fn stays_in_window(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "http"
        && parsed.host_str() == Some("tend.localhost")
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && matches!(parsed.path(), "/home" | "/needs")
}

/// Where a link that leaves the window goes instead, if anywhere: a web
/// link opens in the default browser; a link to another dashboard page
/// (Explore, a pane) opens that page on the real dashboard there, where
/// the browser's own sign-in applies. Anything else (`file:`, custom
/// schemes) goes nowhere.
#[must_use]
pub fn outside_target(url: &str, dashboard: std::net::SocketAddr) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    match parsed.scheme() {
        "http" if parsed.host_str() == Some("tend.localhost") => {
            let mut real = url::Url::parse(&format!("http://{dashboard}/")).ok()?;
            real.set_path(parsed.path());
            real.set_query(parsed.query());
            real.set_fragment(parsed.fragment());
            Some(real.to_string())
        }
        "http" | "https" if parsed.username().is_empty() && parsed.password().is_none() => {
            Some(parsed.to_string())
        }
        _ => None,
    }
}

/// The answer the window gets for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub content_type: Option<String>,
    pub cache_control: Option<String>,
    pub body: Vec<u8>,
}

impl Reply {
    /// A refused request. The JSON `error` matters: Home takes a 403 without
    /// one for a lost sign-in and drops everything on the page.
    fn refused(why: &str) -> Self {
        Self {
            content_type: Some("application/json".into()),
            ..Self::text(403, &serde_json::json!({ "error": why }).to_string())
        }
    }

    fn text(status: u16, text: &str) -> Self {
        Self {
            status,
            content_type: Some("text/plain; charset=utf-8".into()),
            cache_control: Some("no-store".into()),
            body: text.as_bytes().to_vec(),
        }
    }
}

/// Forward one request from the window, or refuse it. `content_type` is the
/// only header passed on; cookies, `Origin` and any `Authorization` the page
/// tried to send are dropped (the client adds the token itself).
pub fn handle(
    client: &Client,
    method: &str,
    path_and_query: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Reply {
    if !allowed(method, path_and_query) {
        return Reply::refused("not available in the Tend app");
    }
    if body.len() > BODY_LIMIT {
        return Reply::text(413, "request too large");
    }
    let path = path_and_query.split(['?', '#']).next().unwrap_or("");
    if rule(path) == Some(Rule::PostDeny) && !denies(body) {
        return Reply::refused("allow this request in a browser, not in the Tend app");
    }
    let headers: Vec<(&str, &str)> = content_type
        .filter(|_| method == "POST")
        .map(|value| vec![("Content-Type", value)])
        .unwrap_or_default();
    match client.request(method, path_and_query, &headers, body) {
        Ok(Response {
            status,
            headers,
            body,
        }) => {
            let find = |name: &str| {
                headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.clone())
            };
            Reply {
                status,
                content_type: find("content-type"),
                cache_control: find("cache-control"),
                body,
            }
        }
        Err(error @ ClientError::NotTendd(_)) => Reply::text(502, &error.to_string()),
        Err(error) => Reply::text(503, &error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{dashboard, fake_server};

    #[test]
    fn only_homes_reads_and_the_decision_writes_pass() {
        for (method, path) in [
            ("GET", "/home"),
            ("GET", "/needs"),
            ("GET", "/static/needs.mjs"),
            ("GET", "/static/v/0.10.18/needs.css"),
            ("GET", "/api/fleet"),
            ("GET", "/api/decisions?limit=50"),
            ("GET", "/api/decisions/history"),
            ("GET", "/api/health"),
            ("GET", "/api/home"),
            ("GET", "/api/home?limit=200"),
            ("POST", "/api/home/reviewed"),
            ("POST", "/api/decisions/later"),
            ("POST", "/api/decisions/requests/req_18e8_1"),
            ("POST", "/api/decisions/reviews/rv_b884376fd0844f2e"),
            (
                "GET",
                "/api/decisions/reviews/rv_b884376fd0844f2e/evidence?host=mini",
            ),
            (
                "POST",
                "/api/decisions/provider-permissions/0191f0c1-7a2b-7c3d-9e4f-000000000001",
            ),
            ("POST", "/api/decisions/seen"),
            ("POST", "/api/decisions/keep"),
            ("POST", "/api/decisions/older"),
            ("POST", "/api/decisions/outside"),
            ("POST", "/api/decisions/triage"),
            ("POST", "/api/decisions/close-unanswerable"),
            ("POST", "/api/decisions/submissions"),
            ("POST", "/api/home/dismiss-seen"),
        ] {
            assert!(allowed(method, path), "{method} {path}");
        }
        for (method, path) in [
            ("GET", "/"),
            // The retired workbench's address serves the full shell; the
            // window is only Home.
            ("GET", "/workbench"),
            ("GET", "/api/agents"),
            ("GET", "/api/panes/%251/output"),
            ("GET", "/api/operators"),
            ("GET", "/api/access"),
            ("GET", "/api/home/"),
            ("GET", "/api/home/reviewed"),
            ("GET", "/api/device/home"),
            ("POST", "/api/home"),
            ("POST", "/api/home/reviewed/x"),
            ("POST", "/api/decisions/later/x"),
            ("PUT", "/api/home/reviewed"),
            ("GET", "/static/"),
            ("GET", "/static/../api/agents"),
            ("POST", "/api/panes/%251/prompt"),
            ("POST", "/api/fleet/mini/command"),
            ("POST", "/api/work-control/up"),
            ("POST", "/api/terminal-sessions/x/input"),
            ("POST", "/api/decisions/requests/"),
            ("POST", "/api/decisions/requests/a/b"),
            ("PUT", "/api/work-metadata"),
            ("DELETE", "/api/decisions/requests/x"),
            ("GET", "/home//x"),
            ("POST", "/api/decisions/requests/a%2F..%2F..%2Fpanes"),
            ("POST", "/api/decisions/requests/%2e%2e"),
            ("GET", "/static/%2e%2e/api/agents"),
            ("GET", "/static/a%5cb"),
            ("POST", "/api/decisions/reviews/rv_1/evidence"),
            ("GET", "/api/decisions/reviews/rv_1/evidence/x"),
            ("GET", "/api/decisions/reviews//evidence"),
            ("POST", "/api/home/instruction"),
            ("POST", "/api/home/tell"),
            ("POST", "/api/external/participants/1/standing-text"),
            ("POST", "/api/tasks/app/TASK-7/pr"),
            ("GET", "/api/external/outbound/1/result"),
        ] {
            assert!(!allowed(method, path), "{method} {path}");
        }
    }

    #[test]
    fn a_permission_request_can_only_be_denied() {
        let server = fake_server(Some("k"), None);
        let client = Client::new(dashboard(server.addr, "k"));
        let send = |body: &str| {
            handle(
                &client,
                "POST",
                "/api/decisions/provider-permissions/p1",
                Some("application/json"),
                body.as_bytes(),
            )
            .status
        };
        for body in [
            r#"{"session_id":"s","choice":"allow_once"}"#,
            r#"{"session_id":"s","choice":"deny","choice":"allow_once"}"#,
            r#"{"session_id":"s","choice":"allow_once","choice":"deny"}"#,
            r#"{"session_id":"s","choice":"deny","also":1}"#,
            r#"{"choice":"deny"}"#,
            "deny",
        ] {
            assert_eq!(send(body), 403, "{body}");
        }
        assert!(server.seen.lock().unwrap().is_empty());
        assert_eq!(send(r#"{"session_id":"s","choice":"deny"}"#), 200);
    }

    /// The API paths a script names in a string literal, `${…}` read as `*`,
    /// without the query.
    fn api_paths(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        for line in source.lines() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for (at, quote) in line.match_indices(['"', '\'', '`']) {
                let rest = &line[at + 1..];
                if !rest.starts_with("/api/") && !rest.starts_with("/auth/") {
                    continue;
                }
                let mut path = String::new();
                let mut chars = rest.chars().peekable();
                while let Some(c) = chars.next() {
                    if quote.starts_with(c) || c == '?' || c == '#' {
                        break;
                    }
                    if c != '$' || chars.peek() != Some(&'{') {
                        path.push(c);
                        continue;
                    }
                    let mut depth = 0;
                    for c in chars.by_ref() {
                        match c {
                            '{' => depth += 1,
                            '}' => depth -= 1,
                            _ => {}
                        }
                        if depth == 0 {
                            break;
                        }
                    }
                    // Appended to a name, not a segment: the query string.
                    if path.ends_with('/') {
                        path.push('*');
                    }
                }
                found.push(path);
            }
        }
        found
    }

    /// `home.mjs` and every script it imports, directly or not.
    fn homes_scripts() -> Vec<(String, String)> {
        let web =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tend/src/dashboard/web");
        let mut names = vec!["home.mjs".to_owned()];
        let mut scripts = Vec::new();
        while scripts.len() < names.len() {
            let name = names[scripts.len()].clone();
            let source = std::fs::read_to_string(web.join(&name)).expect("a script Home imports");
            for import in ["from \"./", "import(\"./"] {
                for rest in source.split(import).skip(1) {
                    let next = rest.split('"').next().unwrap_or("").to_owned();
                    if !names.contains(&next) {
                        names.push(next);
                    }
                }
            }
            scripts.push((name, source));
        }
        scripts
    }

    #[test]
    fn every_route_home_names_is_forwarded_or_refused_on_purpose() {
        let mut found = Vec::new();
        for (name, source) in homes_scripts() {
            for path in api_paths(&source) {
                assert!(
                    ROUTES.iter().any(|(pattern, _)| *pattern == path),
                    "{name} names {path}: decide in proxy.rs ROUTES whether the Windows \
                     app forwards it; if not, hide its control in the app"
                );
                found.push(path);
            }
        }
        // The reader still reads: a literal, a segment and a query suffix.
        for path in [
            "/api/home",
            "/api/decisions/reviews/*/evidence",
            "/api/tasks/*/*/*",
        ] {
            assert!(found.iter().any(|p| p == path), "{path} not read");
        }
    }

    #[test]
    fn navigation_stays_on_the_app_origins_home_pages() {
        assert!(stays_in_window("http://tend.localhost/home"));
        assert!(stays_in_window("http://tend.localhost/needs#item=rq_1"));
        for url in [
            "http://tend.localhost/",
            "http://tend.localhost/workbench#pane=%251",
            "http://tend.localhost.evil/home",
            "http://user@tend.localhost/home",
            "http://tend.localhost:8080/home",
            "https://tend.localhost/home",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            assert!(!stays_in_window(url), "{url}");
        }
    }

    #[test]
    fn links_out_go_to_the_browser_or_nowhere() {
        let addr = "127.0.0.1:7878".parse().unwrap();
        assert_eq!(
            outside_target("https://github.com/Open330/tend/pull/1", addr).as_deref(),
            Some("https://github.com/Open330/tend/pull/1")
        );
        assert_eq!(
            outside_target("http://tend.localhost/?x=1#pane=%251", addr).as_deref(),
            Some("http://127.0.0.1:7878/?x=1#pane=%251")
        );
        for url in [
            "file:///C:/x",
            "ms-settings:",
            "https://u:p@example.com/",
            "not a url",
        ] {
            assert_eq!(outside_target(url, addr), None, "{url}");
        }
    }

    #[test]
    fn a_refused_request_never_reaches_the_dashboard() {
        let server = fake_server(Some("k"), None);
        let client = Client::new(dashboard(server.addr, "k"));
        let reply = handle(
            &client,
            "POST",
            "/api/panes/%251/prompt",
            Some("application/json"),
            b"{}",
        );
        assert_eq!(reply.status, 403);
        assert_eq!(reply.body, br#"{"error":"not available in the Tend app"}"#);
        assert!(server.seen.lock().unwrap().is_empty());
        let reply = handle(
            &client,
            "POST",
            "/api/decisions/requests/r1",
            Some("application/json"),
            b"{}",
        );
        assert_eq!(reply.status, 200);
        let seen = server.seen.lock().unwrap().join("");
        assert!(seen.contains("Content-Type: application/json"));
    }

    #[test]
    fn an_impostor_gets_a_clear_refusal() {
        let server = fake_server(None, None);
        let client = Client::new(dashboard(server.addr, "k"));
        let reply = handle(&client, "GET", "/home", None, &[]);
        assert_eq!(reply.status, 502);
        assert!(String::from_utf8_lossy(&reply.body).contains("not tendd"));
    }
}
