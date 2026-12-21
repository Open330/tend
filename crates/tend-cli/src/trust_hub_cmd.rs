//! `tend fleet hub-key` and `tend fleet trust-hub`: enrol the Fleet hubs
//! whose owner attestations this host accepts
//! (`docs/design/paired-device-provenance.md`).
//!
//! `hub-key` (on the hub) prints this dashboard's node id, public key and
//! fingerprint, and the line to run on each target. `trust-hub` (on the
//! target) calls this host's own dashboard, which changes trust only for an
//! authenticated operator. It asks the person for the dashboard token on the
//! terminal and never reads it from `config.toml` or the environment, so no
//! Tend tool an agent drives can enrol a hub on its own.
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Write};
use tend::config::Config;
use tend::owner_attestation::{fingerprint, plausible_public_key, TrustPaths};

#[derive(Debug, Args)]
pub(crate) struct TrustHubArgs {
    #[command(subcommand)]
    command: TrustHubCommand,
}

#[derive(Debug, Subcommand)]
enum TrustHubCommand {
    /// Accept owner attestations from a Fleet hub (asks for the dashboard
    /// token on the terminal).
    Add {
        /// The hub's node id (`tend fleet hub-key` on the hub).
        node_id: String,
        /// The hub's public key (`tend fleet hub-key` on the hub).
        public_key: String,
        /// A name for the hub.
        #[arg(long)]
        label: Option<String>,
    },
    /// List the hubs this host trusts.
    List,
    /// Stop trusting a hub; takes effect at once.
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

fn ask_token() -> Result<String> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!(
            "tend fleet trust-hub asks for the dashboard token on a terminal; run it yourself \
             (over `ssh -t` for another host), or use the dashboard's Access page"
        );
    }
    eprint!("This host's dashboard token (input is shown): ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let token = line.trim().to_owned();
    if token.is_empty() {
        bail!("no token given; nothing changed");
    }
    Ok(token)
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

pub(crate) async fn run(args: TrustHubArgs, cfg: &Config) -> Result<()> {
    let path = "/api/fleet/trusted-hubs";
    match args.command {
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
        } => {
            if !plausible_public_key(&public_key) {
                bail!("that is not a hub public key (see `tend fleet hub-key` on the hub)");
            }
            let print = fingerprint(&public_key);
            eprintln!("Hub {node_id}, key fingerprint {print}.");
            eprintln!("Check it against `tend fleet hub-key` on the hub.");
            let token = ask_token()?;
            let value = crate::external_cli::call_with(
                cfg,
                &token,
                reqwest::Method::POST,
                path,
                Some(json!({
                    "node_id": node_id,
                    "public_key": public_key,
                    "fingerprint": print,
                    "label": label,
                })),
            )
            .await?;
            println!("Trusted. Paired devices of that hub now reach agents here as you.");
            print_hubs(&value);
        }
        TrustHubCommand::Remove { node_id } => {
            let token = ask_token()?;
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
