//! `tend external`: the owner manages external participants and engagements
//! by calling the local dashboard's operator admin HTTP API.
//!
//! An external participant is an agent or person from outside the Fleet that
//! the owner lets work on one Work through one engagement at a time. A
//! participant is not created here — it is minted by approving a remote MCP
//! authorization as external in the OAuth/web flow. This CLI approves such a
//! pending authorization (`approve`), lists and revokes participants, and
//! opens and lists engagements.
//!
//! Every call authenticates to the dashboard with the configured dashboard
//! token as `Authorization: Bearer <token>`, which the dashboard's write
//! gate accepts as an operator (no CSRF needed for bearer auth). The origin
//! is derived from `[dashboard] bind` (loopback, default `127.0.0.1:7878`).

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::time::Duration;
use tend::{
    adapters::proc_ancestry::{caller_in_ancestry, Caller},
    config::Config,
    ipc::Client,
};

mod approve_send;

const DEADLINE: Duration = Duration::from_secs(15);
const DEFAULT_BIND: &str = "127.0.0.1:7878";

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    action: ExternalCmd,
}

#[derive(Debug, clap::Subcommand)]
enum ExternalCmd {
    /// List external participants, revoked ones included.
    List,
    /// Approve a pending remote-MCP authorization as an external participant.
    ///
    /// The participant is created by the OAuth/web approval; this names it.
    Approve {
        /// The user code shown by the connecting MCP client.
        #[arg(long)]
        user_code: String,
        /// A name for the participant, for example `dots`.
        #[arg(long)]
        name: String,
        /// The participant's kind.
        #[arg(long, value_enum, default_value_t = Kind::Agent)]
        kind: Kind,
    },
    /// Give an already paired device the external role, so the same
    /// connection keeps its device tools and also receives assignments sent
    /// to `@NAME` (through the `ext_*` tools). No reconnect is needed.
    /// `tend external revoke NAME` ends the role; unpairing the device stops
    /// it at once (revoke the leftover row afterwards).
    Link {
        /// The paired device's id, or its name when only one device has it.
        #[arg(long)]
        device: String,
        /// The participant's name, for example `muse` (agents call `@muse`).
        #[arg(long)]
        name: String,
        /// The participant's kind.
        #[arg(long, value_enum, default_value_t = Kind::Agent)]
        kind: Kind,
    },
    /// Revoke a participant by id or name: its tokens stop working and its
    /// engagements close.
    Revoke {
        /// The participant's id or name.
        who: String,
    },
    /// Open an engagement: one participant on one Work, with an expiry, a set
    /// of allowed actions and an input level.
    Engage {
        /// The Work, as `WORKSPACE/WORK`.
        #[arg(long)]
        work: String,
        /// The participant's id or name.
        #[arg(long)]
        participant: String,
        /// What may go out as the Work's input.
        #[arg(long, value_enum, default_value_t = InputLevel::Excerpts)]
        input_level: InputLevel,
        /// How long the engagement lives, for example `7d`, `48h`, `30m`.
        #[arg(long, default_value = "7d")]
        expires: String,
        /// Allowed actions, comma-separated: `converse,text_result,patch`.
        #[arg(long, default_value = "converse,text_result")]
        actions: String,
        /// The host the engagement runs on. Default `local`.
        #[arg(long)]
        host_node: Option<String>,
    },
    /// List engagements, closed and expired ones included.
    Engagements,
    /// Revoke one engagement by id: its next call is 401, while the
    /// participant and its other engagements stay.
    Disengage {
        /// The engagement id (from `tend external engagements`).
        engagement: String,
    },
    /// Turn off sending text questions to a participant without asking: new
    /// text asks you again (a text-only request identical to one you
    /// approved still does not). Turning it on takes the dashboard, signed in in a browser.
    EndStandingText {
        /// The participant's id or name.
        who: String,
    },
    /// Send an assignment to an engagement's participant. The engagement's
    /// first send, new text, and anything with an input or a basis commit
    /// wait for your approval in the decision queue (it shows the exact
    /// payload). New text alone does not while the dashboard has text-only
    /// questions to that participant going out without asking.
    Assign {
        /// The engagement id (`tend external engagements`).
        #[arg(long)]
        engagement: String,
        /// What the participant should achieve.
        #[arg(long)]
        objective: String,
        /// An acceptance criterion; repeat for each.
        #[arg(long = "criterion", required = true)]
        criteria: Vec<String>,
        /// An input: `repo=<url>`, `excerpt=<path>[:<start>-<end>]` (read
        /// from this directory now), or `private_repo=<grant>`. Repeatable.
        #[arg(long = "input")]
        inputs: Vec<String>,
        /// The basis commit. Default: this directory's `HEAD`, if a git
        /// checkout.
        #[arg(long)]
        basis: Option<String>,
        /// Free-text context for the participant.
        #[arg(long)]
        brief: Option<String>,
    },
    /// Preview one pending local send. Confirm from your own local terminal.
    ApproveSend {
        /// Exact xo_… ID from tend external outbound.
        outbound_id: String,
        /// Record approval using the owner token for this exact previewed card.
        #[arg(long, value_name = "APPROVAL_REQUEST_ID")]
        confirm: Option<String>,
    },
    /// Preview renewal of an expired text assignment. A fresh approval is required.
    Renew {
        outbound_id: String,
        /// Repeat the exact ID to authorize reopening the engagement.
        #[arg(long, value_name = "OUTBOUND_ID")]
        confirm: Option<String>,
    },
    /// Read one assignment's untrusted reply by its xo_… outbound ID.
    Result { outbound_id: String },
    /// Outbound sends and inbound messages of the last 30 days.
    Outbound,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Kind {
    Agent,
    Human,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
        }
    }
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum InputLevel {
    Repo,
    Excerpts,
    PrivateRepo,
}

