use super::{
    agent_move, all_panes, attend, dashboard_cmd, discovery, fleet_watch, jump_to_pane,
    jump_to_pane_cmux, jump_to_pane_logged, jump_to_topology_pane, jump_to_topology_pane_logged,
    onboarding, paths, watch, Client, Config, Context, PathBuf, Result, ThemeArg, WatchConfig,
    WatchLayoutArg, WatchScreenArg, WatchSortArg, WatchTheme, WatchViewArg,
};

/// Jump to (or list) the agent that needs you. `attend::run` picks the
/// pane and endpoint — reusing the same selection that drives `--list` — and we perform
/// the actual focus through `jump_to_pane`, the identical machinery the
/// `tend watch` Enter action uses, so a jump lands the same way from both.
pub(super) async fn cmd_attend(client: &Client, args: attend::Args) -> Result<()> {
    // Enumerate panes across every active host so a herdr agent that needs
    // a human is jumpable from a tmux-primary shell (and vice versa). The
    // jump itself dispatches per-row in `jump_to_pane`. One row per pane, so
    // the queue never labels a grouped pane by a `~view~` client session.
    let panes = tend::tmux::canonical_panes(&all_panes().await);
    if let Some(target) = attend::run(client, panes.clone(), args).await? {
        if tend::backend::pane_id_host_kind(&target.pane) == Some(tend::HostKind::Cmux) {
            let backend = target.endpoint.map_or_else(
                tend::backend::cmux::CmuxBackend::new,
                tend::backend::cmux::CmuxBackend::with_endpoint,
            );
            jump_to_pane_cmux(&backend, &target.pane);
        } else {
            let caller = std::env::var("TMUX").ok();
            let caller_server = caller.as_deref().and_then(|value| value.split(',').next());
            match tmux_go(&panes, &target, caller_server) {
                TmuxGo::Exact(pane) => {
                    jump_to_topology_pane(&tend::PaneKey::from_pane(tend::HostKind::Tmux, pane));
                }
                TmuxGo::Elsewhere(pane) => println!("{}", handoff(pane)),
                TmuxGo::Gone { pane, server } => anyhow::bail!(
                    "pane {pane} on tmux server {server} is gone; not jumping by its id alone"
                ),
                TmuxGo::Bare => jump_to_pane(&target.pane),
            }
        }
    }
    Ok(())
}

/// How `go` reaches a tmux target.
#[derive(Debug)]
enum TmuxGo<'a> {
    /// The row's own server lists the pane, and this terminal (if it is
    /// in tmux at all) is on that server: jump there.
    Exact(&'a tend::tmux::PaneInfo),
    /// The pane is on another tmux server than this terminal's. A client
    /// cannot be switched across servers, and moving the target server's
    /// own clients would change a view nobody asked for: say where it is.
    Elsewhere(&'a tend::tmux::PaneInfo),
    /// The row names a server that no longer lists the pane. Pane ids
    /// repeat across servers, so the bare id could land anywhere: stop.
    Gone { pane: String, server: String },
    /// The row names no server (an older record): the pane id alone.
    Bare,
}

fn tmux_go<'a>(
    panes: &'a [tend::tmux::PaneInfo],
    target: &attend::Target,
    caller_server: Option<&str>,
) -> TmuxGo<'a> {
    let Some(server) = target.endpoint.as_deref() else {
        return TmuxGo::Bare;
    };
    let Some(pane) = recorded_tmux_pane(panes, target) else {
        return TmuxGo::Gone {
            pane: target.pane.clone(),
            server: server.to_string(),
        };
    };
    match caller_server {
        Some(caller)
            if !tend::backend::pane_endpoints_match(Some(&target.pane), caller, server) =>
        {
            TmuxGo::Elsewhere(pane)
        }
        _ => TmuxGo::Exact(pane),
    }
}

/// Where a pane on another tmux server is, and how to get there.
fn handoff(pane: &tend::tmux::PaneInfo) -> String {
    let server = pane.socket.as_deref().unwrap_or("default");
    let flag = if server.contains('/') { "-S" } else { "-L" };
    format!(
        "tend: the agent that needs you is in {} ({}:{}, pane {}) on tmux server {server}, \
         not this terminal's. Open it from another terminal: tmux {flag} {server} attach -t '{}'",
        pane.session, pane.session, pane.window_index, pane.pane_id, pane.session_id
    )
}

/// The pane `go` chose, on the tmux server its row recorded: `None` when
/// the row names no server or no listed pane matches both.
fn recorded_tmux_pane<'a>(
    panes: &'a [tend::tmux::PaneInfo],
    target: &attend::Target,
) -> Option<&'a tend::tmux::PaneInfo> {
    let socket = target.endpoint.as_deref()?;
    if tend::backend::pane_id_host_kind(&target.pane) != Some(tend::HostKind::Tmux) {
        return None;
    }
    panes.iter().find(|pane| {
        pane.pane_id == target.pane
            && pane.socket.as_deref().is_some_and(|listed| {
                tend::backend::pane_endpoints_match(Some(&pane.pane_id), socket, listed)
            })
    })
}

