//! `tend fleet hub-key` and `tend fleet trust-hub`: enrol the Fleet hubs
//! whose owner attestations this host accepts
//! (`docs/design/paired-device-provenance.md`).
//!
//! `hub-key` (on the hub) prints this dashboard's node id, public key and
//! fingerprint, and the line to run on each target. `trust-hub` (on the
//! target) asks this host's tendd over its socket, so it works on a host
//! without a dashboard. tendd refuses a caller under an agent and, on macOS,
//! one over SSH; a change needs the one-time enrolment code tendd keeps in a
//! private file: the person reads it themselves and types it here (never
//! echoed). No Tend tool returns the code, so no Tend tool an agent drives
//! can enrol a hub on its own. `--dashboard` keeps the older route through
//! this host's own dashboard, authorized by the dashboard token typed on the
//! terminal.
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::io::{IsTerminal, Write};
use tend::config::Config;
use tend::ipc::Client;
use tend::owner_attestation::{fingerprint, plausible_public_key, TrustPaths, TrustedHubRequest};

#[derive(Debug, Args)]
pub(crate) struct TrustHubArgs {
    #[command(subcommand)]
    command: TrustHubCommand,
    /// Go through this host's own dashboard and its token (typed on the
    /// terminal) instead of tendd and the enrolment code.
    #[arg(long, global = true)]
    dashboard: bool,
}

#[derive(Debug, Subcommand)]
enum TrustHubCommand {
    /// Accept owner attestations from a Fleet hub. Run it yourself in a
    /// terminal on this host: it asks for the one-time enrolment code,
    /// which you read with `cat` from the file it names, in a terminal no
    /// agent watches. From elsewhere, `ssh -t` reaches a Linux host. A Mac
    /// refuses this over SSH: use a terminal on that Mac itself, or
    /// --dashboard.
    Add {
        /// The hub's node id (`tend fleet hub-key` on the hub).
        node_id: String,
        /// The hub's public key (`tend fleet hub-key` on the hub).
        public_key: String,
        /// A name for the hub.
        #[arg(long)]
        label: Option<String>,
        /// Change the key of a hub this host already trusts.
        #[arg(long)]
        replace: bool,
    },
    /// List the hubs this host trusts.
    List,
    /// Stop trusting a hub; takes effect at once. Asks for the enrolment
    /// code, and like `add` is refused over SSH on a Mac.
    Remove { node_id: String },
}

/// `tend fleet hub-key`.
pub(crate) fn hub_key() -> Result<()> {
    let paths = TrustPaths::default_paths().context("no data directory is available")?;
    let public = std::fs::read_to_string(paths.hub_public_key()).with_context(|| {
        format!(
            "no Fleet hub key at {} yet: it is created when tendd starts its dashboard",
            paths.hub_public_key().display()
        )
    })?;
    let public = public.trim();
    let node = tend::fleet::load_or_create_node_id(&paths.node_id)?;
    let label = tend::fleet::local_hostname().unwrap_or_else(|| "hub".into());
    println!("node id:     {node}");
    println!("public key:  {public}");
    println!("fingerprint: {}", fingerprint(public));
    println!();
    println!("On each Fleet host that should take this hub's paired devices as you:");
    println!("  tend fleet trust-hub add {node} {public} --label {label}");
    Ok(())
}

/// The secret `trust-hub` asks for, by the route it goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Secret {
    /// tendd's one-time code (the default).
    EnrolmentCode,
    /// The dashboard's token (`--dashboard`).
    DashboardToken,
}

/// Why nothing was asked without a terminal, and where to run it instead.
/// tendd on a Mac refuses the code over SSH, terminal or not; the
/// dashboard's token goes to the dashboard, which takes it from anywhere.
fn no_terminal(secret: Secret, macos: bool) -> String {
    let (what, wherefrom) = match (secret, macos) {
        (Secret::EnrolmentCode, true) => (
            "the enrolment code",
            "in a terminal on this Mac itself, not over SSH, or use --dashboard",
        ),
        (Secret::EnrolmentCode, false) => {
            ("the enrolment code", "(over `ssh -t` for another host)")
        }
        (Secret::DashboardToken, _) => ("the dashboard token", "(over `ssh -t` for another host)"),
    };
    format!("tend fleet trust-hub asks for {what} on a terminal; run it yourself {wherefrom}")
}

fn require_terminal(secret: Secret) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!(no_terminal(secret, cfg!(target_os = "macos")));
    }
    Ok(())
}

/// Ask for a secret on the terminal without echoing it.
fn ask_secret(secret: Secret, prompt: &str) -> Result<String> {
    require_terminal(secret)?;
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let secret = read_hidden()?;
    eprintln!();
    if secret.is_empty() {
        bail!("nothing typed; nothing changed");
    }
    Ok(secret)
}

