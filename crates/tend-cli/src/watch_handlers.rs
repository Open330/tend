use super::{
    agent_move, all_panes, attend, dashboard_cmd, discovery, fleet_watch, jump_to_pane,
    jump_to_pane_cmux, jump_to_pane_logged, jump_to_topology_pane_logged, onboarding, paths, watch,
    Client, Config, Context, PathBuf, Result, ThemeArg, WatchConfig, WatchLayoutArg,
    WatchScreenArg, WatchSortArg, WatchTheme, WatchViewArg,
};
use std::path::Path;
use tend::config::{WatchScreen, WatchStart};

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
    let Some(target) = attend::run(client, panes, args).await? else {
        return Ok(());
    };
    match go_route(&target) {
        GoRoute::Cmux => {
            let backend = target.endpoint.map_or_else(
                tend::backend::cmux::CmuxBackend::new,
                tend::backend::cmux::CmuxBackend::with_endpoint,
            );
            jump_to_pane_cmux(&backend, &target.pane);
        }
        GoRoute::Tmux => {
            go_tmux(&target, None).await?;
        }
        GoRoute::Native => jump_to_pane(&target.pane),
    }
    Ok(())
}

fn tmux_route(target: &attend::Target) -> TmuxGo {
    let caller = std::env::var("TMUX").ok();
    let caller_server = caller.as_deref().and_then(|value| value.split(',').next());
    tmux_go(
        target,
        caller_server,
        &tend::tmux::scanner::enumerate_sockets(),
        tend::tmux::resolve_pane_at,
    )
}

/// Why this terminal cannot be taken to a tmux pane, and what to do instead.
pub(crate) fn go_blocked(target: &attend::Target) -> Option<String> {
    match tmux_route(target) {
        TmuxGo::Elsewhere { pane, server } => Some(handoff(&pane, &server)),
        TmuxGo::Refused(why) => Some(why),
        TmuxGo::Exact(_) | TmuxGo::Bare => None,
    }
}

/// Take the person to a tmux pane, on the server it was recorded on.
async fn go_tmux(target: &attend::Target, activity_path: Option<&Path>) -> Result<()> {
    match tmux_route(target) {
        TmuxGo::Exact(key) => jump_to_topology_pane_logged(&key, activity_path).await,
        TmuxGo::Elsewhere { pane, server } => println!("{}", handoff(&pane, &server)),
        TmuxGo::Refused(why) => anyhow::bail!(why),
        TmuxGo::Bare => jump_to_pane_logged(&target.pane, activity_path).await,
    }
    Ok(())
}

/// Which navigation a `go` target takes, by its pane id's own namespace.
#[derive(Debug, PartialEq, Eq)]
enum GoRoute {
    Cmux,
    /// A tmux `%N`: pinned to its recorded server ([`tmux_go`]).
    Tmux,
    /// rmux, zellij, herdr and unrecognized ids: their own routes in
    /// `jump_to_pane`, whatever endpoint the row carries.
    Native,
}

fn go_route(target: &attend::Target) -> GoRoute {
    match tend::backend::pane_id_host_kind(&target.pane) {
        Some(tend::HostKind::Cmux) => GoRoute::Cmux,
        Some(tend::HostKind::Tmux) => GoRoute::Tmux,
        _ => GoRoute::Native,
    }
}

/// How `go` reaches a tmux target.
#[derive(Debug)]
enum TmuxGo {
    /// The row's own server, by its full socket path, lists the pane, and
    /// this terminal (if it is in tmux at all) is on that same server.
    Exact(tend::PaneKey),
    /// The pane is on another tmux server than this terminal's. A client
    /// cannot be switched across servers, and moving the target server's
    /// own clients would change a view nobody asked for: say where it is.
    Elsewhere {
        pane: Box<tend::tmux::PaneInfo>,
        server: std::path::PathBuf,
    },
    /// The row's server cannot be pinned to one socket, or no longer lists
    /// the pane. Pane ids repeat across servers, so the bare id could land
    /// anywhere: stop.
    Refused(String),
    /// The row names no server (an older record): the pane id alone.
    Bare,
}

