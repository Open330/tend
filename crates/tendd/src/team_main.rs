use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Serve the Tend Team workspace pilot")]
struct Args {
    /// Local listener behind the team origin's TLS reverse proxy.
    #[arg(long, default_value = "127.0.0.1:7880")]
    bind: SocketAddr,
    /// Dedicated public origin (HTTPS unless loopback).
    #[arg(long)]
    public_url: String,
    /// Issuer for the team-specific OIDC client.
    #[arg(long)]
    issuer: String,
    #[arg(long)]
    client_id: String,
    /// Environment variable containing the OIDC client secret, when required.
    #[arg(long)]
    client_secret_env: Option<String>,
    /// Exact OIDC subject allowed to create workspaces.
    #[arg(long)]
    owner_subject: String,
    /// Team SQLite file inside a private service data directory.
    #[arg(long)]
    database: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    tend::team::http::serve(tend::team::http::Config {
        bind: args.bind,
        public_url: &args.public_url,
        issuer: &args.issuer,
        client_id: &args.client_id,
        client_secret_env: args.client_secret_env.as_deref(),
        owner_subject: &args.owner_subject,
        database: &args.database,
    })
    .await
    .map_err(anyhow::Error::from_boxed)
}
