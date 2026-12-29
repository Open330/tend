//! Host inventory and non-interactive Tend Fleet commands.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use comfy_table::presets::UTF8_BORDERS_ONLY;
use comfy_table::{Cell, ColumnConstraint, ContentArrangement, Table, Width};
use tend::config::{FleetConnectPolicy, FleetHostConfig};
use tend::fleet::{
    drain_bounded, read_bounded_line, sanitize_terminal_text, validate_label_key,
    validate_label_value, FleetHostSnapshot, FleetHostState, FleetOperation, GlobalPaneRef,
    HostAccessMode, LabelSelector, RelayFrame, FLEET_MAX_DIAGNOSTIC_BYTES, FLEET_MAX_FRAME_BYTES,
    FLEET_PROTOCOL_VERSION, LOCAL_HOST_ALIAS, LOCAL_MANAGED_LABELS,
};
use tend::ipc::Client;
use tend::work_control::shell_quote;
use tend::{Config, PaneKey};
use tokio::io::BufReader;
use tokio::process::Command;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
enum HostOutputArg {
    #[default]
    Table,
    Wide,
    Json,
}

#[derive(Debug, Args)]
struct HostTableArgs {
    #[arg(short = 'l', long = "selector")]
    selector: Option<String>,
    /// Output format: table (default), wide, or json.
    #[arg(short = 'o', long = "output", value_enum, value_name = "FORMAT")]
    output: Option<HostOutputArg>,
    /// Backwards-compatible alias for `-o json`.
    #[arg(long, conflicts_with = "output")]
    json: bool,
    /// Append all Kubernetes-style labels to the human table.
    #[arg(long, conflicts_with = "json")]
    show_labels: bool,
    /// Append selected label values as columns, for example `-L environment,region`.
    #[arg(
        short = 'L',
        long = "label-columns",
        value_delimiter = ',',
        value_name = "KEYS",
        conflicts_with = "json"
    )]
    label_columns: Vec<String>,
}