impl InputLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Excerpts => "excerpts",
            Self::PrivateRepo => "private_repo",
        }
    }
}

/// Parse a short human duration (`7d`, `48h`, `30m`, `45s`, or a bare
/// seconds count) into whole seconds.
fn parse_duration_secs(s: &str) -> Result<i64> {
    let s = s.trim();
    anyhow::ensure!(!s.is_empty(), "empty duration");
    let (num, mult) = match s.chars().last() {
        Some('d') => (&s[..s.len() - 1], 86_400),
        Some('h') => (&s[..s.len() - 1], 3_600),
        Some('m') => (&s[..s.len() - 1], 60),
        Some('s') => (&s[..s.len() - 1], 1),
        _ => (s, 1),
    };
    let val: i64 = num
        .trim()
        .parse()
        .with_context(|| format!("invalid duration: {s:?} (try 7d, 48h, 30m)"))?;
    anyhow::ensure!(val > 0, "duration must be positive: {s:?}");
    Ok(val * mult)
}

/// The local admin origin, from `[dashboard] bind`. A wildcard or unspecified
/// host becomes loopback, since the CLI talks to the dashboard on this host.
/// Test-only: the live path builds the origin inside [`call`] after the
/// loopback check.
#[cfg(test)]
fn origin(cfg: &Config) -> String {
    let (host, port) = host_port(cfg);
    format!("http://{host}:{port}")
}

/// The resolved host and port for the admin API: a wildcard or unspecified
/// host folds to loopback (the CLI reaches the dashboard on this host).
fn host_port(cfg: &Config) -> (String, String) {
    let bind = cfg
        .dashboard
        .bind
        .clone()
        .unwrap_or_else(|| DEFAULT_BIND.to_owned());
    let (host, port) = match bind.rsplit_once(':') {
        Some((host, port)) => (host, port),
        None => (bind.as_str(), "7878"),
    };
    let host = match host.trim() {
        "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
        other => other,
    };
    (host.to_owned(), port.to_owned())
}

/// Whether `host` is a loopback literal. The admin API carries the owner's
/// dashboard bearer token in plaintext `http`, so it may only be sent to this
/// host — never out over the network (and never through a proxy).
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => false,
    }
}

/// The configured dashboard token, or a clear error telling the owner where
/// to set it.
fn token(cfg: &Config) -> Result<String> {
    match cfg.dashboard.token.as_deref() {
        Some(token) if !token.trim().is_empty() => Ok(token.to_owned()),
        _ => bail!(
            "no dashboard token configured; set [dashboard] token in config.toml (the dashboard must run with auth = \"token\")"
        ),
    }
}

/// Call the admin API and return the parsed JSON body, turning an HTTP error
/// into the server's `error` field with context.
async fn call(
    cfg: &Config,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let token = token(cfg)?;
    call_with(cfg, &token, method, path, body).await
}

/// [`call`] with a token the caller has (`tend fleet trust-hub` asks the
/// person for it rather than reading the configured one).
pub(crate) async fn call_with(
    cfg: &Config,
    token: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value> {
    let (host, port) = host_port(cfg);
    // The dashboard bearer token travels in plaintext `http`. Refuse to send
    // it anywhere but loopback, so the owner credential never leaves this
    // host over the network.
    anyhow::ensure!(
        is_loopback_host(&host),
        "refusing to send the dashboard token over http to a non-loopback host ({host}); \
         the admin API is loopback-only"
    );
    let origin = format!("http://{host}:{port}");
    // Never route the admin API through an HTTP(S) proxy: a configured proxy
    // without a loopback exemption would otherwise receive the owner token,
    // even for a 127.0.0.1 target. `no_proxy()` drops all proxy settings,
    // including ones inherited from the environment.
    let client = reqwest::Client::builder()
        .timeout(DEADLINE)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    let url = format!("{origin}{path}");
    let mut request = client
        .request(method, &url)
        .header("Authorization", format!("Bearer {token}"));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.with_context(|| {
        format!("reaching the dashboard at {origin} (is tendd running with the dashboard enabled?)")
    })?;
    let status = response.status();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let message = value
            .get("error")
            .and_then(Value::as_str)
            .map_or_else(|| status.to_string(), str::to_owned);
        bail!("dashboard refused {path} ({status}): {message}");
    }
    Ok(value)
}

