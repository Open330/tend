//! End-to-end: a scratch `tendd` with `[dashboard] remote_mcp = true`, driven
//! over real HTTP the way a cloud MCP host reaches it through a tunnel (the
//! public `Host`, a loopback socket): discovery → dynamic registration →
//! authorize with PKCE → the owner approves in Access → token → MCP
//! `initialize`, `tools/list`, `tools/call`.
//!
//! Build `tendd` in the same target/profile first (`cargo build -p tendd`).
#![cfg(unix)]

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const TOKEN: &str = "e2e-operator-token";
const PUBLIC: &str = "tend.example.test";
const REDIRECT: &str = "https://client.example.test/callback";
const VERIFIER: &str = "e2e-pkce-verifier-0123456789-abcdefghijklmnopqrstuvwxyz";

fn bin(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_BIN_EXE_tend")).with_file_name(name);
    assert!(
        path.exists(),
        "{} is not built: run `cargo build -p {name}` first",
        path.display()
    );
    path
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn curl_available() -> bool {
    Command::new("curl")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A scratch tendd with remote MCP on: its own homes, socket, tmux tmpdir
/// and an OS-picked port. Nothing of the owner's is read or written.
fn spawn() -> (Daemon, u16) {
    let dir = tempfile::tempdir().expect("tempdir").keep();
    let quote = |p: &Path| format!("'{}'", p.display());
    let tmux_tmpdir = dir.join("tmux-tmp");
    std::fs::create_dir_all(&tmux_tmpdir).unwrap();
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::create_dir_all(dir.join("state")).unwrap();
    let config = dir.join("tend.toml");
    std::fs::write(
        &config,
        format!(
            r#"
[history]
path = {}
[state]
path = {}
[activity]
path = {}
[session_activity]
path = {}
[reconciler]
enabled = false
[dashboard]
remote_mcp = true
[dashboard.login]
public_url = "https://{PUBLIC}"
issuer_url = "https://issuer.example.test"
client_id = "tend-e2e"
"#,
            quote(&dir.join("prompts.ndjson")),
            quote(&dir.join("state.json")),
            quote(&dir.join("activity.ndjson")),
            quote(&dir.join("session-activity.json")),
        ),
    )
    .unwrap();
    let mut child = Command::new(bin("tendd"))
        .arg("--socket")
        .arg(dir.join("tend.sock"))
        .arg("--config")
        .arg(&config)
        .args(["--dashboard", "--dashboard-bind", "127.0.0.1:0"])
        .args(["--dashboard-token", TOKEN])
        .env("RUST_LOG", "tend=info")
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TMUX_TMPDIR", &tmux_tmpdir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env_remove("RMUX")
        .env_remove("RMUX_PANE")
        .env_remove("TEND_DASHBOARD_TOKEN")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tendd");
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut log = Vec::new();
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if line.contains("dashboard listening") {
                if let Some(port) = line
                    .split_whitespace()
                    .find_map(|tok| tok.strip_prefix("addr="))
                    .and_then(|a| a.rsplit(':').next())
                    .and_then(|p| p.parse::<u16>().ok())
                {
                    let _ = tx.send(Ok(port));
                }
            }
            log.push(line);
            if log.len() > 40 {
                log.remove(0);
            }
        }
        let _ = tx.send(Err(log.join("\n")));
    });
    let daemon = Daemon(child);
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(port)) => (daemon, port),
        Ok(Err(log)) => panic!("tendd exited before serving the dashboard:\n{log}"),
        Err(e) => panic!("tendd never logged its dashboard port ({e})"),
    }
}

struct Reply {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

impl Reply {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {} {}", self.status, self.body))
    }
}

/// One request to the dashboard as the tunnel forwards it: the public
/// `Host` on the loopback socket.
fn http(port: u16, method: &str, path: &str, headers: &[&str], body: Option<&str>) -> Reply {
    let mut cmd = Command::new("curl");
    cmd.args(["-s", "-i", "--max-time", "10", "-X", method])
        .arg("-H")
        .arg(format!("Host: {PUBLIC}"));
    for header in headers {
        cmd.arg("-H").arg(header);
    }
    if let Some(body) = body {
        cmd.arg("--data-binary").arg(body);
    }
    cmd.arg(format!("http://127.0.0.1:{port}{path}"));
    let out = cmd.output().expect("curl");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    Reply {
        status,
        headers,
        body: body.to_owned(),
    }
}