impl HostTableArgs {
    fn output(&self) -> HostOutputArg {
        if self.json {
            HostOutputArg::Json
        } else {
            self.output.unwrap_or_default()
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct HostArgs {
    #[command(subcommand)]
    command: HostCommand,
}

#[derive(Debug, Subcommand)]
enum HostCommand {
    /// Register or update one OpenSSH Host alias.
    Add {
        alias: String,
        ssh: String,
        #[arg(long = "label", value_name = "KEY=VALUE")]
        labels: Vec<String>,
        #[arg(long = "annotation", value_name = "KEY=VALUE")]
        annotations: Vec<String>,
        #[arg(long, value_enum, default_value_t = AccessArg::Observe)]
        mode: AccessArg,
        #[arg(long, value_enum, default_value_t = ConnectArg::Auto)]
        connect: ConnectArg,
        #[arg(long, default_value = "tend")]
        tend_path: String,
        #[arg(long)]
        remote_socket: Option<PathBuf>,
        /// Replace an existing host entry.
        #[arg(long)]
        overwrite: bool,
    },
    /// List inventory and live connection state.
    List {
        #[command(flatten)]
        table: HostTableArgs,
    },
    /// Show one host's full configuration and live metadata.
    Show { alias: String },
    /// Remove a host from the central inventory.
    Remove { alias: String },
    /// Add, replace, or remove labels (`key=value`; trailing `key-` removes).
    #[command(visible_alias = "tag")]
    Label {
        alias: String,
        changes: Vec<String>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Add, replace, or remove annotations (`key=value`; trailing `key-` removes).
    Annotate {
        alias: String,
        changes: Vec<String>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Enable a configured host.
    Enable { alias: String },
    /// Disable a configured host without removing its metadata.
    Disable { alias: String },
    /// Verify OpenSSH trust/auth, remote tend, daemon IPC, and protocol.
    Doctor {
        alias: String,
        #[arg(long, default_value_t = 10)]
        timeout_secs: u64,
    },
}

#[derive(Debug, Args)]
pub(crate) struct FleetArgs {
    #[command(subcommand)]
    command: FleetCommand,
}

#[derive(Debug, Subcommand)]
enum FleetCommand {
    /// Compare or apply selected settings across registered Fleet hosts.
    Sync(crate::fleet_sync::Args),
    #[command(hide = true)]
    SyncReceive,
    /// Manage local/SSH host inventory and Kubernetes-style metadata.
    Host(HostArgs),
    /// Print the aggregated host/session/window/pane state.
    Status {
        /// List the cards in each project and host group.
        #[arg(long, conflicts_with = "why")]
        expand_turn: bool,
        /// Explain the decision queue using counts only.
        #[arg(long)]
        why: bool,
        /// Show how much of each host's decision queue was read, not its cards.
        ///
        /// complete: read whole. partial: some or all of it was not read,
        /// because it was truncated, a read failed or a kind is missing;
        /// cards from external participants count too. unavailable: the host
        /// is not connected or nothing was read. unknown: nothing says, as
        /// with an older tendd that does not report each host.
        /// Only complete can mean that nothing is waiting there. The host's
        /// state and last seen time come from the Fleet snapshot; connected
        /// does not mean that its queue was read.
        #[arg(long, conflicts_with_all = ["why", "expand_turn", "show_labels", "label_columns"])]
        coverage: bool,
        /// Always list this host, as missing when the Fleet snapshot lacks it
        /// (repeatable). Never connects to it.
        #[arg(long, value_name = "ALIAS", requires = "coverage")]
        expect_host: Vec<String>,
        #[command(flatten)]
        table: HostTableArgs,
    },
    /// Print this dashboard's Fleet hub key and how to trust it elsewhere.
    HubKey,
    /// Manage the Fleet hubs whose paired devices reach agents here as you.
    TrustHub(crate::trust_hub_cmd::TrustHubArgs),
    /// Open the central host/session/window/pane TUI.
    Watch {
        #[arg(short = 'l', long = "selector")]
        selector: Option<String>,
        /// Show agents without an attached multiplexer pane.
        #[arg(long)]
        include_paneless: bool,
        /// Default hierarchy depth, shared with `tend watch`.
        #[arg(long, value_enum)]
        view: Option<crate::WatchViewArg>,
        /// Tree or swarm presentation, shared with `tend watch`.
        #[arg(long, value_enum)]
        layout: Option<crate::WatchLayoutArg>,
        /// One-shot sibling ordering, shared with `tend watch`.
        #[arg(long, value_enum)]
        sort: Option<crate::WatchSortArg>,
        /// One-shot visual theme override.
        #[arg(long, value_enum)]
        theme: Option<crate::theme::ThemeArg>,
    },
    /// Connect an on-demand host.
    Connect { host: String },
    /// Close the persistent relay for one host.
    Disconnect { host: String },
    /// Force a fresh full snapshot.
    Refresh { host: String },
    /// List panes on a local or remote Fleet host with collision-free keys.
    Panes {
        host: String,
        #[arg(long)]
        json: bool,
    },
    /// Capture one exact pane on a local or remote Fleet host.
    Capture { host: String, pane: String },
    /// Send text to one exact agent pane on a named Fleet host.
    Send {
        host: String,
        pane: String,
        text: String,
        #[arg(long, default_value_t = true)]
        submit: bool,
    },
    /// Attach to one exact pane directly when local, or through a separate SSH TTY.
    Attach {
        host: String,
        pane: String,
        /// Temporarily fit and zoom a tmux pane to this terminal, restoring
        /// the previous window policy and zoom state on detach.
        #[arg(long)]
        fit: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AccessArg {
    Observe,
    Control,
}

impl From<AccessArg> for HostAccessMode {
    fn from(value: AccessArg) -> Self {
        match value {
            AccessArg::Observe => Self::Observe,
            AccessArg::Control => Self::Control,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ConnectArg {
    Auto,
    OnDemand,
}

impl From<ConnectArg> for FleetConnectPolicy {
    fn from(value: ConnectArg) -> Self {
        match value {
            ConnectArg::Auto => Self::Auto,
            ConnectArg::OnDemand => Self::OnDemand,
        }
    }
}

#[allow(clippy::too_many_lines)] // explicit CLI subcommand dispatch table
pub(crate) async fn run_host(
    args: HostArgs,
    client: &Client,
    cfg: &Config,
    config_path: Option<&Path>,
) -> Result<()> {
    match args.command {
        HostCommand::Add {
            alias,
            ssh,
            labels,
            annotations,
            mode,
            connect,
            tend_path,
            remote_socket,
            overwrite,
        } => {
            let path = config_path.context("no config directory is available on this system")?;
            validate_label_value(&alias).map_err(anyhow::Error::msg)?;
            if alias == LOCAL_HOST_ALIAS {
                bail!(
                    "host alias '{LOCAL_HOST_ALIAS}' is reserved for this node; use `tend fleet host label local` or `tend fleet host annotate local`"
                );
            }
            if cfg.fleet.hosts.contains_key(&alias) && !overwrite {
                bail!("host '{alias}' already exists; pass --overwrite to replace it");
            }
            let host = FleetHostConfig {
                ssh,
                tend_path,
                remote_socket,
                enabled: true,
                connect: connect.into(),
                mode: mode.into(),
                labels: parse_pairs(&labels, false)?,
                annotations: parse_pairs(&annotations, true)?,
            };
            edit_config(path, |document| upsert_host(document, &alias, &host))?;
            println!(
                "{} host {alias} in {}",
                if overwrite { "updated" } else { "added" },
                path.display()
            );
            request_reload(client).await;
            Ok(())
        }
        HostCommand::List { table } => {
            let selector = parse_selector(table.selector.as_deref())?;
            let live = client.fleet_snapshot(selector.as_deref()).await.ok();
            let hosts = inventory_with_live(cfg, live.as_ref(), selector.as_deref())?;
            match table.output() {
                HostOutputArg::Json => println!("{}", serde_json::to_string_pretty(&hosts)?),
                output => print_hosts(&hosts, output, &table.label_columns, table.show_labels),
            }
            Ok(())
        }
        HostCommand::Show { alias } => {
            if alias == LOCAL_HOST_ALIAS {
                let live = client.fleet_snapshot(None).await.ok().and_then(|snapshot| {
                    snapshot
                        .hosts
                        .into_iter()
                        .find(|item| item.alias == LOCAL_HOST_ALIAS)
                });
                println!("alias:       {LOCAL_HOST_ALIAS}");
                println!("transport:   local (in-process)");
                println!("mode:        Control");
                println!("connect:     Always");
                println!("enabled:     true");
                println!("labels:      {}", format_map(&cfg.fleet.local.labels));
                println!("annotations: {}", format_map(&cfg.fleet.local.annotations));
                if let Some(live) = live {
                    println!("effective:   {}", format_map(&live.labels));
                    print_live_host(&live);
                } else {
                    println!("state:       Offline (tendd Fleet IPC unavailable)");
                }
                return Ok(());
            }
            let host = cfg
                .fleet
                .hosts
                .get(&alias)
                .with_context(|| format!("host '{alias}' is not configured"))?;
            let live =
                client.fleet_snapshot(None).await.ok().and_then(|snapshot| {
                    snapshot.hosts.into_iter().find(|item| item.alias == alias)
                });
            println!("alias:       {alias}");
            println!("ssh:         {}", host.ssh);
            println!("mode:        {:?}", host.mode);
            println!("connect:     {:?}", host.connect);
            println!("enabled:     {}", host.enabled);
            println!("tend path:   {}", host.tend_path);
            println!("labels:      {}", format_map(&host.labels));
            println!("annotations: {}", format_map(&host.annotations));
            if let Some(live) = live {
                print_live_host(&live);
            }
            Ok(())
        }
        HostCommand::Remove { alias } => {
            reject_local_inventory_mutation(&alias, "removed")?;
            let path = config_path.context("no config directory is available on this system")?;
            if !cfg.fleet.hosts.contains_key(&alias) {
                bail!("host '{alias}' is not configured");
            }
            edit_config(path, |document| remove_host(document, &alias))?;
            println!("removed host {alias} from {}", path.display());
            request_reload(client).await;
            Ok(())
        }
        HostCommand::Label {
            alias,
            changes,
            overwrite,
        } => {
            edit_metadata(
                config_path,
                cfg,
                client,
                &alias,
                "labels",
                &changes,
                overwrite,
                false,
            )
            .await
        }
        HostCommand::Annotate {
            alias,
            changes,
            overwrite,
        } => {
            edit_metadata(
                config_path,
                cfg,
                client,
                &alias,
                "annotations",
                &changes,
                overwrite,
                true,
            )
            .await
        }
        HostCommand::Enable { alias } => {
            reject_local_inventory_mutation(&alias, "enabled or disabled")?;
            set_host_enabled(config_path, cfg, client, &alias, true).await
        }
        HostCommand::Disable { alias } => {
            reject_local_inventory_mutation(&alias, "enabled or disabled")?;
            set_host_enabled(config_path, cfg, client, &alias, false).await
        }
        HostCommand::Doctor {
            alias,
            timeout_secs,
        } => doctor(client, cfg, &alias, Duration::from_secs(timeout_secs)).await,
    }
}

#[allow(clippy::too_many_lines)] // explicit subcommand dispatch remains easiest to audit
pub(crate) async fn run_fleet(
    args: FleetArgs,
    client: &Client,
    cfg: &Config,
    config_path: Option<&Path>,
) -> Result<()> {
    match args.command {
        FleetCommand::Sync(args) => crate::fleet_sync::run(args, client, cfg).await,
        FleetCommand::SyncReceive => crate::fleet_sync::receive(client).await,
        FleetCommand::Host(host) => Box::pin(run_host(host, client, cfg, config_path)).await,
        FleetCommand::HubKey => crate::trust_hub_cmd::hub_key(),
        FleetCommand::TrustHub(args) => crate::trust_hub_cmd::run(args, client, cfg).await,
        FleetCommand::Status {
            table,
            why,
            expand_turn,
            coverage,
            expect_host,
        } => {
            let selector = parse_selector(table.selector.as_deref())?;
            if coverage {
                // Read whole and selected here: an expected host the selector
                // leaves out is not a missing one.
                let snapshot = client
                    .fleet_snapshot(None)
                    .await
                    .context("reading fleet state from tendd")?;
                let selector = selector
                    .as_deref()
                    .map(str::parse::<LabelSelector>)
                    .transpose()
                    .map_err(anyhow::Error::msg)?;
                let board = client.home_turn().await.ok();
                let rows = coverage_rows(
                    &snapshot,
                    board.as_ref(),
                    selector.as_ref(),
                    &expect_host,
                    cfg,
                );
                if matches!(table.output(), HostOutputArg::Json) {
                    let json = coverage_json(&snapshot, board.as_ref(), &rows);
                    println!("{}", serde_json::to_string_pretty(&json)?);
                } else {
                    println!("{}", render_coverage(&snapshot, board.as_ref(), &rows));
                }
                return Ok(());
            }
            if why {
                let aliases = match selector.as_deref() {
                    Some(selector) => Some(
                        client
                            .fleet_snapshot(Some(selector))
                            .await?
                            .hosts
                            .into_iter()
                            .map(|h| h.alias)
                            .collect::<Vec<_>>(),
                    ),
                    None => None,
                };
                let counts = client
                    .home_why(aliases.as_deref())
                    .await
                    .context("reading queue counts (requires a daemon with fleet status --why)")?;
                if matches!(table.output(), HostOutputArg::Json) {
                    println!("{}", serde_json::to_string_pretty(&counts)?);
                } else {
                    for (key, label) in [
                        ("decide_now", "Your turn"),
                        ("waiting_on_you", "Waiting on you"),
                        ("safe_older", "Safe Older"),
                        ("deferred", "Later"),
                        ("recently_woke", "Project snoozes returned in the last hour"),
                        ("partial_hosts", "Hosts with partial coverage"),
                    ] {
                        println!("{label} ({})", counts[key]);
                    }
                    for (key, label) in [
                        ("by_kind", "Kind"),
                        ("by_action", "Action"),
                        ("by_age", "Age"),
                        ("by_host", "Host"),
                    ] {
                        println!("{label}");
                        for (name, n) in counts[key].as_object().into_iter().flatten() {
                            println!("  {}  {n}", tend::fleet::sanitize_terminal_text(name));
                        }
                    }
                }
                return Ok(());
            }
            let snapshot = client
                .fleet_snapshot(selector.as_deref())
                .await
                .context("reading fleet state from tendd")?;
            let board = if expand_turn {
                Some(client.home_turn_details().await?)
            } else {
                client.home_turn().await.ok()
            };
            match table.output() {
                HostOutputArg::Json => {
                    let mut json = serde_json::to_value(&snapshot)?;
                    if let Some(board) = &board {
                        json["your_turn"] = board["counts"]["your_turn"].clone();
                        json["waiting_on_you"] = board["counts"]["waiting_on_you"].clone();
                        json["your_turn_coverage"] = board["counts"]["coverage"].clone();
                    }
                    println!("{}", serde_json::to_string_pretty(&json)?);
                }
                output => {
                    let attention = if let Some(board) = &board {
                        let counts = &board["counts"];
                        let count = counts["your_turn"].as_u64().unwrap_or_default();
                        let suffix = if counts["coverage"] == "partial" {
                            "+"
                        } else {
                            ""
                        };
                        println!("Your turn ({count}{suffix})");
                        if board["batch_triage"] == true {
                            print!(
                                "{}",
                                crate::turn_batch::groups(board, expand_turn, |card| snapshot
                                    .hosts
                                    .iter()
                                    .any(|h| card["host"] == h.alias))
                            );
                        }
                        if let Some(n) = counts["waiting_on_you"].as_u64().filter(|&n| n > 0) {
                            println!("Waiting on you ({n})");
                        }
                        if let Some(count) =
                            counts["needs_account"].as_u64().filter(|&count| count > 0)
                        {
                            println!("Needs account ({count})");
                        }
                        Some(attention_from_board(board, &snapshot.hosts))
                    } else {
                        Some(decide_counts(client, &snapshot.hosts).await)
                    };
                    println!(
                        "{}",
                        render_hosts_with(
                            &snapshot.hosts,
                            output,
                            &table.label_columns,
                            table.show_labels,
                            crate::terminal_width(),
                            attention.as_ref(),
                        )
                    );
                }
            }
            Ok(())
        }
        FleetCommand::Watch {
            selector,
            include_paneless,
            view,
            layout,
            sort,
            theme,
        } => {
            let selector = parse_selector(selector.as_deref())?;
            crate::cmd_fleet_watch(
                client,
                cfg.clone(),
                config_path.map(Path::to_path_buf),
                selector,
                crate::WatchInvocation {
                    folds_tree: false,
                    include_paneless,
                    view,
                    layout,
                    // Fleet watch renders remote hosts, and a collaboration
                    // listing is scoped to the local daemon's rooms.
                    screen: None,
                    sort,
                    theme,
                    caller_pane: None,
                },
            )
            .await
        }
        FleetCommand::Connect { host } => {
            execute_simple(client, &host, FleetOperation::Connect).await
        }
        FleetCommand::Disconnect { host } => {
            execute_simple(client, &host, FleetOperation::Disconnect).await
        }
        FleetCommand::Refresh { host } => {
            execute_simple(client, &host, FleetOperation::Refresh).await
        }
        FleetCommand::Panes { host, json } => {
            let records = pane_records(client, &host).await?;
            if json {
                let records = records
                    .into_iter()
                    .map(|(pane, key, display)| {
                        serde_json::json!({
                            "display": display,
                            "key": key,
                            "command": pane.current_command,
                            "cwd": pane.current_path,
                        })
                    })
                    .collect::<Vec<_>>();
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else {
                let mut table = Table::new();
                table.load_preset(UTF8_BORDERS_ONLY);
                table.set_header(["PANE", "PATH", "BACKEND", "ENDPOINT", "COMMAND"]);
                for (pane, key, display) in records {
                    table.add_row([
                        Cell::new(sanitize_terminal_text(&pane.pane_id)),
                        Cell::new(sanitize_terminal_text(&display)),
                        Cell::new(key.window.session.endpoint.host),
                        Cell::new(sanitize_terminal_text(&key.window.session.endpoint.socket)),
                        Cell::new(sanitize_terminal_text(&pane.current_command)),
                    ]);
                }
                println!("{table}");
                println!(
                    "Use --json and pass an exact `key` object as PANE when a display path is ambiguous."
                );
            }
            Ok(())
        }
        FleetCommand::Capture { host, pane } => {
            let target = resolve_pane(client, &host, &pane).await?;
            let result = client
                .fleet_execute(
                    &host,
                    &FleetOperation::Capture {
                        pane: target,
                        device: false,
                    },
                )
                .await?;
            if let Some(capture) = result.capture {
                print!("{capture}");
                io::stdout().flush()?;
            }
            Ok(())
        }
        FleetCommand::Send {
            host,
            pane,
            text,
            submit,
        } => {
            let target = resolve_pane(client, &host, &pane).await?;
            let result = client
                .fleet_execute(
                    &host,
                    &FleetOperation::SendPrompt {
                        pane: target,
                        text,
                        submit,
                        // A shell command may be a person or a script.
                        origin: None,
                        force: None,
                    },
                )
                .await?;
            if let Some(send) = result.send {
                println!("sent={} submitted={}", send.sent, send.submitted);
            }
            Ok(())
        }
        FleetCommand::Attach { host, pane, fit } => attach(client, cfg, &host, &pane, fit).await,
    }
}

async fn execute_simple(client: &Client, host: &str, operation: FleetOperation) -> Result<()> {
    let result = client.fleet_execute(host, &operation).await?;
    println!("{}", result.message.unwrap_or_else(|| "accepted".into()));
    Ok(())
}

/// The pane `query` names on `host`. The list it is looked up in is read again
/// before it counts as missing: a pane opened since the last refresh is not
/// in it, nor is one whose tmux was too slow to answer that refresh. An exact
/// key is not looked for again: it may name a pane of a server that is gone,
/// and one started since reuses the ids.
pub(crate) async fn resolve_pane(client: &Client, host: &str, query: &str) -> Result<PaneKey> {
    if let Some(key) = find_pane(client, host, query).await? {
        return Ok(key);
    }
    if is_exact(query) {
        bail!("exact pane key is stale or absent on host '{host}'; list its panes again for the current one");
    }
    let reread = client.fleet_execute(host, &FleetOperation::Refresh).await;
    if let Some(key) = find_pane(client, host, query).await? {
        return Ok(key);
    }
    match reread {
        // A host that is not connected accepts a refresh and reads nothing.
        Ok(_) if !is_connected(client, host).await? => bail!(
            "pane '{query}' was not found on host '{host}', which is not connected now: see `tend fleet status`"
        ),
        Ok(_) => bail!(
            "pane '{query}' was not found on host '{host}'. If it is open, its tmux may be too slow to answer: try again"
        ),
        Err(error) => bail!(
            "pane '{query}' was not found on host '{host}', and its panes could not be read again: {error}"
        ),
    }
}

fn is_exact(query: &str) -> bool {
    query.trim_start().starts_with('{')
}

async fn is_connected(client: &Client, host: &str) -> Result<bool> {
    let fleet = client.fleet_snapshot(None).await?;
    Ok(fleet.hosts.iter().any(|known| {
        known.alias == host
            && matches!(
                known.state,
                FleetHostState::Online | FleetHostState::Degraded
            )
    }))
}

async fn find_pane(client: &Client, host: &str, query: &str) -> Result<Option<PaneKey>> {
    let records = pane_records(client, host).await?;
    if is_exact(query) {
        let exact: PaneKey = serde_json::from_str(query).context("decoding exact PaneKey JSON")?;
        return Ok(records
            .iter()
            .any(|(_, key, _)| key == &exact)
            .then_some(exact));
    }
    let mut matches = records
        .into_iter()
        .filter_map(|(pane, key, display)| {
            (pane.pane_id == query || display == query).then_some(key)
        })
        .collect::<Vec<_>>();
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches.remove(0))),
        count => bail!(
            "pane '{query}' is ambiguous across {count} backend endpoints on host '{host}'; run `tend fleet panes {host} --json` and pass an exact key object",
        ),
    }
}

async fn pane_records(
    client: &Client,
    host: &str,
) -> Result<Vec<(tend::tmux::PaneInfo, PaneKey, String)>> {
    let snapshot = client.fleet_snapshot(None).await?;
    let host_snapshot = snapshot
        .hosts
        .into_iter()
        .find(|candidate| candidate.alias == host)
        .with_context(|| format!("fleet host '{host}' is not known"))?;
    let remote = host_snapshot
        .remote
        .with_context(|| format!("fleet host '{}' has no snapshot", host_snapshot.alias))?;
    Ok(panes_by_kind(&remote)
        .into_iter()
        .map(|(kind, pane)| {
            let key = PaneKey::from_pane(kind, &pane);
            let display = format!(
                "{}/{}/{}",
                pane.session,
                if pane.window_name.is_empty() {
                    &pane.window_index
                } else {
                    &pane.window_name
                },
                pane.pane_id
            );
            (pane, key, display)
        })
        .collect())
}

/// `remote`'s panes, each with the multiplexer it belongs to.
pub(crate) fn panes_by_kind(
    remote: &tend::fleet::RemoteSnapshot,
) -> Vec<(tend::HostKind, tend::tmux::PaneInfo)> {
    let fallback = remote.backends.first().map(|backend| backend.kind);
    remote
        .panes
        .iter()
        .filter_map(|pane| {
            let kind = tend::backend::pane_id_host_kind(&pane.pane_id).or(fallback)?;
            Some((kind, pane.clone()))
        })
        .collect()
}

async fn attach(client: &Client, cfg: &Config, host: &str, pane: &str, fit: bool) -> Result<()> {
    let key = resolve_pane(client, host, pane).await?;
    let snapshot = client.fleet_snapshot(None).await?;
    let live = snapshot
        .hosts
        .into_iter()
        .find(|candidate| candidate.alias == host)
        .context("host disappeared from fleet snapshot")?;
    let node_id = live
        .node_id
        .context("host has not completed its relay handshake")?;
    let target = GlobalPaneRef {
        node_id,
        pane: key,
        agent_session_id: None,
    };
    attach_exact(
        cfg,
        host,
        &target,
        AttachFit::for_host(fit, &live.capabilities),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AttachFit {
    None,
    Controller,
    Host,
}

impl AttachFit {
    fn for_host(fit: bool, capabilities: &[String]) -> Self {
        if !fit {
            Self::None
        } else if capabilities
            .iter()
            .any(|cap| cap == tend::fleet::FLEET_ATTACH_FIT_CAPABILITY)
        {
            Self::Host
        } else {
            Self::Controller
        }
    }
}

pub(crate) fn attach_exact(
    cfg: &Config,
    host: &str,
    target: &GlobalPaneRef,
    fit: AttachFit,
) -> Result<()> {
    let token = crate::relay::encode_attach_token(target)?;
    if host == LOCAL_HOST_ALIAS {
        return crate::relay::remote_attach(&token, fit != AttachFit::None);
    }
    let configured = cfg
        .fleet
        .hosts
        .get(host)
        .with_context(|| format!("host '{host}' is not configured locally"))?;
    // An updated host uses its own endpoint resolver, including an explicitly
    // scoped socket. Keep controller-side fitting for older hosts.
    let _fit_guard = (fit == AttachFit::Controller)
        .then(|| RemoteTmuxFitGuard::begin(configured, &target.pane))
        .transpose()?
        .flatten();
    let mut command = std::process::Command::new("ssh");
    command.args([
        "-t",
        "-o",
        "BatchMode=yes",
        "-o",
        "ClearAllForwardings=yes",
        "--",
        &configured.ssh,
        &configured.tend_path,
    ]);
    if let Some(socket) = &configured.remote_socket {
        command.arg("--socket").arg(socket);
    }
    command.args(["fleet-remote-attach", &token]);
    if fit == AttachFit::Host {
        command.arg("--fit");
    }
    // A hang-up of our own terminal is forwarded to ssh so the remote client
    // detaches, and `_fit_guard` then restores the remote window from here.
    let exit = crate::interactive_child::run_interactive(&mut command)?;
    if !exit.is_clean_detach() {
        bail!("remote attach exited with {}", exit.status);
    }
    Ok(())
}

struct RemoteTmuxFitGuard {
    host: FleetHostConfig,
    socket: String,
    window_target: String,
    pane: String,
    previous_pane: String,
    previous_dimensions: Option<(String, String)>,
    previous_window_size: Option<String>,
    zoomed_by_us: bool,
}

impl RemoteTmuxFitGuard {
    fn begin(host: &FleetHostConfig, pane: &PaneKey) -> Result<Option<Self>> {
        if pane.window.session.endpoint.host != tend::HostKind::Tmux {
            return Ok(None);
        }
        let socket = pane.window.session.endpoint.socket.clone();
        let window_target = format!(
            "{}:{}",
            pane.window.session.session_id, pane.window.window_id
        );
        let previous_window_size = remote_tmux_capture(
            host,
            &socket,
            &[
                "show-options",
                "-w",
                "-q",
                "-v",
                "-t",
                &window_target,
                "window-size",
            ],
        )?
        .trim()
        .to_string();
        let previous_window_size =
            (!previous_window_size.is_empty()).then_some(previous_window_size);
        let previous_pane = remote_tmux_capture(
            host,
            &socket,
            &["display-message", "-p", "-t", &window_target, "#{pane_id}"],
        )?
        .trim()
        .to_string();
        let previous_dimensions = remote_tmux_capture(
            host,
            &socket,
            &[
                "display-message",
                "-p",
                "-t",
                &window_target,
                "#{window_width} #{window_height}",
            ],
        )?;
        let mut dimensions = previous_dimensions.split_whitespace();
        let previous_dimensions = dimensions
            .next()
            .zip(dimensions.next())
            .map(|(width, height)| (width.to_string(), height.to_string()));
        let was_zoomed = remote_tmux_capture(
            host,
            &socket,
            &[
                "display-message",
                "-p",
                "-t",
                &pane.pane_id,
                "#{window_zoomed_flag}",
            ],
        )?
        .trim()
            == "1";
        let mut guard = Self {
            host: host.clone(),
            socket,
            window_target,
            pane: pane.pane_id.clone(),
            previous_pane,
            previous_dimensions,
            previous_window_size,
            zoomed_by_us: false,
        };
        remote_tmux_control(
            &guard.host,
            &guard.socket,
            &[
                "set-option",
                "-w",
                "-t",
                &guard.window_target,
                "window-size",
                "latest",
            ],
        )?;
        remote_tmux_control(
            &guard.host,
            &guard.socket,
            &["select-pane", "-t", &guard.pane],
        )?;
        if !was_zoomed {
            remote_tmux_control(
                &guard.host,
                &guard.socket,
                &["resize-pane", "-Z", "-t", &guard.pane],
            )?;
            guard.zoomed_by_us = true;
        }
        Ok(Some(guard))
    }
}

impl Drop for RemoteTmuxFitGuard {
    fn drop(&mut self) {
        if self.zoomed_by_us {
            let _ = remote_tmux_control(
                &self.host,
                &self.socket,
                &["resize-pane", "-Z", "-t", &self.pane],
            );
        }
        if !self.previous_pane.is_empty() && self.previous_pane != self.pane {
            let _ = remote_tmux_control(
                &self.host,
                &self.socket,
                &["select-pane", "-t", &self.previous_pane],
            );
        }
        if let Some((width, height)) = self.previous_dimensions.as_ref() {
            let _ = remote_tmux_control(
                &self.host,
                &self.socket,
                &[
                    "resize-window",
                    "-t",
                    &self.window_target,
                    "-x",
                    width,
                    "-y",
                    height,
                ],
            );
        }
        if let Some(previous) = self.previous_window_size.as_deref() {
            let _ = remote_tmux_control(
                &self.host,
                &self.socket,
                &[
                    "set-option",
                    "-w",
                    "-t",
                    &self.window_target,
                    "window-size",
                    previous,
                ],
            );
        } else {
            let _ = remote_tmux_control(
                &self.host,
                &self.socket,
                &[
                    "set-option",
                    "-w",
                    "-u",
                    "-t",
                    &self.window_target,
                    "window-size",
                ],
            );
        }
    }
}

fn remote_tmux_capture(host: &FleetHostConfig, socket: &str, args: &[&str]) -> Result<String> {
    let output = remote_tmux_command(host, socket, args)
        .output()
        .context("running remote tmux control over OpenSSH")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("remote tmux control failed: {}", stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn remote_tmux_control(host: &FleetHostConfig, socket: &str, args: &[&str]) -> Result<()> {
    let status = remote_tmux_command(host, socket, args)
        .status()
        .context("running remote tmux control over OpenSSH")?;
    if !status.success() {
        bail!("remote tmux control exited with {status}");
    }
    Ok(())
}

fn remote_tmux_command(
    host: &FleetHostConfig,
    socket: &str,
    args: &[&str],
) -> std::process::Command {
    let mut words = vec!["tmux".to_string()];
    if Path::new(socket).is_absolute() {
        words.extend(["-S".into(), socket.into()]);
    } else {
        words.extend(["-L".into(), socket.into()]);
    }
    words.extend(args.iter().map(|arg| (*arg).to_string()));
    let remote = words
        .iter()
        .map(|word| shell_quote(word))
        .collect::<Vec<_>>()
        .join(" ");
    let mut command = std::process::Command::new("ssh");
    command.args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ControlMaster=no",
        "--",
        &host.ssh,
        &remote,
    ]);
    command
}

async fn doctor(client: &Client, cfg: &Config, alias: &str, timeout: Duration) -> Result<()> {
    if alias == LOCAL_HOST_ALIAS {
        return doctor_local(client, timeout).await;
    }
    doctor_remote(cfg, alias, timeout).await
}

async fn doctor_local(client: &Client, timeout: Duration) -> Result<()> {
    println!("1/4 inventory       ok (built-in local node)");
    let hello = tokio::time::timeout(timeout, client.hello(timeout))
        .await
        .map_err(|_| anyhow::anyhow!("local tendd hello timed out after {timeout:?}"))??;
    println!(
        "2/4 local tendd     ok (generation {})",
        hello
            .generation
            .map_or_else(|| "-".into(), |value| value.to_string())
    );
    let snapshot = tokio::time::timeout(timeout, client.fleet_snapshot(None))
        .await
        .map_err(|_| anyhow::anyhow!("local Fleet snapshot timed out after {timeout:?}"))??;
    let local = snapshot
        .hosts
        .into_iter()
        .find(|host| host.local)
        .context("tendd did not publish its local Fleet node")?;
    let node_id = local.node_id.context("local Fleet node has no NodeId")?;
    println!("3/4 local NodeId    ok ({node_id})");
    let remote = local
        .remote
        .context("local Fleet node has no topology snapshot")?;
    println!(
        "4/4 local topology  ok ({} agents · {} panes · revision {})",
        remote.agents.len(),
        remote.panes.len(),
        remote.revision
    );
    Ok(())
}

async fn doctor_remote(cfg: &Config, alias: &str, timeout: Duration) -> Result<()> {
    let host = cfg
        .fleet
        .hosts
        .get(alias)
        .with_context(|| format!("host '{alias}' is not configured"))?;
    println!("1/4 inventory       ok ({})", host.ssh);
    let mut command = Command::new("ssh");
    command
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ControlMaster=no",
            "--",
            &host.ssh,
            &host.tend_path,
        ]);
    if let Some(socket) = &host.remote_socket {
        command.arg("--socket").arg(socket);
    }
    command.args(["relay", "--stdio"]);
    let mut child = command.spawn().context("starting OpenSSH")?;
    let stdout = child
        .stdout
        .take()
        .context("OpenSSH stdout is unavailable")?;
    let mut stderr = child
        .stderr
        .take()
        .context("OpenSSH stderr is unavailable")?;
    let stderr_task = tokio::spawn(async move {
        let bytes = drain_bounded(&mut stderr, FLEET_MAX_DIAGNOSTIC_BYTES)
            .await
            .unwrap_or_default();
        sanitize_terminal_text(String::from_utf8_lossy(&bytes).trim())
    });
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let read = tokio::time::timeout(
        timeout,
        read_bounded_line(&mut reader, &mut line, FLEET_MAX_FRAME_BYTES),
    )
    .await
    .map_err(|_| anyhow::anyhow!("SSH/relay handshake timed out after {timeout:?}"))??;
    if read == 0 {
        // Another process may hold stderr open after ssh is gone.
        let said = tokio::time::timeout(timeout, async {
            let _ = child.wait().await;
            stderr_task.await.unwrap_or_default()
        })
        .await;
        bail!(
            "SSH relay exited before hello: {}",
            said.as_deref().unwrap_or("no reason arrived in time")
        );
    }
    let frame: RelayFrame = serde_json::from_str(line.trim()).context("decoding relay hello")?;
    let RelayFrame::Hello { hello } = frame else {
        bail!("remote did not send a relay hello frame");
    };
    println!("2/4 ssh + host key  ok");
    println!(
        "3/4 remote tendd    ok (tend {})",
        sanitize_terminal_text(&hello.tend_version)
    );
    if hello.min_fleet_protocol > FLEET_PROTOCOL_VERSION
        || hello.fleet_protocol < FLEET_PROTOCOL_VERSION
    {
        bail!(
            "fleet protocol mismatch: local={FLEET_PROTOCOL_VERSION}, remote=[{},{}]",
            hello.min_fleet_protocol,
            hello.fleet_protocol
        );
    }
    println!(
        "4/4 fleet protocol ok (node {} · {} · {}/{})",
        hello.node_id,
        sanitize_terminal_text(&hello.hostname),
        sanitize_terminal_text(&hello.os),
        sanitize_terminal_text(&hello.arch)
    );
    let _ = child.kill().await;
    let _ = child.wait().await;
    stderr_task.abort();
    Ok(())
}

fn parse_selector(selector: Option<&str>) -> Result<Option<String>> {
    selector
        .map(|selector| {
            selector
                .parse::<LabelSelector>()
                .map_err(anyhow::Error::msg)?;
            Ok(selector.to_string())
        })
        .transpose()
}

fn inventory_with_live(
    cfg: &Config,
    live: Option<&tend::FleetSnapshot>,
    selector: Option<&str>,
) -> Result<Vec<FleetHostSnapshot>> {
    let selector = selector
        .map(str::parse::<LabelSelector>)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let mut hosts = live.map_or_else(Vec::new, |snapshot| snapshot.hosts.clone());
    if !hosts.iter().any(|host| host.local) {
        let labels = local_inventory_labels(cfg);
        if selector
            .as_ref()
            .is_none_or(|selector| selector.matches(&labels))
        {
            hosts.push(FleetHostSnapshot {
                alias: LOCAL_HOST_ALIAS.into(),
                local: true,
                ssh_target: "local://".into(),
                labels,
                annotations: cfg.fleet.local.annotations.clone(),
                mode: HostAccessMode::Control,
                state: FleetHostState::Offline,
                node_id: None,
                hostname: None,
                os: Some(std::env::consts::OS.into()),
                arch: Some(std::env::consts::ARCH.into()),
                tend_version: Some(env!("CARGO_PKG_VERSION").into()),
                protocol: Some(FLEET_PROTOCOL_VERSION),
                capabilities: Vec::new(),
                daemon_generation: None,
                boot_id: None,
                latency_ms: Some(0),
                last_seen_at: None,
                received_at: None,
                error: Some("tendd Fleet IPC is unavailable".into()),
                remote: None,
                trusted_hubs: Vec::new(),
            });
        }
    }
    for (alias, host) in &cfg.fleet.hosts {
        if hosts.iter().any(|item| item.alias == *alias)
            || selector
                .as_ref()
                .is_some_and(|selector| !selector.matches(&host.labels))
        {
            continue;
        }
        hosts.push(FleetHostSnapshot {
            alias: alias.clone(),
            local: false,
            ssh_target: host.ssh.clone(),
            labels: host.labels.clone(),
            annotations: host.annotations.clone(),
            mode: host.mode,
            state: if cfg.fleet.enabled && host.enabled {
                FleetHostState::Offline
            } else {
                FleetHostState::Disabled
            },
            node_id: None,
            hostname: None,
            os: None,
            arch: None,
            tend_version: None,
            protocol: None,
            capabilities: Vec::new(),
            daemon_generation: None,
            boot_id: None,
            latency_ms: None,
            last_seen_at: None,
            received_at: None,
            error: Some("tendd has not loaded this inventory entry".into()),
            remote: None,
            trusted_hubs: Vec::new(),
        });
    }
    hosts.sort_by(|left, right| {
        right
            .local
            .cmp(&left.local)
            .then(left.alias.cmp(&right.alias))
    });
    Ok(hosts)
}

fn local_inventory_labels(cfg: &Config) -> BTreeMap<String, String> {
    let mut labels = cfg.fleet.local.labels.clone();
    labels.insert("tend.io/local".into(), "true".into());
    labels.insert("tend.io/transport".into(), "local".into());
    labels.insert("kubernetes.io/os".into(), std::env::consts::OS.into());
    labels.insert("kubernetes.io/arch".into(), std::env::consts::ARCH.into());
    let hostname = std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok());
    if let Some(hostname) = hostname.filter(|value| validate_label_value(value).is_ok()) {
        labels.insert("kubernetes.io/hostname".into(), hostname);
    }
    labels
}

fn print_live_host(live: &FleetHostSnapshot) {
    println!("state:       {:?}", live.state);
    println!(
        "node id:     {}",
        live.node_id.as_ref().map_or("-", tend::NodeId::as_str)
    );
    println!(
        "hostname:    {}",
        sanitize_terminal_text(live.hostname.as_deref().unwrap_or("-"))
    );
    println!(
        "version:     {}",
        sanitize_terminal_text(live.tend_version.as_deref().unwrap_or("-"))
    );
    println!("agents:      {}", live.agent_count());
    if let Some(error) = &live.error {
        println!("error:       {}", sanitize_terminal_text(error));
    }
}

fn reject_local_inventory_mutation(alias: &str, action: &str) -> Result<()> {
    if alias == LOCAL_HOST_ALIAS {
        bail!(
            "the always-present local host cannot be {action}; only its labels and annotations are user-managed"
        );
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum HostColumnKind {
    Host,
    State,
    Mode,
    Inventory,
    Agents,
    Panes,
    Attention,
    Age,
    Hostname,
    Version,
    Latency,
    Label(String),
    Labels,
}

#[derive(Debug, Clone)]
struct HostColumn {
    header: String,
    kind: HostColumnKind,
    width: usize,
    min_width: usize,
}

impl HostColumn {
    fn new(header: impl Into<String>, kind: HostColumnKind, min_width: usize) -> Self {
        let header = header.into();
        let width = UnicodeWidthStr::width(header.as_str());
        Self {
            header,
            kind,
            width,
            min_width,
        }
    }

    fn cap(&self) -> usize {
        match self.kind {
            HostColumnKind::Host | HostColumnKind::Label(_) => 24,
            HostColumnKind::State => 12,
            HostColumnKind::Mode | HostColumnKind::Age | HostColumnKind::Latency => 8,
            HostColumnKind::Inventory => 11,
            HostColumnKind::Agents | HostColumnKind::Panes | HostColumnKind::Attention => 7,
            HostColumnKind::Hostname => 28,
            HostColumnKind::Version => 14,
            HostColumnKind::Labels => 48,
        }
    }
}

fn print_hosts(
    hosts: &[FleetHostSnapshot],
    output: HostOutputArg,
    label_columns: &[String],
    show_labels: bool,
) {
    println!(
        "{}",
        render_hosts(
            hosts,
            output,
            label_columns,
            show_labels,
            crate::terminal_width()
        )
    );
}

fn render_hosts(
    hosts: &[FleetHostSnapshot],
    output: HostOutputArg,
    label_columns: &[String],
    show_labels: bool,
    terminal_width: usize,
) -> String {
    render_hosts_with(
        hosts,
        output,
        label_columns,
        show_labels,
        terminal_width,
        None,
    )
}

/// What ATTN says for one host: its decisions (`collaboration/fyi.rs`),
/// read from its decision queue, never FYIs or questions nobody can answer.
/// It counts queue items: each question, each result to review and each
/// agent waiting in its pane. Home's Your turn counts cards instead (two
/// agents blocked in one Work are one card), so the two are separate
/// numbers and named so in docs/FLEET.md.
/// `N+` when the queue was cut or part of it unreadable, or when only the
/// agents waiting in their panes are known; `?` when nothing reliable is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DecideCount {
    Exact(usize),
    AtLeast(usize),
    Unknown,
}

impl std::fmt::Display for DecideCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exact(n) => write!(f, "{n}"),
            Self::AtLeast(n) => write!(f, "{n}+"),
            Self::Unknown => f.write_str("?"),
        }
    }
}

/// The decisions in one host's queue, by the same rules as Home's Your turn.
fn decide_count(queue: &tend::decision_queue::PendingQueue) -> DecideCount {
    use tend::decision_queue::PendingItem;
    let decide = queue
        .items
        .iter()
        .filter(|item| match item {
            PendingItem::HumanRequest(entry) => {
                entry.unanswerable.is_none()
                    && !entry
                        .attention
                        .is_some_and(tend::collaboration::fyi::Attention::is_fyi)
            }
            PendingItem::AgentWaiting(_) | PendingItem::Review(_) => true,
        })
        .count();
    if queue.truncated || !queue.unavailable.is_empty() {
        DecideCount::AtLeast(decide)
    } else {
        DecideCount::Exact(decide)
    }
}

/// When a host's queue cannot be read: the agents waiting in their panes are
/// decisions too, so they are a floor, but only from a host online now; a
/// cached snapshot of an offline or lagging host says nothing current.
fn fallback_count(host: &FleetHostSnapshot) -> DecideCount {
    if host.remote.is_some() && host.state == tend::fleet::FleetHostState::Online {
        DecideCount::AtLeast(host.needs_attention())
    } else {
        DecideCount::Unknown
    }
}

/// Each host's ATTN, read from its decision queue over Fleet, all at once
/// and briefly: a slow host shows its floor, not a stalled table.
async fn decide_counts(
    client: &Client,
    hosts: &[FleetHostSnapshot],
) -> std::collections::BTreeMap<String, String> {
    const READ: std::time::Duration = std::time::Duration::from_secs(4);
    let reads = hosts.iter().map(|host| async move {
        let readable = host.local
            || host
                .capabilities
                .iter()
                .any(|c| c == tend::fleet::FLEET_DECISION_QUEUE_CAPABILITY);
        let count = if readable {
            let alias = if host.local {
                LOCAL_HOST_ALIAS
            } else {
                host.alias.as_str()
            };
            let operation = tend::fleet::FleetOperation::DecisionQueue {
                limit: 200,
                external: tend::collaboration::ExternalCards::Include,
            };
            match tokio::time::timeout(READ, client.fleet_execute(alias, &operation)).await {
                Ok(Ok(result)) => result
                    .decision_queue
                    .map_or_else(|| fallback_count(host), |queue| decide_count(&queue)),
                _ => fallback_count(host),
            }
        } else {
            fallback_count(host)
        };
        (host.alias.clone(), count.to_string())
    });
    futures_util::future::join_all(reads)
        .await
        .into_iter()
        .collect()
}

fn attention_from_board(
    board: &serde_json::Value,
    hosts: &[FleetHostSnapshot],
) -> std::collections::BTreeMap<String, String> {
    let mut counts = std::collections::HashMap::new();
    for card in board["cards"]
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::values)
    {
        if let Some(host) = card["host"].as_str().filter(|_| card["counted"] == true) {
            *counts.entry(host).or_insert(0usize) += 1;
        }
    }
    let partial: std::collections::HashSet<_> = board["partial_hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect();
    hosts
        .iter()
        .map(|host| {
            let count = counts.get(host.alias.as_str()).copied().unwrap_or(0);
            let suffix = if partial.contains(host.alias.as_str()) {
                "+"
            } else {
                ""
            };
            (host.alias.clone(), format!("{count}{suffix}"))
        })
        .collect()
}

/// How much of one host's decision queue the Home summary read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueueCoverage {
    Complete,
    Partial,
    Unavailable,
    Unknown,
}

impl QueueCoverage {
    fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }
}

/// One host of `fleet status --coverage`; `host` is `None` when an expected
/// one is not in the Fleet snapshot.
struct CoverageRow<'a> {
    alias: &'a str,
    host: Option<&'a FleetHostSnapshot>,
    coverage: QueueCoverage,
    reason: Option<&'static str>,
}

/// The whole board's `counts.coverage`, `unknown` when it was not read.
fn board_coverage(board: Option<&serde_json::Value>) -> QueueCoverage {
    match board.and_then(|board| board["counts"]["coverage"].as_str()) {
        Some("complete") => QueueCoverage::Complete,
        Some("partial") => QueueCoverage::Partial,
        _ => QueueCoverage::Unknown,
    }
}

/// What the Home summary's `decision_coverage` says of the host `alias`. Only
/// one well-formed row that does not contradict itself can say `complete`.
fn stated_coverage(alias: &str, rows: &serde_json::Value) -> (QueueCoverage, Option<&'static str>) {
    use QueueCoverage::{Complete, Partial, Unavailable, Unknown};
    let mut own = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["alias"] == alias);
    let (Some(row), None) = (own.next(), own.next()) else {
        return (
            Unknown,
            Some("tendd's decision coverage has no single entry for this host"),
        );
    };
    match (
        row["status"].as_str(),
        row["truncated"].as_bool(),
        row["unavailable"].as_bool(),
    ) {
        (Some("complete"), Some(false), Some(false)) => (Complete, None),
        // The flags cover both reads and do not tell which one fell short.
        (Some("partial"), Some(truncated), Some(failed)) => (
            Partial,
            Some(match (truncated, failed) {
                (true, true) => {
                    "truncated, and a read failed (its queue or cards from external participants)"
                }
                (true, false) => "truncated (its queue or cards from external participants)",
                (false, true) => "a read failed (its queue or cards from external participants)",
                (false, false) => {
                    "not every kind of decision was read; tend there may need an update"
                }
            }),
        ),
        (Some("unavailable"), Some(_), Some(true)) => (
            Unavailable,
            Some("tendd could not reach it or read any of its queue"),
        ),
        (Some("unknown"), Some(_), Some(_)) => (
            Unknown,
            Some("tendd cannot tell whether its queue was read whole"),
        ),
        _ => (
            Unknown,
            Some("tendd's decision coverage entry for this host is not valid"),
        ),
    }
}

/// `host`'s coverage from the Home summary, and why when there is something
/// to add. A host the snapshot has as not connected is never more than
/// `unavailable`. `decision_coverage` decides when the summary has it. An
/// older tendd only names the hosts not read whole, so there `complete` needs
/// the whole board to be, not just a host left out of `partial_hosts`.
fn queue_coverage(
    host: &FleetHostSnapshot,
    board: Option<&serde_json::Value>,
) -> (QueueCoverage, Option<&'static str>) {
    use QueueCoverage::{Complete, Partial, Unavailable, Unknown};
    let Some(board) = board else {
        return (
            Unknown,
            Some("the decision summary could not be read from tendd"),
        );
    };
    if !matches!(
        host.state,
        FleetHostState::Online | FleetHostState::Degraded
    ) {
        return (
            Unavailable,
            Some("not connected, so what waits there now cannot be read"),
        );
    }
    if let Some(rows) = board.get("decision_coverage") {
        return stated_coverage(&host.alias, rows);
    }
    let Some(partial_hosts) = board["partial_hosts"].as_array() else {
        return (
            Unknown,
            Some("tendd's decision summary does not name the hosts it could not read"),
        );
    };
    if partial_hosts.iter().any(|alias| *alias == host.alias)
        || (host.local && board["local_partial"] == true)
    {
        return (Partial, Some("some or all of its queue was not read"));
    }
    match board_coverage(Some(board)) {
        Complete => (Complete, None),
        // Unread cards from external participants, or a host with no queue
        // at all, make the board partial without naming the host.
        Partial => (
            Unknown,
            Some("something was not read, and this tendd does not name every host it affects"),
        ),
        _ => (
            Unknown,
            Some("tendd's decision summary does not say what it covers"),
        ),
    }
}

/// The selected hosts and every expected one, those missing last.
fn coverage_rows<'a>(
    snapshot: &'a tend::FleetSnapshot,
    board: Option<&serde_json::Value>,
    selector: Option<&LabelSelector>,
    expected: &'a [String],
    cfg: &Config,
) -> Vec<CoverageRow<'a>> {
    let mut rows: Vec<_> = snapshot
        .hosts
        .iter()
        .filter(|host| {
            selector.is_none_or(|selector| selector.matches(&host.labels))
                || expected.contains(&host.alias)
        })
        .map(|host| {
            let (coverage, reason) = queue_coverage(host, board);
            CoverageRow {
                alias: &host.alias,
                host: Some(host),
                coverage,
                reason,
            }
        })
        .collect();
    for alias in expected {
        if rows.iter().any(|row| row.alias == alias) {
            continue;
        }
        rows.push(CoverageRow {
            alias,
            host: None,
            coverage: QueueCoverage::Unknown,
            reason: Some(if cfg.fleet.hosts.contains_key(alias) {
                "configured, but not in tendd's Fleet snapshot"
            } else {
                "not configured here and not in tendd's Fleet snapshot"
            }),
        });
    }
    rows
}