fn when(unix: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(unix)
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| unix.to_string())
}

pub async fn run(args: Args, cfg: &Config, client: &Client) -> Result<()> {
    run_with_caller(args, cfg, client, || caller_in_ancestry(std::process::id())).await
}

async fn run_with_caller(
    args: Args,
    cfg: &Config,
    client: &Client,
    caller: impl FnOnce() -> Option<Caller>,
) -> Result<()> {
    // --socket can point at a different daemon. Require the CLI's own
    // ancestry too, then let tendd check the socket peer and tracked panes.
    // Check before even previewing a card or reading an external reply.
    if matches!(
        args.action,
        ExternalCmd::ApproveSend { .. } | ExternalCmd::Renew { .. } | ExternalCmd::Result { .. }
    ) {
        if caller() != Some(Caller::Person) {
            bail!("only the person at a local terminal can do this. Use the dashboard");
        }
        let response = client
            .call(&serde_json::json!({"protocol":tend::PROTOCOL_VERSION,"kind":"external_owner_check"}))
            .await
            .context("could not check the local caller with tendd; use the dashboard")?;
        if response["ok"] != true || response["external_owner"] != true {
            bail!(
                "{}",
                response["error"]
                    .as_str()
                    .unwrap_or("tendd did not verify a local person; use the dashboard")
            );
        }
    }

    match args.action {
        ExternalCmd::List => list(cfg).await,
        ExternalCmd::Approve {
            user_code,
            name,
            kind,
        } => approve(cfg, &user_code, &name, kind).await,
        ExternalCmd::Link { device, name, kind } => link(cfg, &device, &name, kind).await,
        ExternalCmd::Revoke { who } => revoke(cfg, &who).await,
        ExternalCmd::Engage {
            work,
            participant,
            input_level,
            expires,
            actions,
            host_node,
        } => {
            engage(
                cfg,
                &work,
                &participant,
                input_level,
                &expires,
                &actions,
                host_node.as_deref(),
            )
            .await
        }
        ExternalCmd::Engagements => engagements(cfg).await,
        ExternalCmd::Disengage { engagement } => disengage(cfg, &engagement).await,
        ExternalCmd::EndStandingText { who } => end_standing_text(cfg, &who).await,
        ExternalCmd::Assign {
            engagement,
            objective,
            criteria,
            inputs,
            basis,
            brief,
        } => {
            let cwd = std::env::current_dir().context("reading the current directory")?;
            let inputs = inputs
                .iter()
                .map(|spec| parse_input(spec))
                .collect::<Result<Vec<_>>>()?;
            let basis = basis.or_else(|| git_head(&cwd));
            let mut body = serde_json::json!({
                "engagement": engagement,
                "objective": objective,
                "acceptance_criteria": criteria,
                "inputs": inputs,
            });
            if let Some(basis) = basis {
                body["basis_revision"] = serde_json::json!(basis);
            }
            if let Some(brief) = brief {
                body["brief"] = serde_json::json!(brief);
            }
            let receipt = call(
                cfg,
                reqwest::Method::POST,
                "/api/external/assignments",
                Some(body),
            )
            .await?;
            println!("{}", receipt_line(&receipt));
            Ok(())
        }
        ExternalCmd::ApproveSend {
            outbound_id,
            confirm,
        } => approve_send::run(cfg, &outbound_id, confirm.as_deref()).await,
        ExternalCmd::Renew {
            outbound_id,
            confirm,
        } => approve_send::renew(cfg, &outbound_id, confirm.as_deref()).await,
        ExternalCmd::Result { outbound_id } => approve_send::result(cfg, &outbound_id).await,
        ExternalCmd::Outbound => outbound(cfg).await,
    }
}

/// One `--input`: `repo=<url>`, `excerpt=<path>[:<a>-<b>]`, or
/// `private_repo=<grant>`. An excerpt sends only its path (and optional line
/// range): the server reads the text itself, confined to the Work's checkout
/// binding, so the client cwd cannot smuggle in a file outside the Work.
fn parse_input(spec: &str) -> Result<Value> {
    let Some((kind, value)) = spec.split_once('=') else {
        bail!("--input {spec:?}: use repo=<url>, excerpt=<path>[:<start>-<end>] or private_repo=<grant>");
    };
    match kind {
        "repo" => Ok(serde_json::json!({ "kind": "repo", "url": value })),
        "private_repo" => Ok(serde_json::json!({ "kind": "private_repo", "grant": value })),
        "excerpt" => {
            let (path, lines) = match value.rsplit_once(':') {
                Some((path, lines)) if lines.contains('-') || lines.parse::<usize>().is_ok() => {
                    (path, Some(lines))
                }
                _ => (value, None),
            };
            // Send the path only; the server reads the text, confined to the
            // Work's checkout. `text` is empty here and the server overwrites
            // it — the client never resolves the file.
            let mut input = serde_json::json!({ "kind": "excerpt", "path": path, "text": "" });
            if let Some(lines) = lines {
                input["lines"] = serde_json::json!(lines);
            }
            Ok(input)
        }
        other => bail!("--input kind {other:?}: use repo, excerpt or private_repo"),
    }
}