/// Backfill the daemon's registry from host panes. Idempotent.
pub(super) async fn cmd_sync(client: &Client) -> Result<()> {
    use std::fmt::Write as _;

    // Each CLI invocation resolves hosts in the user's environment rather
    // than the daemon's (which may have been started under a different
    // shell) — every active host, so a sync from a plain terminal or a tmux
    // shell still finds agents running in rmux.
    let mut report = discovery::DiscoveryReport::default();
    for backend in tend::active_backends() {
        let found = discovery::run_discovery(client, backend.as_ref())
            .await
            .context("running discovery")?;
        report.claude_code += found.claude_code;
        report.codex += found.codex;
        report.antigravity += found.antigravity;
        report.opencode += found.opencode;
        report.skipped_known += found.skipped_known;
        report.failed += found.failed;
    }

    // Build the kind breakdown only for non-zero counts so the line stays
    // readable when only one agent kind is present.
    let mut parts: Vec<String> = Vec::new();
    if report.claude_code > 0 {
        parts.push(format!("{} claude_code", report.claude_code));
    }
    if report.codex > 0 {
        parts.push(format!("{} codex", report.codex));
    }
    if report.antigravity > 0 {
        parts.push(format!("{} antigravity", report.antigravity));
    }
    if report.opencode > 0 {
        parts.push(format!("{} opencode", report.opencode));
    }

    let total = report.total_ingested();
    if total == 0 && report.skipped_known == 0 && report.failed == 0 {
        println!("no agent panes discovered");
        return Ok(());
    }

    let mut line = format!("discovered {total} agent");
    if total != 1 {
        line.push('s');
    }
    if !parts.is_empty() {
        line.push_str(": ");
        line.push_str(&parts.join(", "));
    }
    if report.skipped_known > 0 {
        // `write!` to a String never fails — unwrap is fine and avoids the
        // intermediate allocation that `push_str(&format!(..))` would do.
        let _ = write!(line, " (skipped {} already-known)", report.skipped_known);
    }
    if report.failed > 0 {
        let _ = write!(line, " — {} failed", report.failed);
    }
    println!("{line}");
    Ok(())
}

/// One-shot per-invocation overrides for `tend watch`, bundled so the
/// argument list stays a description of *this run* rather than a flat
/// parade of options.
#[derive(Debug, Clone, Default)]
pub(crate) struct WatchInvocation {
    pub(crate) include_paneless: bool,
    pub(crate) view: Option<WatchViewArg>,
    pub(crate) layout: Option<WatchLayoutArg>,
    pub(crate) screen: Option<WatchScreenArg>,
    pub(crate) sort: Option<WatchSortArg>,
    pub(crate) theme: Option<ThemeArg>,
    pub(crate) caller_pane: Option<String>,
}

pub(crate) async fn cmd_fleet_watch(
    client: &Client,
    cfg: Config,
    config_path: Option<PathBuf>,
    selector: Option<String>,
    invocation: WatchInvocation,
) -> Result<()> {
    selector
        .as_deref()
        .map(str::parse::<tend::LabelSelector>)
        .transpose()
        .map_err(anyhow::Error::msg)
        .context("invalid fleet label selector")?;
    let initial = client
        .fleet_snapshot(selector.as_deref())
        .await
        .context("reading initial fleet state from tendd")?;
    // A lone local controller is the overwhelmingly common case and should
    // feel exactly like `tend watch`: adding the Fleet feature must not insert
    // a redundant host row or discard the mature inspector and collaboration
    // surface. Host hierarchy becomes visible only when it carries information.
    if fleet_watch::uses_native_local_watch(&initial) {
        return cmd_watch(client, cfg, config_path, invocation.clone()).await;
    }
    // The Work board reads this host's Work records and multiplexers; under
    // a host header it would pass off one host's Works as the fleet's.
    let screen = invocation
        .screen
        .map_or(cfg.watch.screen, tend::config::WatchScreen::from);
    if screen == tend::config::WatchScreen::Board {
        anyhow::bail!(
            "the Work board is local to this host; run `tend watch --screen board` without --fleet"
        );
    }
    fleet_watch::run(
        client.clone(),
        &cfg,
        selector,
        initial,
        invocation,
        config_path,
    )
    .await
}