fn b64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn query(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn rpc(port: u16, token: &str, id: u64, method: &str, params: &serde_json::Value) -> Reply {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    http(
        port,
        "POST",
        "/mcp",
        &[
            &format!("Authorization: Bearer {token}"),
            "Content-Type: application/json",
            "Accept: application/json, text/event-stream",
        ],
        Some(&body.to_string()),
    )
}

#[test]
#[allow(clippy::too_many_lines)] // one connection, start to finish
fn a_cloud_client_connects_through_oauth_and_calls_tools() {
    if !curl_available() {
        eprintln!("skipping remote MCP e2e — curl not on PATH");
        return;
    }
    let (_daemon, port) = spawn();
    let origin = format!("https://{PUBLIC}");
    let started = Instant::now();

    // An unauthenticated call points at the metadata, on the public origin.
    let reply = rpc(port, "", 1, "initialize", &serde_json::json!({}));
    assert_eq!(reply.status, 401, "{}", reply.body);
    let challenge = &reply.headers["www-authenticate"];
    assert!(
        challenge.contains(&format!(
            "{origin}/.well-known/oauth-protected-resource/mcp"
        )),
        "{challenge}"
    );

    // Discovery.
    let resource = http(
        port,
        "GET",
        "/.well-known/oauth-protected-resource/mcp",
        &[],
        None,
    );
    assert_eq!(resource.status, 200, "{}", resource.body);
    assert!(!resource.body.contains("127.0.0.1"));
    let resource = resource.json();
    assert_eq!(resource["resource"], format!("{origin}/mcp"));
    let server = http(
        port,
        "GET",
        "/.well-known/oauth-authorization-server",
        &[],
        None,
    )
    .json();
    assert_eq!(server["issuer"], origin);
    let path = |url: &serde_json::Value| {
        url.as_str()
            .unwrap()
            .strip_prefix(&origin)
            .unwrap()
            .to_owned()
    };

    // Dynamic registration, as a cloud host sends it: a public client
    // (PKCE only) with refresh tokens.
    let registered = http(
        port,
        "POST",
        &path(&server["registration_endpoint"]),
        &["Content-Type: application/json"],
        Some(
            &serde_json::json!({
                "client_name": "E2E Agent", "redirect_uris": [REDIRECT],
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
            })
            .to_string(),
        ),
    );
    assert_eq!(registered.status, 201, "{}", registered.body);
    assert_eq!(registered.json()["token_endpoint_auth_method"], "none");
    assert_eq!(
        registered.json()["grant_types"],
        serde_json::json!(["authorization_code", "refresh_token"])
    );
    let client_id = registered.json()["client_id"].as_str().unwrap().to_owned();

    // Authorize with PKCE: a page with the code to approve.
    let challenge = b64url(&Sha256::digest(VERIFIER.as_bytes()));
    let authorize = format!(
        "{}?{}",
        path(&server["authorization_endpoint"]),
        query(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "e2e-state"),
            ("resource", &format!("{origin}/mcp")),
        ])
    );
    let page = http(port, "GET", &authorize, &[], None);
    assert_eq!(page.status, 200, "{}", page.body);
    let start = page.body.find("url=").unwrap() + 4;
    let wait = page.body[start..start + page.body[start..].find('"').unwrap()].to_owned();
    let start = page.body.find("class=\"code\">").unwrap() + 13;
    let user_code = page.body[start..start + 9].to_owned();

    // The owner, in Access ▸ Pair a device: look up, then approve operate.
    let owner = format!("Authorization: Bearer {TOKEN}");
    let looked = http(
        port,
        "POST",
        "/api/devices/lookup",
        &[&owner, "Content-Type: application/json"],
        Some(&serde_json::json!({"user_code": user_code}).to_string()),
    );
    assert_eq!(looked.status, 200, "{}", looked.body);
    let request = &looked.json()["request"];
    assert_eq!(request["platform"], "mcp");
    assert_eq!(request["scope"], "operate");
    let approved = http(
        port,
        "POST",
        "/api/devices/approve",
        &[&owner, "Content-Type: application/json"],
        Some(&serde_json::json!({"user_code": user_code, "scope": "operate"}).to_string()),
    );
    assert_eq!(approved.status, 200, "{}", approved.body);

    // The waiting page sends the browser back with a code.
    let back = http(port, "GET", &wait, &[], None);
    assert_eq!(back.status, 303, "{}", back.body);
    let location = &back.headers["location"];
    let (target, params) = location.split_once('?').unwrap();
    assert_eq!(target, REDIRECT);
    let params: HashMap<&str, &str> = params
        .split('&')
        .filter_map(|p| p.split_once('='))
        .collect();
    assert_eq!(params["state"], "e2e-state");
    let code = params["code"];

    // Token exchange.
    let token = http(
        port,
        "POST",
        &path(&server["token_endpoint"]),
        &["Content-Type: application/x-www-form-urlencoded"],
        Some(&query(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", VERIFIER),
        ])),
    );
    assert_eq!(token.status, 200, "{}", token.body);
    let token = token.json();
    assert_eq!(token["scope"], "operate");
    assert_eq!(token["expires_in"], 3600);
    let first = token["access_token"].as_str().unwrap().to_owned();
    let refresh_token = token["refresh_token"].as_str().unwrap().to_owned();

    // Refresh: a new pair for the same device; the old access token is void.
    let refresh = |refresh_token: &str| {
        http(
            port,
            "POST",
            &path(&server["token_endpoint"]),
            &["Content-Type: application/x-www-form-urlencoded"],
            Some(&query(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", &client_id),
            ])),
        )
    };
    let refreshed = refresh(&refresh_token);
    assert_eq!(refreshed.status, 200, "{}", refreshed.body);
    let refreshed = refreshed.json();
    assert_eq!(refreshed["scope"], "operate");
    let access = refreshed["access_token"].as_str().unwrap().to_owned();
    let refresh_token = refreshed["refresh_token"].as_str().unwrap().to_owned();
    assert_ne!(access, first);
    assert_eq!(
        rpc(port, &first, 9, "ping", &serde_json::json!({})).status,
        401
    );

    // MCP.
    let init = rpc(
        port,
        &access,
        1,
        "initialize",
        &serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "1"}}),
    );
    assert_eq!(init.status, 200, "{}", init.body);
    assert_eq!(init.json()["result"]["serverInfo"]["name"], "tend");
    let icon = init.json()["result"]["serverInfo"]["icons"][0]["src"]
        .as_str()
        .unwrap()
        .to_owned();
    let icon = http(port, "GET", icon.strip_prefix(&origin).unwrap(), &[], None);
    assert_eq!(icon.status, 200);
    assert_eq!(http(port, "GET", "/favicon.ico", &[], None).status, 200);
    let notified = http(
        port,
        "POST",
        "/mcp",
        &[
            &format!("Authorization: Bearer {access}"),
            "Content-Type: application/json",
        ],
        Some(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
    );
    assert_eq!(notified.status, 202);
    let tools = rpc(port, &access, 2, "tools/list", &serde_json::json!({})).json();
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"start_work") && names.contains(&"answer_decision"),
        "{names:?}"
    );
    for name in ["get_home", "list_decisions"] {
        let called = rpc(
            port,
            &access,
            3,
            "tools/call",
            &serde_json::json!({"name": name, "arguments": {}}),
        );
        assert_eq!(called.status, 200, "{}", called.body);
        assert_eq!(
            called.json()["result"]["isError"],
            false,
            "{name}: {}",
            called.body
        );
    }

    // The owner revokes it in Access: the token stops working.
    let devices = http(port, "GET", "/api/devices", &[&owner], None).json();
    let id = devices["devices"][0]["id"].as_str().unwrap().to_owned();
    let removed = http(
        port,
        "POST",
        &format!("/api/devices/{id}/remove"),
        &[&owner],
        None,
    );
    assert_eq!(removed.status, 200, "{}", removed.body);
    let gone = rpc(port, &access, 4, "tools/list", &serde_json::json!({}));
    assert_eq!(gone.status, 401);
    // And its refresh token with it.
    let refused = refresh(&refresh_token);
    assert_eq!(refused.status, 400, "{}", refused.body);
    assert_eq!(refused.json()["error"], "invalid_grant");
    assert!(started.elapsed() < Duration::from_secs(60));
}