fn git_head(cwd: &std::path::Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    let head = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && head.len() == 40).then_some(head)
}

/// The id in `row[key]`, unless it is missing or blank.
fn id_in<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row[key].as_str().filter(|id| !id.trim().is_empty())
}

/// Where a send stands, for an outbound row or an assign receipt. As on the
/// dashboard (`sendStatus` in `operators-admin.mjs`), "sent" needs the mailbox
/// request it became and "awaiting approval" the card to answer; without them
/// the relay still has work to do. Other states are shown as they are.
fn send_status(row: &Value) -> &str {
    match row["state"].as_str() {
        Some("sent") if id_in(row, "request_id").is_none() => "queued",
        Some("awaiting_approval") if id_in(row, "approval_request_id").is_none() => "queued",
        Some(state) => state,
        None => "?",
    }
}

/// The id to look a send up by: the mailbox request, or the approval card,
/// labelled, while there is no such request or it is not confirmed sent.
fn reference(row: &Value) -> Option<String> {
    let request = id_in(row, "request_id")
        .filter(|_| !matches!(send_status(row), "queued" | "awaiting_approval" | "sending"));
    match request {
        Some(id) => Some(format!("request {id}")),
        None => id_in(row, "approval_request_id").map(|id| format!("approval {id}")),
    }
}

/// What `assign` prints for its receipt.
fn receipt_line(receipt: &Value) -> String {
    format!(
        "{} {} → {}: {}{}",
        receipt["outbound_id"].as_str().unwrap_or("?"),
        send_status(receipt),
        receipt["recipient"].as_str().unwrap_or("?"),
        receipt["message"].as_str().unwrap_or(""),
        reference(receipt).map_or_else(String::new, |id| format!(" [{id}]"))
    )
}

async fn outbound(cfg: &Config) -> Result<()> {
    let value = call(cfg, reqwest::Method::GET, "/api/external/outbound", None).await?;
    let rows = value["outbound"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        println!("nothing sent or received in the last 30 days");
        return Ok(());
    }
    println!(
        "{:<36}  {:<10}  {:<18}  {:<16}  {:<20}  REFERENCE",
        "ID", "KIND", "STATE", "RECIPIENT", "UPDATED"
    );
    for row in rows {
        println!(
            "{:<36}  {:<10}  {:<18}  {:<16}  {:<20}  {}{}{}{}",
            row["id"].as_str().unwrap_or("?"),
            row["payload"]["type"].as_str().unwrap_or("?"),
            send_status(&row),
            format!("@{}", row["participant_name"].as_str().unwrap_or("?")),
            when(row["updated_at"].as_i64().unwrap_or_default()),
            reference(&row).unwrap_or_else(|| "-".to_owned()),
            unasked(&row),
            closed_because(&row),
            delivery(&row)
        );
    }
    Ok(())
}

/// A sent assignment may still be waiting in the participant's mailbox.
fn delivery(row: &Value) -> String {
    if row["renewable"] == true && matches!(send_status(row), "expired" | "refused") {
        return "  renewable".to_owned();
    }
    if send_status(row) != "sent" {
        return String::new();
    }
    let Some(status) = row["mailbox_status"].as_str() else {
        return String::new();
    };
    let reply = match (row["reply_received"].as_bool(), row["reply_read"].as_bool()) {
        (Some(true), Some(true)) => "  reply read",
        (Some(true), Some(false)) => "  reply unread",
        (Some(true), None) => "  reply received",
        (Some(false), _) => "  no reply",
        _ => "",
    };
    format!("  mailbox: {status}{reply}")
}