fn ask_token() -> Result<String> {
    ask_secret(
        Secret::DashboardToken,
        "This host's dashboard token (not shown): ",
    )
}

fn ask_code(code_path: &str) -> Result<String> {
    eprintln!("Type this host's one-time enrolment code. Read it yourself in a terminal no");
    eprintln!("agent watches (it is replaced once used):  cat '{code_path}'");
    ask_secret(Secret::EnrolmentCode, "Enrolment code (not shown): ")
}

/// One line from the terminal without echoing it, so the token never lands
/// in the pane's scrollback (which Tend's capture tools can read).
fn read_hidden() -> Result<String> {
    use crossterm::event::{read, Event, KeyCode, KeyEventKind, KeyModifiers};
    crossterm::terminal::enable_raw_mode()?;
    let result = (|| -> Result<String> {
        let mut token = String::new();
        loop {
            if let Event::Key(key) = read()? {
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                match key.code {
                    KeyCode::Enter => return Ok(token.trim().to_owned()),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        bail!("cancelled; nothing changed")
                    }
                    KeyCode::Char(c) => token.push(c),
                    KeyCode::Backspace => {
                        token.pop();
                    }
                    KeyCode::Esc => bail!("cancelled; nothing changed"),
                    _ => {}
                }
            }
        }
    })();
    crossterm::terminal::disable_raw_mode()?;
    result
}

fn print_hubs(value: &Value) {
    let hubs = value["hubs"].as_array().cloned().unwrap_or_default();
    if hubs.is_empty() {
        println!("No trusted Fleet hubs.");
    }
    for hub in hubs {
        println!(
            "{}  {}  {}",
            hub["node_id"].as_str().unwrap_or("?"),
            hub["fingerprint"].as_str().unwrap_or("?"),
            hub["label"].as_str().unwrap_or("")
        );
    }
}

fn fingerprint_of<'a>(listing: &'a Value, node: &str) -> Option<&'a str> {
    listing["hubs"]
        .as_array()?
        .iter()
        .find(|hub| hub["node_id"].as_str() == Some(node))
        .and_then(|hub| hub["fingerprint"].as_str())
}

/// Say what `add` will do, against the hubs trusted now: a hub already
/// trusted with another key is refused unless `--replace` (checked here
/// too, so an older dashboard that would replace silently does not).
fn announce_add(listing: &Value, node_id: &str, print: &str, replace: bool) -> Result<()> {
    if let Some(old) = fingerprint_of(listing, node_id) {
        if !old.eq_ignore_ascii_case(print) {
            if !replace {
                bail!(
                    "hub {node_id} is already trusted with key {old}, not {print}; \
                     pass --replace to change its key"
                );
            }
            eprintln!("Replacing hub {node_id}'s key {old} with {print}.");
        }
    }
    eprintln!("Hub {node_id}, key fingerprint {print}.");
    eprintln!("Check it against `tend fleet hub-key` on the hub before you go on.");
    Ok(())
}

/// Name the hub `remove` will drop, or refuse one not trusted.
fn announce_remove(listing: &Value, node_id: &str) -> Result<()> {
    let Some(print) = fingerprint_of(listing, node_id) else {
        bail!("this host does not trust hub {node_id}");
    };
    eprintln!("Removing hub {node_id} (key {print}).");
    Ok(())
}

pub(crate) async fn run(args: TrustHubArgs, client: &Client, cfg: &Config) -> Result<()> {
    if args.dashboard {
        return run_dashboard(args.command, cfg).await;
    }
    let hello = client
        .hello(std::time::Duration::from_secs(3))
        .await
        .context("reaching tendd on this host (is it running?)")?;
    if !hello
        .capabilities
        .iter()
        .any(|c| c == tend::owner_attestation::DAEMON_TRUST_LOCAL_CAPABILITY)
    {
        bail!(
            "tendd on this host is too old to change Fleet hub trust itself; upgrade tend here, \
             or use --dashboard if this host runs a dashboard"
        );
    }
    let listing = client.trusted_hubs_list().await?;
    let code_path = listing["code_path"].as_str().unwrap_or("?").to_owned();
    match args.command {
        TrustHubCommand::List => print_hubs(&listing),
        TrustHubCommand::Add {
            node_id,
            public_key,
            label,
            replace,
        } => {
            if !plausible_public_key(&public_key) {
                bail!("that is not a hub public key (see `tend fleet hub-key` on the hub)");
            }
            require_terminal(Secret::EnrolmentCode)?;
            let node_id = node_id.trim().to_owned();
            let print = fingerprint(&public_key);
            announce_add(&listing, &node_id, &print, replace)?;
            let code = ask_code(&code_path)?;
            let hub = TrustedHubRequest {
                node_id,
                fingerprint: print,
                public_key: public_key.trim().to_owned(),
                label,
                replace,
            };
            let value = client.trusted_hub_add(&hub, &code).await?;
            println!("Trusted. Paired devices of that hub now reach agents here as you.");
            print_hubs(&value);
        }
        TrustHubCommand::Remove { node_id } => {
            let node_id = node_id.trim().to_owned();
            announce_remove(&listing, &node_id)?;
            require_terminal(Secret::EnrolmentCode)?;
            let code = ask_code(&code_path)?;
            let value = client.trusted_hub_remove(&node_id, &code).await?;
            println!("Removed.");
            print_hubs(&value);
        }
    }
    Ok(())
}