/// Route a tmux `go`. `sockets` are the live tmux sockets; `resolve`
/// lists a pane on exactly one socket. A recorded path is used as is; a
/// legacy short name only when exactly one live socket has that name.
/// Servers are compared by full path, never by their file name, so two
/// `-S` sockets in different directories with one name stay two servers.
fn tmux_go(
    target: &attend::Target,
    caller_server: Option<&str>,
    sockets: &[std::path::PathBuf],
    resolve: impl Fn(&std::path::Path, &str) -> Option<tend::tmux::PaneInfo>,
) -> TmuxGo {
    let Some(recorded) = target.endpoint.as_deref().map(str::trim) else {
        return TmuxGo::Bare;
    };
    let server = match pin(&target.pane, recorded, sockets) {
        Ok(server) => server,
        Err(why) => return TmuxGo::Refused(why),
    };
    let Some(pane) = resolve(&server, &target.pane) else {
        return TmuxGo::Refused(format!(
            "pane {} on tmux server {} is gone; not jumping by its id alone",
            target.pane,
            server.display()
        ));
    };
    if caller_server.is_some_and(|caller| !same_path(std::path::Path::new(caller), &server)) {
        return TmuxGo::Elsewhere {
            pane: Box::new(pane),
            server,
        };
    }
    let key = tend::PaneKey {
        window: tend::WindowKey {
            session: tend::SessionKey {
                endpoint: tend::BackendEndpoint {
                    host: tend::HostKind::Tmux,
                    socket: server.to_string_lossy().into_owned(),
                },
                session_id: pane.session_id.clone(),
            },
            window_id: pane.window_id.clone(),
        },
        pane_id: pane.pane_id.clone(),
    };
    TmuxGo::Exact(key)
}

/// The one server `target` was recorded on, or why it cannot be told.
pub(crate) fn pin_server(
    target: &attend::Target,
    sockets: &[std::path::PathBuf],
) -> std::result::Result<std::path::PathBuf, String> {
    pin(
        &target.pane,
        target.endpoint.as_deref().unwrap_or_default().trim(),
        sockets,
    )
}

/// A recorded path as it is; a short name only when exactly one live socket
/// has it.
fn pin(
    pane: &str,
    recorded: &str,
    sockets: &[std::path::PathBuf],
) -> std::result::Result<std::path::PathBuf, String> {
    if recorded.contains('/') {
        return Ok(std::path::PathBuf::from(recorded));
    }
    let named: Vec<_> = sockets
        .iter()
        .filter(|socket| socket.file_name().and_then(|name| name.to_str()) == Some(recorded))
        .collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!(
            "pane {pane} was on tmux server {recorded}, which is not running; not jumping by its id alone"
        )),
        _ => Err(format!(
            "{} tmux servers are named {recorded}; not guessing which holds pane {pane}",
            named.len()
        )),
    }
}

/// Whether two socket paths name one file: compared resolved when both
/// resolve (tmux realpaths `TMUX_TMPDIR`), else as written.
fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Where a pane on another tmux server is, and how to get there.
fn handoff(pane: &tend::tmux::PaneInfo, server: &std::path::Path) -> String {
    format!(
        "tend: the agent that needs you is in {} ({}:{}, pane {}) on tmux server {}, \
         not this terminal's. Open it from another terminal: tmux -S {} attach -t {}",
        pane.session,
        pane.session,
        pane.window_index,
        pane.pane_id,
        server.display(),
        tend::work_control::shell_quote(&server.to_string_lossy()),
        tend::work_control::shell_quote(&pane.session_id)
    )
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
    /// `--all` or `--fold-earlier`: about the tree, so it opens the tree.
    pub(crate) folds_tree: bool,
    pub(crate) view: Option<WatchViewArg>,
    pub(crate) layout: Option<WatchLayoutArg>,
    pub(crate) screen: Option<WatchScreenArg>,
    pub(crate) sort: Option<WatchSortArg>,
    pub(crate) theme: Option<ThemeArg>,
    pub(crate) caller_pane: Option<String>,
}