pub(crate) async fn cmd_watch(
    client: &Client,
    cfg: Config,
    config_path: Option<PathBuf>,
    invocation: WatchInvocation,
) -> Result<()> {
    let WatchInvocation {
        include_paneless,
        view,
        layout,
        screen,
        sort,
        theme,
        caller_pane,
    } = invocation;
    // watch::run restores the terminal before returning, so by the time we
    // get here it's safe to exec tmux commands that mutate the client's
    // attached session / pane.
    //
    let message_skills = cfg.message.skills.clone();
    // CLI flag wins over config — one-shot override for the current
    // invocation without touching the user's ~/.config/tend/config.toml.
    let mut watch_cfg = WatchConfig {
        hide_paneless: cfg.watch.hide_paneless && !include_paneless,
        ..cfg.watch
    };
    if let Some(view) = view {
        watch_cfg.view = view.into();
    }
    if let Some(screen) = screen {
        watch_cfg.screen = screen.into();
    }
    if let Some(layout) = layout {
        watch_cfg.layout = layout.into();
    }
    if let Some(sort) = sort {
        watch_cfg.sort = sort.keys();
    }
    watch_cfg.theme = Some(
        theme
            .map(WatchTheme::from)
            .or(watch_cfg.theme)
            .unwrap_or(cfg.ui.theme),
    );
    let activity_path = cfg
        .activity
        .enabled
        .then(|| {
            cfg.activity
                .path
                .clone()
                .or_else(paths::default_activity_file)
        })
        .flatten();
    let session_activity_path = cfg
        .session_activity
        .enabled
        .then(|| {
            cfg.session_activity
                .path
                .clone()
                .or_else(paths::default_session_activity_file)
        })
        .flatten();
    let message_composer = watch::MessageComposerConfig {
        skills: message_skills,
        collaboration_scope: cfg.collaboration.scope,
    };
    if let Some(target) = Box::pin(watch::run(
        client,
        watch_cfg,
        message_composer,
        session_activity_path,
        activity_path.clone(),
        config_path,
        caller_pane,
    ))
    .await?
    {
        match target {
            watch::WatchOpenTarget::Demo => onboarding::run(onboarding::Args {
                quick: true,
                ..Default::default()
            })?,
            watch::WatchOpenTarget::Moved(key) => agent_move::follow(&key)?,
            watch::WatchOpenTarget::TopologyPane(key) => {
                jump_to_topology_pane_logged(&key, activity_path.as_deref()).await;
            }
            watch::WatchOpenTarget::LegacyPane(pane_id) => {
                jump_to_pane_logged(&pane_id, activity_path.as_deref()).await;
            }
        }
    }
    Ok(())
}

/// `tend dashboard`: `tend watch` on its Work board screen, with the
/// dashboard's flags carried over for this run only.
pub(super) async fn cmd_dashboard(
    client: &Client,
    mut cfg: Config,
    config_path: Option<PathBuf>,
    args: &dashboard_cmd::Args,
) -> Result<()> {
    cfg.watch.board_sort = args.board_sort();
    cfg.watch.board_since = Some(args.board_since()?);
    cmd_watch(
        client,
        cfg,
        config_path,
        WatchInvocation {
            include_paneless: args.include_paneless(),
            view: None,
            layout: None,
            screen: Some(WatchScreenArg::Board),
            sort: None,
            theme: args.theme(),
            caller_pane: None,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, socket: Option<&str>, session_id: &str) -> tend::tmux::PaneInfo {
        tend::tmux::PaneInfo {
            session_group: None,
            agent_program: None,
            worker_launch_id: None,
            agent_role: None,
            agent_alias: None,
            workspace_id: None,
            work_id: None,
            socket: socket.map(Into::into),
            pane_id: id.into(),
            session_id: session_id.into(),
            session: "work".into(),
            window_id: "@1".into(),
            window_name: String::new(),
            window_index: "1".into(),
            pane_index: "0".into(),
            tty: "/dev/pts/0".into(),
            current_command: "claude".into(),
            title: String::new(),
            pane_pid: 0,
            current_path: String::new(),
        }
    }

    #[test]
    fn go_takes_the_pane_on_the_server_its_row_recorded() {
        // `%1` on two servers; the decoy is listed first.
        let panes = [
            pane("%1", Some("decoy"), "$7"),
            pane("%1", Some("work"), "$0"),
        ];
        let target = |endpoint: Option<&str>| attend::Target {
            pane: "%1".into(),
            endpoint: endpoint.map(Into::into),
        };
        let chosen = recorded_tmux_pane(&panes, &target(Some("work"))).unwrap();
        assert_eq!(chosen.session_id, "$0");
        // From a terminal on the work server (`$TMUX` holds its path).
        let on_work = Some("/tmp/tmux-1000/work");
        assert!(matches!(
            tmux_go(&panes, &target(Some("work")), on_work),
            TmuxGo::Exact(pane) if pane.session_id == "$0"
        ));
        // Outside tmux: a fresh attach to the exact server.
        assert!(matches!(
            tmux_go(&panes, &target(Some("work")), None),
            TmuxGo::Exact(pane) if pane.session_id == "$0"
        ));
        // From a terminal on the decoy server: no client is moved.
        let on_decoy = Some("/tmp/tmux-1000/decoy");
        let TmuxGo::Elsewhere(pane) = tmux_go(&panes, &target(Some("work")), on_decoy) else {
            panic!("a pane on another server is a handoff");
        };
        assert!(handoff(pane).contains("tmux -L work attach -t '$0'"));
        // The recorded server no longer lists the pane, though the decoy
        // still has a `%1`: fail closed.
        assert!(matches!(
            tmux_go(&panes, &target(Some("gone")), on_decoy),
            TmuxGo::Gone { .. }
        ));
        // A record with no server: the pane id alone, as before.
        assert!(matches!(
            tmux_go(&panes, &target(None), on_work),
            TmuxGo::Bare
        ));
    }
}