async fn run_dashboard(command: TrustHubCommand, cfg: &Config) -> Result<()> {
    let path = "/api/fleet/trusted-hubs";
    match command {
        TrustHubCommand::List => {
            let token = ask_token()?;
            let value =
                crate::external_cli::call_with(cfg, &token, reqwest::Method::GET, path, None)
                    .await?;
            print_hubs(&value);
        }
        TrustHubCommand::Add {
            node_id,
            public_key,
            label,
            replace,
        } => {
            if !plausible_public_key(&public_key) {
                bail!("that is not a hub public key (see `tend fleet hub-key` on the hub)");
            }
            let node_id = node_id.trim().to_owned();
            let print = fingerprint(&public_key);
            let token = ask_token()?;
            let listing =
                crate::external_cli::call_with(cfg, &token, reqwest::Method::GET, path, None)
                    .await?;
            announce_add(&listing, &node_id, &print, replace)?;
            let mut body = json!({
                "node_id": node_id,
                "public_key": public_key,
                "fingerprint": print,
                "label": label,
            });
            // Only when asked: an older dashboard refuses unknown fields.
            if replace {
                body["replace"] = json!(true);
            }
            let value = crate::external_cli::call_with(
                cfg,
                &token,
                reqwest::Method::POST,
                path,
                Some(body),
            )
            .await?;
            println!("Trusted. Paired devices of that hub now reach agents here as you.");
            print_hubs(&value);
        }
        TrustHubCommand::Remove { node_id } => {
            let token = ask_token()?;
            let listing =
                crate::external_cli::call_with(cfg, &token, reqwest::Method::GET, path, None)
                    .await?;
            announce_remove(&listing, node_id.trim())?;
            let value = crate::external_cli::call_with(
                cfg,
                &token,
                reqwest::Method::DELETE,
                &format!("{path}/{}", node_id.trim()),
                None,
            )
            .await?;
            println!("Removed.");
            print_hubs(&value);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing() -> Value {
        json!({"hubs": [{"node_id": "n1", "fingerprint": "aaaa-bbbb-cccc-dddd", "label": "mini"}]})
    }

    /// tendd on a Mac refuses the code over SSH, so nothing may send the
    /// person there; a Linux host and the dashboard's token take it.
    #[test]
    fn ssh_is_suggested_only_where_it_is_accepted() {
        let mac = no_terminal(Secret::EnrolmentCode, true);
        assert!(!mac.contains("ssh -t"), "{mac}");
        assert!(mac.contains("not over SSH"), "{mac}");
        assert!(mac.contains("--dashboard"), "{mac}");
        for (secret, macos) in [
            (Secret::EnrolmentCode, false),
            (Secret::DashboardToken, false),
            (Secret::DashboardToken, true),
        ] {
            let text = no_terminal(secret, macos);
            assert!(text.contains("over `ssh -t`"), "{text}");
        }

        let mut command = TrustHubArgs::augment_args(clap::Command::new("trust-hub"));
        let help = command
            .find_subcommand_mut("add")
            .unwrap()
            .render_long_help()
            .to_string();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(help.contains("`ssh -t` reaches a Linux host"), "{help}");
        assert!(help.contains("A Mac refuses this over SSH"), "{help}");
    }

    #[test]
    fn a_new_key_for_a_trusted_hub_needs_replace() {
        assert!(announce_add(&listing(), "n2", "1111-2222-3333-4444", false).is_ok());
        assert!(announce_add(&listing(), "n1", "AAAA-BBBB-CCCC-DDDD", false).is_ok());
        let refused = announce_add(&listing(), "n1", "1111-2222-3333-4444", false).unwrap_err();
        assert!(refused.to_string().contains("--replace"), "{refused}");
        assert!(announce_add(&listing(), "n1", "1111-2222-3333-4444", true).is_ok());
        assert!(announce_remove(&listing(), "n1").is_ok());
        assert!(announce_remove(&listing(), "n2").is_err());
    }
}