/// The list this run opens on. `--screen` wins. Otherwise who waits for you,
/// unless the config file or a flag shaped the tree: then the tree, which is
/// what was asked for.
fn start_screen(cfg: &WatchConfig, invocation: &WatchInvocation) -> WatchScreen {
    if let Some(screen) = invocation.screen {
        return screen.into();
    }
    let shapes_tree = invocation.view.is_some()
        || invocation.layout.is_some()
        || invocation.sort.is_some()
        || invocation.include_paneless
        || invocation.folds_tree;
    match (shapes_tree, cfg.start) {
        (true, _) => WatchScreen::Topology,
        (false, WatchStart::Configured) => cfg.screen,
        (false, WatchStart::Waiting) => WatchScreen::Waiting,
    }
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
    let screen = start_screen(&cfg.watch, &invocation);
    let WatchInvocation {
        include_paneless,
        folds_tree: _,
        view,
        layout,
        screen: _,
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
        screen,
        ..cfg.watch
    };
    if let Some(view) = view {
        watch_cfg.view = view.into();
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
            watch::WatchOpenTarget::Go(target) => {
                go_tmux(&target, activity_path.as_deref()).await?;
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
            folds_tree: false,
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

    #[test]
    fn watch_opens_on_who_waits_unless_the_tree_was_asked_for() {
        let plain = WatchInvocation::default();
        let cfg = WatchConfig::default();
        assert_eq!(start_screen(&cfg, &plain), WatchScreen::Waiting);

        // `[watch] view`/`layout` in the file, then each `screen` value.
        let chosen = |screen| WatchConfig {
            start: WatchStart::Configured,
            screen,
            ..WatchConfig::default()
        };
        for screen in [
            WatchScreen::Topology,
            WatchScreen::Collab,
            WatchScreen::Board,
            WatchScreen::Waiting,
        ] {
            assert_eq!(start_screen(&chosen(screen), &plain), screen);
        }

        for tree in [
            WatchInvocation {
                view: Some(WatchViewArg::Pane),
                ..WatchInvocation::default()
            },
            WatchInvocation {
                layout: Some(WatchLayoutArg::Work),
                ..WatchInvocation::default()
            },
            WatchInvocation {
                include_paneless: true,
                ..WatchInvocation::default()
            },
            WatchInvocation {
                folds_tree: true,
                ..WatchInvocation::default()
            },
        ] {
            assert_eq!(start_screen(&cfg, &tree), WatchScreen::Topology);
            for screen in [
                WatchScreen::Waiting,
                WatchScreen::Board,
                WatchScreen::Collab,
            ] {
                assert_eq!(start_screen(&chosen(screen), &tree), WatchScreen::Topology);
            }
        }
        let flag = WatchInvocation {
            screen: Some(WatchScreenArg::Waiting),
            ..WatchInvocation::default()
        };
        assert_eq!(
            start_screen(&chosen(WatchScreen::Topology), &flag),
            WatchScreen::Waiting
        );
    }

    fn pane(id: &str, session_id: &str) -> tend::tmux::PaneInfo {
        tend::tmux::PaneInfo {
            dead: None,
            server_started_at: None,
            session_group: None,
            agent_program: None,
            worker_launch_id: None,
            worker_input_readiness: None,
            agent_role: None,
            agent_alias: None,
            workspace_id: None,
            work_id: None,
            socket: None,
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

    fn target(pane: &str, endpoint: Option<&str>) -> attend::Target {
        attend::Target {
            pane: pane.into(),
            endpoint: endpoint.map(Into::into),
        }
    }

    /// Two `-S` servers named `tend` in different directories, plus a
    /// `-L decoy` server; each has a `%1`. Only `/a/tend` holds the target
    /// session `$0`.
    fn servers() -> Vec<PathBuf> {
        ["/a/tend", "/b/tend", "/tmp/tmux-1000/decoy"]
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }

    fn resolve(server: &Path, id: &str) -> Option<tend::tmux::PaneInfo> {
        match (server.to_str()?, id) {
            ("/a/tend", "%1") => Some(pane("%1", "$0")),
            ("/b/tend", "%1") => Some(pane("%1", "$7")),
            ("/tmp/tmux-1000/decoy", "%1") => Some(pane("%1", "$3")),
            _ => None,
        }
    }

    #[test]
    fn go_jumps_only_on_the_exact_server_its_row_recorded() {
        let sockets = servers();
        // From a terminal on that very server.
        let TmuxGo::Exact(key) = tmux_go(
            &target("%1", Some("/a/tend")),
            Some("/a/tend"),
            &sockets,
            resolve,
        ) else {
            panic!("same server is a jump");
        };
        assert_eq!(key.window.session.endpoint.socket, "/a/tend");
        assert_eq!(key.window.session.session_id, "$0");
        // Outside tmux: a fresh attach to the exact server.
        assert!(matches!(
            tmux_go(&target("%1", Some("/a/tend")), None, &sockets, resolve),
            TmuxGo::Exact(_)
        ));
        // Same file name, another directory: another server, a handoff.
        let TmuxGo::Elsewhere { pane, server } = tmux_go(
            &target("%1", Some("/a/tend")),
            Some("/b/tend"),
            &sockets,
            resolve,
        ) else {
            panic!("a same-named socket elsewhere is another server");
        };
        assert_eq!(pane.session_id, "$0");
        assert!(handoff(&pane, &server).contains("tmux -S '/a/tend' attach -t '$0'"));
        // A path with an apostrophe stays one shell word.
        assert!(handoff(&pane, Path::new("/tmp/it's/tend"))
            .contains(r"tmux -S '/tmp/it'\''s/tend' attach"));
    }

    #[test]
    fn go_routes_each_host_by_its_pane_id() {
        // An rmux row with its native endpoint keeps the rmux route.
        let rmux = target(
            &format!("{}%3", tend::backend::rmux::PANE_ID_PREFIX),
            Some("/run/user/1000/rmux/default"),
        );
        assert_eq!(go_route(&rmux), GoRoute::Native);
        assert_eq!(go_route(&target("%3", Some("/a/tend"))), GoRoute::Tmux);
        assert_eq!(go_route(&target("herdr:w1:p1", Some("x"))), GoRoute::Native);
    }

    #[test]
    fn go_refuses_what_it_cannot_pin_to_one_server() {
        let sockets = servers();
        // A legacy short name two servers share.
        assert!(matches!(
            tmux_go(&target("%1", Some("tend")), None, &sockets, resolve),
            TmuxGo::Refused(why) if why.contains("2 tmux servers")
        ));
        // A unique short name resolves to its one path.
        assert!(matches!(
            tmux_go(&target("%1", Some("decoy")), None, &sockets, resolve),
            TmuxGo::Exact(key) if key.window.session.session_id == "$3"
        ));
        // The recorded server is gone though the decoy still has a `%1`.
        assert!(matches!(
            tmux_go(&target("%1", Some("gone")), None, &sockets, resolve),
            TmuxGo::Refused(_)
        ));
        // The recorded server no longer lists the pane.
        assert!(matches!(
            tmux_go(&target("%9", Some("/a/tend")), None, &sockets, resolve),
            TmuxGo::Refused(_)
        ));
        // No recorded server: the pane id alone, as before.
        assert!(matches!(
            tmux_go(&target("%1", None), None, &sockets, resolve),
            TmuxGo::Bare
        ));
    }
}