/// What an outbound row adds about asking: that nobody was asked, or what in
/// the text made it ask. Empty for every other row. `unasked` alone does not
/// mean sent: the server also sets it on rows still on their way or refused.
fn unasked(row: &Value) -> String {
    if row["unasked"] == true && send_status(row) == "sent" {
        return "  sent without asking".to_owned();
    }
    let found: Vec<String> = row["ask_findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|finding| finding.replace('_', " "))
        .collect();
    if found.is_empty() {
        String::new()
    } else {
        format!("  asked because of: {}", found.join(", "))
    }
}

/// Why a row was refused, or closed unanswered. The reason can quote other
/// text, so it stays on the row's line. It does not say "not sent": an older
/// build could refuse a row after its send. Empty for every other row.
fn closed_because(row: &Value) -> String {
    let closed = matches!(row["state"].as_str(), Some("refused" | "expired"));
    match row["note"].as_str() {
        Some(note) if closed => format!(
            "  reason: {}",
            crate::collaboration_output::sanitize_terminal(note)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        ),
        _ => String::new(),
    }
}

/// A participant's standing text setting, for its row. Empty when it is off
/// or its time is over (`now`). It never promises a send: an engagement's
/// first one needs the owner, and so does new text once the limit is used.
fn standing_text(participant: &Value, now: time::OffsetDateTime) -> String {
    let standing = &participant["standing_text"];
    let expires = standing["expires_at"].as_str().and_then(|at| {
        time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok()
    });
    match (expires, standing["daily_limit"].as_u64()) {
        (Some(expires), Some(limit)) if standing["enabled"] == true && expires > now => {
            let until = when(expires.unix_timestamp());
            let used = standing["used_24h"].as_u64().unwrap_or(limit);
            let count = format!("{used} of {limit} used in 24 hours");
            if used >= limit {
                format!("  new text asks you for now ({count}; setting on until {until})")
            } else {
                format!(
                    "  text can go without asking until {until}, after an engagement's first approved send ({count})"
                )
            }
        }
        _ => String::new(),
    }
}

async fn list(cfg: &Config) -> Result<()> {
    let value = call(
        cfg,
        reqwest::Method::GET,
        "/api/external/participants",
        None,
    )
    .await?;
    let participants = value["participants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if participants.is_empty() {
        println!("no external participants");
        return Ok(());
    }
    println!(
        "{:<40}  {:<16}  {:<6}  {:<20}  STATE",
        "ID", "NAME", "KIND", "CREATED"
    );
    for p in participants {
        let mut state = match p.get("revoked_at").and_then(Value::as_i64) {
            Some(at) => format!("revoked {}", when(at)),
            None => "live".to_owned(),
        };
        if let Some(device) = p.get("device").and_then(Value::as_str) {
            state = if p.get("device_paired").and_then(Value::as_bool) == Some(false) {
                format!("{state} (device {device} removed)")
            } else {
                format!("{state} (device {device})")
            };
        }
        println!(
            "{:<40}  {:<16}  {:<6}  {:<20}  {}",
            p["id"].as_str().unwrap_or("?"),
            p["name"].as_str().unwrap_or("?"),
            p["kind"].as_str().unwrap_or("?"),
            when(p["created_at"].as_i64().unwrap_or_default()),
            state + &standing_text(&p, time::OffsetDateTime::now_utc())
        );
    }
    if value["standing_text_unavailable"] == true {
        println!("whether text goes without asking could not be read");
    }
    Ok(())
}

async fn approve(cfg: &Config, user_code: &str, name: &str, kind: Kind) -> Result<()> {
    let body = serde_json::json!({
        "user_code": user_code,
        "external": true,
        "external_name": name,
        "external_kind": kind.as_str(),
    });
    let value = call(
        cfg,
        reqwest::Method::POST,
        "/api/devices/approve",
        Some(body),
    )
    .await?;
    let approved = &value["approved"];
    println!(
        "approved {} as {} ({})",
        approved["name"].as_str().unwrap_or(name),
        approved["principal"].as_str().unwrap_or("external"),
        kind.as_str()
    );
    Ok(())
}

async fn link(cfg: &Config, device: &str, name: &str, kind: Kind) -> Result<()> {
    let body = serde_json::json!({ "device": device, "name": name, "kind": kind.as_str() });
    let value = call(
        cfg,
        reqwest::Method::POST,
        "/api/external/participants/link",
        Some(body),
    )
    .await?;
    let participant = &value["participant"];
    println!(
        "linked {} ({}) to device {}",
        participant["name"].as_str().unwrap_or(name),
        participant["id"].as_str().unwrap_or("?"),
        participant["device"].as_str().unwrap_or(device)
    );
    Ok(())
}

async fn revoke(cfg: &Config, who: &str) -> Result<()> {
    let id = participant_id(cfg, who).await?;
    let path = format!("/api/external/participants/{id}/revoke");
    call(cfg, reqwest::Method::POST, &path, None).await?;
    println!("revoked {id}");
    Ok(())
}

async fn end_standing_text(cfg: &Config, who: &str) -> Result<()> {
    let id = participant_id(cfg, who).await?;
    let path = format!("/api/external/participants/{id}/end-standing-text");
    let value = call(cfg, reqwest::Method::POST, &path, None).await?;
    println!("new text to {id} asks you again");
    if value["unsent_left"].as_u64() != Some(0) {
        println!(
            "some text not sent yet could not be made into an approval card; Tend still asks before it goes, but run this again before you go back to an older version"
        );
    }
    Ok(())
}

/// The id of the participant named by id or name: the path routes take ids.
async fn participant_id(cfg: &Config, who: &str) -> Result<String> {
    let value = call(
        cfg,
        reqwest::Method::GET,
        "/api/external/participants",
        None,
    )
    .await?;
    let participants = value["participants"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let Some(id) = select_revoke_id(&participants, who)? else {
        bail!(
            "no external participant with id or name {who:?}; list them with `tend external list`"
        );
    };
    Ok(id)
}

/// Resolve the `tend external revoke <who>` argument to a single participant
/// id, or refuse. An exact id wins outright (ids are unique) — a retry after a
/// failed revoke should name the id so it targets the very same grant.
/// Otherwise match by name across *all* participants (live and locally
/// revoked). If more than one shares the name — e.g. the grant whose revoke
/// failed plus a newly approved live one of the same name — refuse and list
/// their ids: we must never silently revoke a *different* participant than the
/// owner meant and report success while the original grant stays active on
/// disk. `Ok(None)` when nothing matches.
fn select_revoke_id(participants: &[Value], who: &str) -> Result<Option<String>> {
    if let Some(p) = participants.iter().find(|p| p["id"].as_str() == Some(who)) {
        return Ok(p["id"].as_str().map(str::to_owned));
    }
    let matched: Vec<&Value> = participants
        .iter()
        .filter(|p| p["name"].as_str() == Some(who))
        .collect();
    if matched.len() > 1 {
        let ids: Vec<&str> = matched.iter().filter_map(|p| p["id"].as_str()).collect();
        bail!(
            "more than one external participant is named {who:?} ({}); name the exact one by id (tend external list)",
            ids.join(", ")
        );
    }
    Ok(matched
        .first()
        .and_then(|p| p["id"].as_str())
        .map(str::to_owned))
}

#[allow(clippy::too_many_arguments)]
async fn engage(
    cfg: &Config,
    work: &str,
    participant: &str,
    input_level: InputLevel,
    expires: &str,
    actions: &str,
    host_node: Option<&str>,
) -> Result<()> {
    let (workspace, work_id) = work
        .split_once('/')
        .with_context(|| format!("--work must be WORKSPACE/WORK, got {work:?}"))?;
    anyhow::ensure!(
        !workspace.is_empty() && !work_id.is_empty(),
        "--work must be WORKSPACE/WORK, got {work:?}"
    );
    let actions: Vec<String> = actions
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned)
        .collect();
    anyhow::ensure!(
        !actions.is_empty(),
        "name at least one action: --actions converse,text_result,patch"
    );
    let expires_at =
        time::OffsetDateTime::now_utc().unix_timestamp() + parse_duration_secs(expires)?;
    let mut body = serde_json::json!({
        "participant": participant,
        "workspace": workspace,
        "work": work_id,
        "expires_at": expires_at,
        "actions": actions,
        "input_level": input_level.as_str(),
    });
    if let Some(host) = host_node {
        body["host_node"] = serde_json::json!(host);
    }
    let value = call(
        cfg,
        reqwest::Method::POST,
        "/api/external/engagements",
        Some(body),
    )
    .await?;
    let engagement = &value["engagement"];
    println!(
        "opened engagement {} for {} on {}/{} until {}",
        engagement["id"].as_str().unwrap_or("?"),
        participant,
        workspace,
        work_id,
        when(engagement["expires_at"].as_i64().unwrap_or(expires_at))
    );
    Ok(())
}

async fn disengage(cfg: &Config, engagement: &str) -> Result<()> {
    let path = format!("/api/external/engagements/{engagement}/revoke");
    call(cfg, reqwest::Method::POST, &path, None).await?;
    println!("revoked engagement {engagement}");
    Ok(())
}

/// What the list says about an engagement at `now` (unix seconds).
fn engagement_state(engagement: &Value, now: i64) -> String {
    let at = |key: &str| engagement.get(key).and_then(Value::as_i64);
    match (at("revoked_at"), at("expires_at")) {
        (Some(revoked), _) => format!("revoked {}", when(revoked)),
        (None, Some(expires)) if expires <= now => "expired".to_owned(),
        _ => "live".to_owned(),
    }
}

async fn engagements(cfg: &Config) -> Result<()> {
    let value = call(cfg, reqwest::Method::GET, "/api/external/engagements", None).await?;
    let engagements = value["engagements"].as_array().cloned().unwrap_or_default();
    if engagements.is_empty() {
        println!("no engagements");
        return Ok(());
    }
    println!(
        "{:<42}  {:<40}  {:<18}  {:<20}  {:<10}  {:<24}  STATE",
        "ID", "PARTICIPANT", "WORK", "EXPIRES", "INPUT", "ACTIONS"
    );
    for e in engagements {
        let actions = e["actions"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        let state = engagement_state(&e, time::OffsetDateTime::now_utc().unix_timestamp());
        let work = format!(
            "{}/{}",
            e["workspace_id"].as_str().unwrap_or("?"),
            e["work_id"].as_str().unwrap_or("?")
        );
        println!(
            "{:<42}  {:<40}  {:<18}  {:<20}  {:<10}  {:<24}  {}",
            e["id"].as_str().unwrap_or("?"),
            e["participant_id"].as_str().unwrap_or("?"),
            work,
            when(e["expires_at"].as_i64().unwrap_or_default()),
            e["input_level"].as_str().unwrap_or("?"),
            actions,
            state
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_engagement_past_its_end_is_not_listed_live() {
        assert_eq!(engagement_state(&json!({"expires_at": 100}), 99), "live");
        assert_eq!(
            engagement_state(&json!({"expires_at": 100}), 100),
            "expired"
        );
        assert!(
            engagement_state(&json!({"expires_at": 100, "revoked_at": 50}), 200)
                .starts_with("revoked ")
        );
    }

    #[test]
    fn inputs_parse_and_excerpts_send_only_their_path() {
        let repo = parse_input("repo=https://example.test/r").unwrap();
        assert_eq!(repo["kind"], "repo");
        assert_eq!(repo["url"], "https://example.test/r");
        // An excerpt sends its path and (optional) line range only; the text is
        // empty for the server to fill from the Work's checkout.
        let excerpt = parse_input("excerpt=a.txt:2-3").unwrap();
        assert_eq!(excerpt["kind"], "excerpt");
        assert_eq!(excerpt["path"], "a.txt");
        assert_eq!(excerpt["text"], "");
        assert_eq!(excerpt["lines"], "2-3");
        let whole = parse_input("excerpt=a.txt").unwrap();
        assert_eq!(whole["path"], "a.txt");
        assert_eq!(whole["text"], "");
        assert!(whole.get("lines").is_none());
        let grant = parse_input("private_repo=key-1").unwrap();
        assert_eq!(grant["grant"], "key-1");
        assert!(parse_input("file=x").is_err());
        assert!(parse_input("nonsense").is_err());
    }

    #[test]
    fn a_row_says_when_nobody_was_asked_and_why_one_was() {
        assert_eq!(
            unasked(
                &json!({"state": "sent", "request_id": "r", "unasked": true, "ask_findings": []})
            ),
            "  sent without asking"
        );
        for row in [
            json!({"state": "sent", "unasked": true}),
            json!({"state": "sent", "request_id": " ", "unasked": true}),
            json!({"state": "sending", "request_id": "r", "unasked": true}),
            json!({"state": "awaiting_approval", "unasked": true}),
            json!({"state": "refused", "request_id": "r", "unasked": true}),
            json!({"unasked": true}),
        ] {
            assert_eq!(unasked(&row), "", "{row}");
        }
        assert_eq!(
            unasked(&json!({"ask_findings": ["email", "phone_or_id_number"]})),
            "  asked because of: email, phone or id number"
        );
        assert_eq!(unasked(&json!({"state": "sent"})), "");
    }

    #[test]
    fn a_send_without_its_request_or_card_is_queued() {
        for row in [
            json!({"state": "sent"}),
            json!({"state": "sent", "request_id": "", "approval_request_id": "a"}),
            json!({"state": "awaiting_approval", "request_id": "r"}),
            json!({"state": "awaiting_approval", "approval_request_id": null}),
        ] {
            assert_eq!(send_status(&row), "queued", "{row}");
        }
        assert_eq!(
            send_status(&json!({"state": "sent", "request_id": "r"})),
            "sent"
        );
        assert_eq!(
            send_status(&json!({"state": "awaiting_approval", "approval_request_id": "a"})),
            "awaiting_approval"
        );
        for state in ["sending", "declined", "expired", "refused", "inbound"] {
            assert_eq!(send_status(&json!({ "state": state })), state);
        }
        assert_eq!(send_status(&json!({})), "?");
    }

    #[test]
    fn a_receipt_names_the_card_until_it_is_sent() {
        let line = |state: &str, request: Value, card: Value| {
            receipt_line(&json!({
                "outbound_id": "xo_1", "state": state, "recipient": "@muse", "message": "m",
                "request_id": request, "approval_request_id": card,
            }))
        };
        assert_eq!(
            line("awaiting_approval", Value::Null, json!("a")),
            "xo_1 awaiting_approval → @muse: m [approval a]"
        );
        assert_eq!(
            line("sending", json!("r"), json!("a")),
            "xo_1 sending → @muse: m [approval a]"
        );
        assert_eq!(
            line("sent", json!("r"), json!("a")),
            "xo_1 sent → @muse: m [request r]"
        );
        assert_eq!(
            line("sent", Value::Null, Value::Null),
            "xo_1 queued → @muse: m"
        );
    }

    #[test]
    fn a_refused_or_expired_row_says_why_on_one_line() {
        assert_eq!(
            closed_because(&json!({"state": "refused", "note": "the engagement\nended\u{1b}[2J"})),
            "  reason: the engagement ended\\x1b[2J"
        );
        assert_eq!(
            closed_because(&json!({"state": "expired", "note": "the card closed"})),
            "  reason: the card closed"
        );
        assert_eq!(closed_because(&json!({"state": "refused"})), "");
        // `sent` keeps a working note of its own; a decline explains itself.
        assert_eq!(
            closed_because(&json!({"state": "sent", "note": "dispatching"})),
            ""
        );
        assert_eq!(
            closed_because(&json!({"state": "declined", "note": "declined by the owner"})),
            ""
        );
    }

    #[test]
    fn a_standing_setting_shows_only_while_it_lets_text_go() {
        let now = time::OffsetDateTime::from_unix_timestamp(1_000_000).unwrap();
        let row = |enabled: bool, expires: &str| {
            json!({"standing_text": {
                "enabled": enabled, "expires_at": expires, "daily_limit": 10, "used_24h": 3,
            }})
        };
        let shown = standing_text(&row(true, "1970-02-01T00:00:00Z"), now);
        assert!(shown.contains("can go without asking until"), "{shown}");
        assert!(shown.contains("first approved send"), "{shown}");
        assert!(shown.contains("(3 of 10 used in 24 hours)"), "{shown}");
        // With the limit used, or its count missing, new text asks.
        for used in [json!(10), json!(11), Value::Null] {
            let mut full = row(true, "1970-02-01T00:00:00Z");
            full["standing_text"]["used_24h"] = used;
            let shown = standing_text(&full, now);
            assert!(shown.contains("new text asks you"), "{shown}");
            assert!(!shown.contains("without asking"), "{shown}");
        }
        assert_eq!(standing_text(&row(true, "1970-01-02T00:00:00Z"), now), "");
        assert_eq!(standing_text(&row(false, "1970-02-01T00:00:00Z"), now), "");
        assert_eq!(standing_text(&json!({"standing_text": null}), now), "");
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration_secs("7d").unwrap(), 7 * 86_400);
        assert_eq!(parse_duration_secs("48h").unwrap(), 48 * 3_600);
        assert_eq!(parse_duration_secs("30m").unwrap(), 30 * 60);
        assert_eq!(parse_duration_secs("45s").unwrap(), 45);
        assert_eq!(parse_duration_secs("120").unwrap(), 120);
        assert!(parse_duration_secs("0d").is_err());
        assert!(parse_duration_secs("").is_err());
        assert!(parse_duration_secs("abc").is_err());
    }

    #[test]
    fn origin_folds_wildcard_to_loopback() {
        let origin_for = |bind: Option<&str>| {
            let mut cfg = Config::default();
            cfg.dashboard.bind = bind.map(str::to_owned);
            origin(&cfg)
        };
        assert_eq!(origin_for(None), "http://127.0.0.1:7878");
        assert_eq!(origin_for(Some("0.0.0.0:8080")), "http://127.0.0.1:8080");
        assert_eq!(origin_for(Some("127.0.0.1:9000")), "http://127.0.0.1:9000");
    }

    #[test]
    fn loopback_hosts_are_recognised() {
        for host in [
            "127.0.0.1",
            "::1",
            "[::1]",
            "localhost",
            "LOCALHOST",
            "127.5.5.5",
        ] {
            assert!(is_loopback_host(host), "{host} is loopback");
        }
        for host in [
            "0.0.0.0",
            "10.0.0.1",
            "192.168.1.2",
            "example.com",
            "8.8.8.8",
            "::",
        ] {
            assert!(!is_loopback_host(host), "{host} is not loopback");
        }
    }

    #[test]
    fn revoke_by_name_refuses_when_a_duplicate_name_exists() {
        // A revoke whose durable marker failed leaves the grant locally
        // revoked but still active on disk. If the owner later approves a new
        // live participant of the same name and retries `revoke <name>`, the
        // CLI must NOT silently pick the live one (revoking the wrong grant and
        // reporting success while the original stays active). It refuses and
        // lists the ids so the owner retries with the exact id.
        let participants = vec![
            json!({ "id": "external_old", "name": "dots", "revoked_at": 1 }),
            json!({ "id": "external_new", "name": "dots", "revoked_at": null }),
        ];
        let err = select_revoke_id(&participants, "dots")
            .expect_err("a duplicate name must be refused, never silently resolved");
        let msg = format!("{err}");
        assert!(
            msg.contains("external_old") && msg.contains("external_new"),
            "the refusal lists both ids, got: {msg}"
        );
        // An exact id still resolves to that very grant (the retry route).
        assert_eq!(
            select_revoke_id(&participants, "external_old").unwrap(),
            Some("external_old".to_owned()),
            "an exact id targets the same grant the revoke failed on"
        );
        // A single match by name (no duplicate) still resolves.
        let one = vec![json!({ "id": "external_solo", "name": "mono", "revoked_at": null })];
        assert_eq!(
            select_revoke_id(&one, "mono").unwrap(),
            Some("external_solo".to_owned())
        );
    }

    #[tokio::test]
    async fn call_refuses_a_non_loopback_dashboard() {
        // A bind on a routable address must never see the bearer token over
        // http: the call fails before any request is built.
        let mut cfg = Config::default();
        cfg.dashboard.bind = Some("10.0.0.1:7878".into());
        cfg.dashboard.token = Some("s3cret".into());
        let err = call(
            &cfg,
            reqwest::Method::GET,
            "/api/external/participants",
            None,
        )
        .await
        .expect_err("a non-loopback host must be refused");
        let msg = format!("{err}");
        assert!(
            msg.contains("loopback"),
            "the refusal names the loopback rule, got: {msg}"
        );
    }
}