fn coverage_json(
    snapshot: &tend::FleetSnapshot,
    board: Option<&serde_json::Value>,
    rows: &[CoverageRow<'_>],
) -> serde_json::Value {
    let timestamp = |at: time::OffsetDateTime| {
        at.format(&time::format_description::well_known::Rfc3339)
            .ok()
    };
    let hosts: Vec<_> = rows
        .iter()
        .map(|row| {
            serde_json::json!({
                "alias": row.alias,
                "missing": row.host.is_none(),
                "snapshot": row.host.map(|host| serde_json::json!({
                    "local": host.local,
                    "state": host.state,
                    "last_seen_at": host.last_seen_at.and_then(timestamp),
                })),
                "decisions": {"coverage": row.coverage.as_str(), "reason": row.reason},
            })
        })
        .collect();
    serde_json::json!({
        "generated_at": timestamp(snapshot.generated_at),
        "your_turn_coverage": board_coverage(board).as_str(),
        "hosts": hosts,
    })
}

fn render_coverage(
    snapshot: &tend::FleetSnapshot,
    board: Option<&serde_json::Value>,
    rows: &[CoverageRow<'_>],
) -> String {
    use std::fmt::Write as _;
    let mut table = Table::new();
    table.load_preset(UTF8_BORDERS_ONLY);
    table.set_header(["HOST", "STATE", "DECISIONS READ", "SNAPSHOT LAST SEEN"]);
    for row in rows {
        let state = row.host.map_or_else(
            || "missing".into(),
            |host| host_column_value(host, &HostColumnKind::State, snapshot.generated_at),
        );
        let seen = row.host.and_then(|host| host.last_seen_at).map_or_else(
            || "-".into(),
            |seen| crate::relative_time(snapshot.generated_at, seen),
        );
        table.add_row([
            crate::truncate_cell(&sanitize_terminal_text(row.alias), 24),
            state,
            row.coverage.as_str().into(),
            seen,
        ]);
    }
    let mut out = format!(
        "Decision coverage: {}\n{table}",
        board_coverage(board).as_str()
    );
    for row in rows {
        if let Some(reason) = row.reason {
            let _ = write!(out, "\n{}: {reason}", sanitize_terminal_text(row.alias));
        }
    }
    if rows
        .iter()
        .any(|row| row.coverage != QueueCoverage::Complete)
    {
        out.push_str("\nDecisions may be waiting on any host that is not complete.");
    }
    out
}

fn render_hosts_with(
    hosts: &[FleetHostSnapshot],
    output: HostOutputArg,
    label_columns: &[String],
    show_labels: bool,
    terminal_width: usize,
    attention: Option<&std::collections::BTreeMap<String, String>>,
) -> String {
    let cell = |host: &FleetHostSnapshot, kind: &HostColumnKind, now| match (kind, attention) {
        (HostColumnKind::Attention, Some(attention)) => attention
            .get(&host.alias)
            .cloned()
            .unwrap_or_else(|| fallback_count(host).to_string()),
        _ => host_column_value(host, kind, now),
    };
    let mut columns = host_columns(output, label_columns, show_labels, terminal_width);
    let now = time::OffsetDateTime::now_utc();
    for column in &mut columns {
        let content_width = hosts
            .iter()
            .map(|host| UnicodeWidthStr::width(cell(host, &column.kind, now).as_str()))
            .max()
            .unwrap_or(0);
        column.width = column.width.max(content_width).min(column.cap());
    }
    fit_host_columns(&mut columns, terminal_width);

    let mut table = Table::new();
    table
        .load_preset(UTF8_BORDERS_ONLY)
        .set_content_arrangement(ContentArrangement::Disabled)
        .set_constraints(columns.iter().map(|column| {
            ColumnConstraint::Absolute(Width::Fixed(
                u16::try_from(column.width).unwrap_or(u16::MAX),
            ))
        }))
        .set_header(
            columns
                .iter()
                .map(|column| Cell::new(crate::truncate_cell(&column.header, column.width))),
        );
    for host in hosts {
        table.add_row(columns.iter().map(|column| {
            Cell::new(crate::truncate_cell(
                &cell(host, &column.kind, now),
                column.width,
            ))
        }));
    }
    format!("{table}")
}

fn host_columns(
    output: HostOutputArg,
    label_columns: &[String],
    show_labels: bool,
    terminal_width: usize,
) -> Vec<HostColumn> {
    let mut columns = if terminal_width < 64 {
        vec![
            HostColumn::new("HOST", HostColumnKind::Host, 8),
            HostColumn::new("STATE", HostColumnKind::State, 6),
            HostColumn::new("A/P", HostColumnKind::Inventory, 5),
            HostColumn::new("ATTN", HostColumnKind::Attention, 4),
            HostColumn::new("AGE", HostColumnKind::Age, 4),
        ]
    } else {
        vec![
            HostColumn::new("HOST", HostColumnKind::Host, 8),
            HostColumn::new("STATE", HostColumnKind::State, 6),
            HostColumn::new("MODE", HostColumnKind::Mode, 4),
            HostColumn::new("AGENTS", HostColumnKind::Agents, 3),
            HostColumn::new("PANES", HostColumnKind::Panes, 3),
            HostColumn::new("ATTN", HostColumnKind::Attention, 4),
            HostColumn::new("AGE", HostColumnKind::Age, 4),
        ]
    };
    if output == HostOutputArg::Wide {
        if terminal_width >= 78 {
            columns.push(HostColumn::new("HOSTNAME", HostColumnKind::Hostname, 8));
        }
        if terminal_width >= 96 {
            columns.push(HostColumn::new("VERSION", HostColumnKind::Version, 6));
        }
        if terminal_width >= 112 {
            columns.push(HostColumn::new("LATENCY", HostColumnKind::Latency, 4));
        }
    }
    columns.extend(label_columns.iter().map(|key| {
        HostColumn::new(
            key.to_ascii_uppercase(),
            HostColumnKind::Label(key.clone()),
            4,
        )
    }));
    if show_labels {
        columns.push(HostColumn::new("LABELS", HostColumnKind::Labels, 8));
    }
    columns
}

fn host_column_value(
    host: &FleetHostSnapshot,
    kind: &HostColumnKind,
    now: time::OffsetDateTime,
) -> String {
    match kind {
        HostColumnKind::Host => sanitize_terminal_text(&host.alias),
        HostColumnKind::State => format!("{:?}", host.state).to_lowercase(),
        HostColumnKind::Mode => format!("{:?}", host.mode).to_lowercase(),
        HostColumnKind::Inventory => format!("{}/{}", host.agent_count(), host.pane_count()),
        HostColumnKind::Agents => host.agent_count().to_string(),
        HostColumnKind::Panes => host.pane_count().to_string(),
        HostColumnKind::Attention => host.needs_attention().to_string(),
        HostColumnKind::Age => host.received_at.map_or_else(
            || "-".into(),
            |seen| {
                let age = crate::relative_time(now, seen);
                let age = age.strip_suffix(" ago").unwrap_or(&age);
                if age == "0s" {
                    "now".into()
                } else {
                    age.into()
                }
            },
        ),
        HostColumnKind::Hostname => sanitize_terminal_text(host.hostname.as_deref().unwrap_or("-")),
        HostColumnKind::Version => {
            sanitize_terminal_text(host.tend_version.as_deref().unwrap_or("-"))
        }
        HostColumnKind::Latency => host
            .latency_ms
            .map_or_else(|| "-".into(), |latency| format!("{latency}ms")),
        HostColumnKind::Label(key) => host
            .labels
            .get(key)
            .map_or_else(|| "<none>".into(), |value| sanitize_terminal_text(value)),
        HostColumnKind::Labels => format_map(&host.labels),
    }
}

fn fit_host_columns(columns: &mut Vec<HostColumn>, terminal_width: usize) {
    // comfy-table's borders, separators, and one-cell padding consume three
    // characters per column plus the closing border. Drop optional right-most
    // columns only in pathologically narrow terminals where even one visible
    // character per cell would not fit.
    while columns.len() > 1 && columns.len().saturating_mul(4).saturating_add(1) > terminal_width {
        columns.pop();
    }
    let content_budget = terminal_width
        .saturating_sub(columns.len().saturating_mul(3).saturating_add(1))
        .max(columns.len());
    while columns.iter().map(|column| column.width).sum::<usize>() > content_budget {
        let candidate = columns
            .iter()
            .enumerate()
            .filter(|(_, column)| column.width > column.min_width)
            .max_by_key(|(_, column)| column.width - column.min_width)
            .map(|(index, _)| index)
            .or_else(|| {
                columns
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| column.width > 1)
                    .max_by_key(|(_, column)| column.width)
                    .map(|(index, _)| index)
            });
        let Some(index) = candidate else {
            break;
        };
        columns[index].width -= 1;
    }
}

fn format_map(values: &BTreeMap<String, String>) -> String {
    if values.is_empty() {
        "-".into()
    } else {
        values
            .iter()
            .map(|(key, value)| {
                format!(
                    "{}={}",
                    sanitize_terminal_text(key),
                    sanitize_terminal_text(value)
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn parse_pairs(values: &[String], annotation: bool) -> Result<BTreeMap<String, String>> {
    values
        .iter()
        .map(|value| {
            let (key, value) = value
                .split_once('=')
                .with_context(|| format!("metadata '{value}' must be KEY=VALUE"))?;
            validate_label_key(key).map_err(anyhow::Error::msg)?;
            if !annotation {
                validate_label_value(value).map_err(anyhow::Error::msg)?;
            }
            Ok((key.to_string(), value.to_string()))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)] // keeps the shared atomic edit path explicit at both call sites
async fn edit_metadata(
    config_path: Option<&Path>,
    cfg: &Config,
    client: &Client,
    alias: &str,
    field: &str,
    changes: &[String],
    overwrite: bool,
    annotation: bool,
) -> Result<()> {
    let path = config_path.context("no config directory is available on this system")?;
    let current = if alias == LOCAL_HOST_ALIAS {
        if annotation {
            &cfg.fleet.local.annotations
        } else {
            &cfg.fleet.local.labels
        }
    } else {
        let host = cfg
            .fleet
            .hosts
            .get(alias)
            .with_context(|| format!("host '{alias}' is not configured"))?;
        if annotation {
            &host.annotations
        } else {
            &host.labels
        }
    };
    if changes.is_empty() {
        println!("{}", format_map(current));
        return Ok(());
    }
    edit_config(path, |document| {
        let table = metadata_table_mut(document, alias, field)?;
        for change in changes {
            if let Some(key) = change.strip_suffix('-').filter(|key| !key.contains('=')) {
                validate_label_key(key).map_err(anyhow::Error::msg)?;
                if !annotation && alias == LOCAL_HOST_ALIAS && LOCAL_MANAGED_LABELS.contains(&key) {
                    bail!("label key '{key}' is managed by tendd and cannot be changed");
                }
                table.remove(key);
                continue;
            }
            let (key, value) = change
                .split_once('=')
                .with_context(|| format!("metadata '{change}' must be KEY=VALUE or KEY-"))?;
            validate_label_key(key).map_err(anyhow::Error::msg)?;
            if !annotation {
                if alias == LOCAL_HOST_ALIAS && LOCAL_MANAGED_LABELS.contains(&key) {
                    bail!("label key '{key}' is managed by tendd and cannot be changed");
                }
                validate_label_value(value).map_err(anyhow::Error::msg)?;
            }
            if table.contains_key(key) && !overwrite {
                bail!("{field} key '{key}' already exists; pass --overwrite to replace it");
            }
            table.insert(key, toml_edit::value(value));
        }
        Ok(())
    })?;
    println!("updated {field} for host {alias}");
    request_reload(client).await;
    Ok(())
}

async fn set_host_enabled(
    config_path: Option<&Path>,
    cfg: &Config,
    client: &Client,
    alias: &str,
    enabled: bool,
) -> Result<()> {
    let path = config_path.context("no config directory is available on this system")?;
    if !cfg.fleet.hosts.contains_key(alias) {
        bail!("host '{alias}' is not configured");
    }
    edit_config(path, |document| {
        host_table_mut(document, alias)?.insert("enabled", toml_edit::value(enabled));
        Ok(())
    })?;
    println!(
        "{} host {alias}",
        if enabled { "enabled" } else { "disabled" }
    );
    request_reload(client).await;
    Ok(())
}

fn load_document(path: &Path) -> Result<toml_edit::DocumentMut> {
    match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => text
            .parse::<toml_edit::DocumentMut>()
            .with_context(|| format!("parsing {}", path.display())),
        Ok(_) => Ok(toml_edit::DocumentMut::new()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(toml_edit::DocumentMut::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn edit_config(
    path: &Path,
    edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<()>,
) -> Result<()> {
    let mut document = load_document(path)?;
    edit(&mut document)?;
    let text = document.to_string();
    let parsed: Config = toml::from_str(&text).context("validating updated tend config")?;
    parsed
        .validate()
        .context("validating updated tend config")?;
    write_document(path, &text)
}

fn write_document(path: &Path, text: &str) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let temporary = path.with_file_name(format!(".{file_name}.tend-{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("creating {}", temporary.display()))?;
    if let Err(error) = (|| -> Result<()> {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    })() {
        let _ = std::fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

fn fleet_hosts_table_mut(document: &mut toml_edit::DocumentMut) -> Result<&mut toml_edit::Table> {
    let fleet = fleet_table_mut(document)?;
    fleet.insert("enabled", toml_edit::value(true));
    if fleet.get("hosts").is_none() {
        fleet["hosts"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    fleet["hosts"]
        .as_table_mut()
        .context("[fleet.hosts] is not a table")
}

fn fleet_table_mut(document: &mut toml_edit::DocumentMut) -> Result<&mut toml_edit::Table> {
    if document.get("fleet").is_none() {
        document["fleet"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    document["fleet"]
        .as_table_mut()
        .context("[fleet] is not a table")
}

fn host_table_mut<'a>(
    document: &'a mut toml_edit::DocumentMut,
    alias: &str,
) -> Result<&'a mut toml_edit::Table> {
    fleet_hosts_table_mut(document)?
        .get_mut(alias)
        .and_then(toml_edit::Item::as_table_mut)
        .with_context(|| format!("[fleet.hosts.{alias}] is missing or is not a table"))
}

fn metadata_table_mut<'a>(
    document: &'a mut toml_edit::DocumentMut,
    alias: &str,
    field: &str,
) -> Result<&'a mut toml_edit::Table> {
    if alias == LOCAL_HOST_ALIAS {
        let fleet = fleet_table_mut(document)?;
        if fleet.get("local").is_none() {
            fleet["local"] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        let local = fleet["local"]
            .as_table_mut()
            .context("[fleet.local] is not a table")?;
        if local.get(field).is_none() {
            local[field] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        return local[field]
            .as_table_mut()
            .with_context(|| format!("[fleet.local.{field}] is not a table"));
    }
    let host = host_table_mut(document, alias)?;
    if host.get(field).is_none() {
        host[field] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    host[field]
        .as_table_mut()
        .with_context(|| format!("[fleet.hosts.{alias}.{field}] is not a table"))
}

fn upsert_host(
    document: &mut toml_edit::DocumentMut,
    alias: &str,
    host: &FleetHostConfig,
) -> Result<()> {
    let mut table = toml_edit::Table::new();
    table.insert("ssh", toml_edit::value(&host.ssh));
    table.insert("tend_path", toml_edit::value(&host.tend_path));
    table.insert("enabled", toml_edit::value(host.enabled));
    table.insert(
        "connect",
        toml_edit::value(match host.connect {
            FleetConnectPolicy::Auto => "auto",
            FleetConnectPolicy::OnDemand => "on_demand",
        }),
    );
    table.insert(
        "mode",
        toml_edit::value(match host.mode {
            HostAccessMode::Observe => "observe",
            HostAccessMode::Control => "control",
        }),
    );
    if let Some(socket) = &host.remote_socket {
        table.insert(
            "remote_socket",
            toml_edit::value(socket.to_string_lossy().as_ref()),
        );
    }
    let mut labels = toml_edit::Table::new();
    for (key, value) in &host.labels {
        labels.insert(key, toml_edit::value(value));
    }
    table.insert("labels", toml_edit::Item::Table(labels));
    let mut annotations = toml_edit::Table::new();
    for (key, value) in &host.annotations {
        annotations.insert(key, toml_edit::value(value));
    }
    table.insert("annotations", toml_edit::Item::Table(annotations));
    fleet_hosts_table_mut(document)?.insert(alias, toml_edit::Item::Table(table));
    Ok(())
}

fn remove_host(document: &mut toml_edit::DocumentMut, alias: &str) -> Result<()> {
    fleet_hosts_table_mut(document)?.remove(alias);
    Ok(())
}

async fn request_reload(client: &Client) {
    match client.restart(Duration::from_secs(2)).await {
        Ok(()) => println!("requested tendd reload"),
        Err(error) => eprintln!(
            "warning: config was saved but tendd could not reload itself ({error}); restart tendd manually"
        ),
    }
}

#[cfg(test)]
mod tests {
    /// A list that missed the pane is read once more; the pane it still does
    /// not have is missing.
    #[tokio::test]
    async fn a_pane_that_the_list_missed_is_looked_for_once_more() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("t.sock");
        let store = std::sync::Arc::new(tend::fleet::FleetStore::new());
        let mut host = crate::fleet_watch::tests::host();
        let listed = std::mem::take(&mut host.remote.as_mut().unwrap().panes);
        store.upsert_host(host).await;
        let (runtime, mut commands) = tend::fleet::FleetRuntime::new(store.clone());
        let answering = tokio::spawn(async move {
            let mut refreshes = 0;
            while let Some(command) = commands.recv().await {
                assert!(matches!(command.operation, FleetOperation::Refresh));
                refreshes += 1;
                store
                    .mutate_host("dev", |host| {
                        host.remote.as_mut().unwrap().panes.clone_from(&listed);
                    })
                    .await;
                let _ = command
                    .reply
                    .send(Ok(tend::fleet::FleetCommandResult::accepted("refreshed")));
                if refreshes == 2 {
                    break;
                }
            }
            refreshes
        });
        let (shutdown, stopped) = tokio::sync::broadcast::channel(1);
        let server =
            tend::ipc::Server::new(socket.clone(), tend::Store::shared()).with_fleet(runtime);
        let server = tokio::spawn(async move { server.run(stopped).await });
        let client = Client::new(socket);
        for _ in 0..200 {
            if client.hello(Duration::from_millis(100)).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let key = resolve_pane(&client, "dev", "%1").await.unwrap();
        assert_eq!(key.pane_id, "%1");
        // In the list now, so nothing is read again.
        let exact = serde_json::to_string(&key).unwrap();
        assert_eq!(resolve_pane(&client, "dev", &exact).await.unwrap(), key);
        let stale = exact.replace("%1", "%8");
        let stale = resolve_pane(&client, "dev", &stale).await.unwrap_err();
        assert!(stale.to_string().contains("stale or absent"), "{stale}");
        let missing = resolve_pane(&client, "dev", "%9").await.unwrap_err();
        assert!(missing.to_string().contains("try again"), "{missing}");
        assert_eq!(
            answering.await.unwrap(),
            2,
            "one for each pane id not in the list"
        );
        let _ = shutdown.send(());
        let _ = server.await;
    }

    #[test]
    fn attn_counts_decisions_only_and_never_reads_a_cut_queue_as_all() {
        use tend::decision_queue::{PendingItem, PendingQueue};
        let human = |id: &str, fyi: bool| {
            let mut entry: tend::decision_queue::HumanRequestEntry =
                serde_json::from_value(serde_json::json!({
                    "request_id": id, "body": "b", "from_session_id": "s", "from_pane": "%1",
                    "created_at": "2026-11-29T00:00:00Z",
                }))
                .unwrap();
            if fyi {
                entry.attention = Some(tend::collaboration::fyi::Attention::Fyi);
            }
            PendingItem::HumanRequest(entry)
        };
        let queue = PendingQueue {
            items: vec![human("a", false), human("b", true), human("c", false)],
            ..PendingQueue::default()
        };
        assert_eq!(decide_count(&queue).to_string(), "2");
        let cut = PendingQueue {
            truncated: true,
            ..queue.clone()
        };
        assert_eq!(decide_count(&cut).to_string(), "2+");
        let partly = PendingQueue {
            unavailable: vec!["review items: closed".into()],
            ..queue
        };
        assert_eq!(decide_count(&partly).to_string(), "2+");
        assert_eq!(DecideCount::Unknown.to_string(), "?");
    }

    use super::*;

    #[test]
    fn fitted_attach_prefers_the_holders_socket_resolver() {
        let updated = vec![tend::fleet::FLEET_ATTACH_FIT_CAPABILITY.to_string()];
        assert_eq!(AttachFit::for_host(true, &updated), AttachFit::Host);
        assert_eq!(AttachFit::for_host(true, &[]), AttachFit::Controller);
        assert_eq!(AttachFit::for_host(false, &updated), AttachFit::None);
    }
    use tempfile::tempdir;

    fn local_host_for_table() -> FleetHostSnapshot {
        FleetHostSnapshot {
            alias: "local".into(),
            local: true,
            ssh_target: "local://".into(),
            labels: BTreeMap::from([
                ("kubernetes.io/hostname".into(), "june.devbox.ai".into()),
                ("tend.io/local".into(), "true".into()),
                ("tend.io/transport".into(), "local".into()),
            ]),
            annotations: BTreeMap::new(),
            mode: HostAccessMode::Control,
            state: FleetHostState::Online,
            node_id: None,
            hostname: Some("june.devbox.ai".into()),
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            tend_version: Some("0.8.34".into()),
            protocol: Some(FLEET_PROTOCOL_VERSION),
            capabilities: Vec::new(),
            daemon_generation: Some(17),
            boot_id: None,
            latency_ms: Some(0),
            last_seen_at: Some(time::OffsetDateTime::now_utc()),
            received_at: Some(time::OffsetDateTime::now_utc()),
            error: None,
            remote: None,
            trusted_hubs: Vec::new(),
        }
    }

    #[test]
    fn default_host_table_is_compact_and_hides_labels() {
        let rendered = render_hosts(
            &[local_host_for_table()],
            HostOutputArg::Table,
            &[],
            false,
            80,
        );
        assert!(rendered.contains("HOST"));
        assert!(rendered.contains("AGENTS"));
        assert!(rendered.contains("PANES"));
        assert!(!rendered.contains("tend.io/local"));
        assert!(
            rendered
                .lines()
                .all(|line| UnicodeWidthStr::width(line) <= 80),
            "{rendered}"
        );
    }

    #[test]
    fn host_table_exposes_wide_and_opt_in_label_views_without_overflow() {
        let host = local_host_for_table();
        let wide = render_hosts(
            std::slice::from_ref(&host),
            HostOutputArg::Wide,
            &[],
            false,
            140,
        );
        assert!(wide.contains("HOSTNAME"));
        assert!(wide.contains("VERSION"));
        assert!(wide.contains("LATENCY"));

        let selected = render_hosts(
            std::slice::from_ref(&host),
            HostOutputArg::Table,
            &["tend.io/local".into()],
            false,
            92,
        );
        assert!(selected.contains("TEND.IO/LOCAL"));
        assert!(selected.contains("true"));
        assert!(selected
            .lines()
            .all(|line| UnicodeWidthStr::width(line) <= 92));

        let labels = render_hosts(&[host], HostOutputArg::Table, &[], true, 92);
        assert!(labels.contains("LABELS"));
        assert!(labels
            .lines()
            .all(|line| UnicodeWidthStr::width(line) <= 92));
    }

    #[test]
    fn inventory_editor_preserves_unrelated_config_and_validates_labels() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[watch]\nspinner = false\n").unwrap();
        let host = FleetHostConfig {
            ssh: "devbox".into(),
            mode: HostAccessMode::Control,
            labels: BTreeMap::from([("environment".into(), "dev".into())]),
            ..FleetHostConfig::default()
        };
        edit_config(&path, |document| upsert_host(document, "dev", &host)).unwrap();
        let updated = Config::load(&path).unwrap();
        assert!(!updated.watch.spinner);
        assert!(updated.fleet.enabled);
        assert_eq!(updated.fleet.hosts["dev"].labels["environment"], "dev");
    }

    #[test]
    fn pair_parser_accepts_annotation_urls_but_not_label_urls() {
        assert!(parse_pairs(&["docs=https://example.com/a".into()], true).is_ok());
        assert!(parse_pairs(&["docs=https://example.com/a".into()], false).is_err());
    }

    #[test]
    fn remote_tmux_fit_command_quotes_exact_targets_for_the_login_shell() {
        let host = FleetHostConfig {
            ssh: "devbox".into(),
            ..FleetHostConfig::default()
        };
        let command = remote_tmux_command(
            &host,
            "default",
            &[
                "select-pane",
                "-t",
                "$107:@107.%3; printf unsafe",
                "owner's pane",
            ],
        );
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(args[args.len() - 2], "devbox");
        assert_eq!(
            args.last().unwrap(),
            "'tmux' '-L' 'default' 'select-pane' '-t' '$107:@107.%3; printf unsafe' 'owner'\\''s pane'"
        );
    }

    #[test]
    fn local_inventory_is_visible_without_enabling_remote_fleet() {
        let cfg = Config::default();
        let hosts = inventory_with_live(&cfg, None, None).unwrap();
        assert_eq!(hosts.len(), 1);
        assert!(hosts[0].local);
        assert_eq!(hosts[0].alias, LOCAL_HOST_ALIAS);
        assert_eq!(hosts[0].labels["tend.io/local"], "true");

        let selected = inventory_with_live(&cfg, None, Some("tend.io/local=true")).unwrap();
        assert_eq!(selected.len(), 1);
        let excluded = inventory_with_live(&cfg, None, Some("tend.io/local=false")).unwrap();
        assert!(excluded.is_empty());
    }

    #[test]
    fn editing_local_metadata_does_not_enable_remote_connections() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        edit_config(&path, |document| {
            metadata_table_mut(document, LOCAL_HOST_ALIAS, "labels")?
                .insert("environment", toml_edit::value("development"));
            Ok(())
        })
        .unwrap();
        let updated = Config::load(&path).unwrap();
        assert!(!updated.fleet.enabled);
        assert_eq!(updated.fleet.local.labels["environment"], "development");
    }

    fn coverage_host(alias: &str, state: FleetHostState) -> FleetHostSnapshot {
        FleetHostSnapshot {
            alias: alias.into(),
            local: alias == LOCAL_HOST_ALIAS,
            labels: BTreeMap::from([("name".into(), alias.into())]),
            state,
            ..local_host_for_table()
        }
    }

    fn coverage_snapshot(hosts: Vec<FleetHostSnapshot>) -> tend::FleetSnapshot {
        tend::FleetSnapshot {
            generated_at: time::OffsetDateTime::now_utc(),
            hosts,
        }
    }

    fn turn(coverage: &str, partial_hosts: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "counts": {"your_turn": 0, "coverage": coverage},
            "partial_hosts": partial_hosts, "local_partial": false,
            "cards": {"c": {"host": "dev", "counted": true, "title": "secret body"}},
        })
    }

    #[test]
    fn coverage_tells_unread_queues_from_empty_ones() {
        use QueueCoverage::{Complete, Partial, Unavailable, Unknown};
        let online = coverage_host("dev", FleetHostState::Online);
        let offline = coverage_host("dev", FleetHostState::Offline);
        let of = |host: &FleetHostSnapshot, board: &serde_json::Value| {
            queue_coverage(host, Some(board)).0
        };
        assert_eq!(
            queue_coverage(&online, Some(&turn("complete", &[]))),
            (Complete, None)
        );
        assert_eq!(of(&online, &turn("partial", &["dev"])), Partial);
        assert_eq!(of(&offline, &turn("partial", &["dev"])), Unavailable);
        // Not being listed is no evidence while anything was left unread.
        let local = coverage_host(LOCAL_HOST_ALIAS, FleetHostState::Online);
        for board in [turn("partial", &["mba"]), turn("partial", &[])] {
            assert_eq!(of(&online, &board), Unknown);
            assert_eq!(of(&local, &board), Unknown);
        }
        // The snapshot's word that it is not connected wins.
        assert_eq!(of(&offline, &turn("complete", &[])), Unavailable);
        // No summary, or one without the fields.
        assert_eq!(queue_coverage(&online, None).0, Unknown);
        assert_eq!(of(&online, &serde_json::json!({})), Unknown);
        assert_eq!(
            of(&online, &serde_json::json!({"partial_hosts": []})),
            Unknown
        );
        let mut board = turn("partial", &[]);
        board["local_partial"] = true.into();
        assert_eq!(of(&local, &board), Partial);
    }

    #[test]
    fn stated_host_coverage_wins_over_partial_hosts() {
        use QueueCoverage::{Complete, Partial, Unavailable, Unknown};
        let online = coverage_host("dev", FleetHostState::Online);
        let row = |status: &str, truncated: bool, unavailable: bool| {
            serde_json::json!({"alias": "dev", "status": status,
                "truncated": truncated, "unavailable": unavailable})
        };
        // The older fields say the opposite of a complete row.
        let mut whole = turn("partial", &["dev"]);
        whole["decision_coverage"] = serde_json::json!([row("complete", false, false)]);
        assert_eq!(queue_coverage(&online, Some(&whole)), (Complete, None));
        for state in [
            FleetHostState::Disabled,
            FleetHostState::Connecting,
            FleetHostState::Offline,
            FleetHostState::AuthFailed,
            FleetHostState::VersionSkew,
        ] {
            let host = coverage_host("dev", state);
            assert_eq!(queue_coverage(&host, Some(&whole)).0, Unavailable);
        }

        // Here they say complete, and are never fallen back on.
        let stated = |rows: serde_json::Value| {
            let mut board = turn("complete", &[]);
            board["decision_coverage"] = rows;
            let (coverage, reason) = queue_coverage(&online, Some(&board));
            (coverage, reason.unwrap_or_default())
        };
        for (truncated, failed) in [(true, false), (false, true), (true, true), (false, false)] {
            let rows = serde_json::json!([row("partial", truncated, failed)]);
            let (coverage, reason) = stated(rows);
            assert_eq!(coverage, Partial);
            assert_eq!(reason.contains("truncated"), truncated, "{reason}");
            assert_eq!(reason.contains("read failed"), failed, "{reason}");
            assert_eq!(
                reason.contains("external participants"),
                truncated || failed,
                "{reason}"
            );
        }
        let unavailable = serde_json::json!([row("unavailable", false, true)]);
        assert_eq!(stated(unavailable).0, Unavailable);

        let good = row("complete", false, false);
        for rows in [
            serde_json::json!(null),
            serde_json::json!({"dev": good}),
            serde_json::json!([]),
            serde_json::json!([{"alias": "mba", "status": "complete",
                "truncated": false, "unavailable": false}]),
            serde_json::json!([good, good]),
            serde_json::json!([{"alias": "dev", "status": "complete"}]),
            serde_json::json!([row("complete", true, false)]),
            serde_json::json!([row("complete", false, true)]),
            serde_json::json!([row("later status", false, false)]),
            serde_json::json!([row("unknown", false, false)]),
        ] {
            let (coverage, reason) = stated(rows.clone());
            assert_eq!(coverage, Unknown, "{rows}");
            assert!(!reason.is_empty(), "{rows}");
        }
    }

    #[test]
    fn coverage_lists_expected_hosts_and_never_a_count_or_card() {
        let snapshot = coverage_snapshot(vec![
            coverage_host("dev", FleetHostState::Online),
            coverage_host("june-mba", FleetHostState::Offline),
        ]);
        let mut board = turn("partial", &["june-mba"]);
        board["decision_coverage"] = serde_json::json!([
            {"alias": "dev", "status": "complete", "truncated": false, "unavailable": false},
            {"alias": "june-mba", "status": "unavailable", "truncated": false, "unavailable": true},
        ]);
        let mut cfg = Config::default();
        cfg.fleet
            .hosts
            .insert("asleep".into(), FleetHostConfig::default());
        let selector: LabelSelector = "name=dev".parse().unwrap();
        let expected = ["june-mba", "asleep", "asleep", "typo"].map(String::from);
        let rows = coverage_rows(&snapshot, Some(&board), Some(&selector), &expected, &cfg);
        let aliases: Vec<_> = rows.iter().map(|row| row.alias).collect();
        assert_eq!(aliases, ["dev", "june-mba", "asleep", "typo"]);

        let json = coverage_json(&snapshot, Some(&board), &rows);
        assert_eq!(json["your_turn_coverage"], "partial");
        let hosts = &json["hosts"];
        assert_eq!(hosts[0]["snapshot"]["state"], "online");
        assert_eq!(hosts[0]["decisions"]["coverage"], "complete");
        // Seen lately in the snapshot, and still not read.
        assert!(hosts[1]["snapshot"]["last_seen_at"].is_string());
        assert_eq!(hosts[1]["missing"], false);
        assert_eq!(hosts[1]["decisions"]["coverage"], "unavailable");
        for (index, reason) in [(2_usize, "configured, but"), (3, "not configured")] {
            assert_eq!(hosts[index]["missing"], true);
            assert!(hosts[index]["snapshot"].is_null());
            assert_eq!(hosts[index]["decisions"]["coverage"], "unknown");
            assert!(hosts[index]["decisions"]["reason"]
                .as_str()
                .unwrap()
                .starts_with(reason));
        }
        let text = render_coverage(&snapshot, Some(&board), &rows);
        assert!(text.contains("SNAPSHOT LAST SEEN"), "{text}");
        assert!(text.contains("missing"), "{text}");
        assert!(text.contains("may be waiting"), "{text}");
        for shown in [text, json.to_string()] {
            assert!(!shown.contains("secret body"), "{shown}");
            assert!(!shown.contains("Your turn (0"), "{shown}");
            assert!(!shown.contains("\"your_turn\""), "{shown}");
        }

        let unread = coverage_rows(&snapshot, None, None, &[], &cfg);
        assert_eq!(unread.len(), 2);
        assert!(unread
            .iter()
            .all(|row| row.coverage == QueueCoverage::Unknown));
        assert_eq!(
            coverage_json(&snapshot, None, &unread)["your_turn_coverage"],
            "unknown"
        );
    }

    #[test]
    fn coverage_flags_parse_and_are_explained_in_help() {
        use clap::FromArgMatches as _;
        let command = || FleetArgs::augment_args(clap::Command::new("fleet"));
        let parse = |args: &[&str]| {
            command()
                .try_get_matches_from(["fleet", "status"].iter().chain(args))
                .and_then(|matches| FleetArgs::from_arg_matches(&matches))
        };
        let parsed = parse(&["--coverage", "--json", "--expect-host", "june-mba"]).unwrap();
        let FleetCommand::Status {
            coverage,
            expect_host,
            table,
            ..
        } = parsed.command
        else {
            panic!("not status");
        };
        assert!(coverage);
        assert_eq!(expect_host, ["june-mba"]);
        assert_eq!(table.output(), HostOutputArg::Json);
        for refused in [
            &["--expect-host", "june-mba"][..],
            &["--coverage", "--why"],
            &["--coverage", "--expand-turn"],
            &["--coverage", "--show-labels"],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }

        let mut command = command();
        let help = command
            .find_subcommand_mut("status")
            .unwrap()
            .render_long_help()
            .to_string();
        // Wherever the lines wrap.
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for words in [
            "--coverage",
            "--expect-host <ALIAS>",
            "unavailable:",
            "truncated, a read failed",
            "external participants",
            "older tendd",
            "Never connects",
        ] {
            assert!(help.contains(words), "{words}: {help}");
        }
    }
}
