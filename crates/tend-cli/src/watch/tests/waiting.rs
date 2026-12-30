use super::*;

fn asks(id: &str, pane: &str, kind: AgentKind, asked: &str, secs: i64) -> Agent {
    let mut agent = topology_agent(id, pane, "default", AgentState::WaitingChoice, "-", 0);
    agent.kind = kind;
    agent.last_notification = Some(asked.into());
    agent.state_entered_at = OffsetDateTime::now_utc() - time::Duration::seconds(secs);
    agent
}

fn shop_panes() -> Vec<PaneInfo> {
    vec![
        fake_topology_pane("default", "$1", "shop", "@1", "api", 0, "%1", 0),
        fake_topology_pane("default", "$1", "shop", "@2", "docs", 1, "%2", 0),
        fake_topology_pane("default", "$1", "shop", "@3", "web", 2, "%3", 0),
        fake_topology_pane("default", "$1", "shop", "@4", "infra", 3, "%4", 0),
    ]
}

/// `docs` has waited longer, so it leads, as `tend go` would.
fn shop_agents() -> Vec<Agent> {
    vec![
        asks(
            "api",
            "%1",
            AgentKind::ClaudeCode,
            "Drop the old total column now, or keep it for one release?",
            35,
        ),
        asks(
            "docs",
            "%2",
            AgentKind::Codex,
            "Which docs build should I run?",
            125,
        ),
        topology_agent("web", "%3", "default", AgentState::Working, "build", 0),
        topology_agent("infra", "%4", "default", AgentState::Idle, "plan", 0),
    ]
}

fn waiting_app(agents: Vec<Agent>, panes: Vec<PaneInfo>) -> App {
    let mut app = App::with_config(WatchConfig {
        screen: WatchScreen::Waiting,
        ..WatchConfig::default()
    });
    app.set_data(agents, panes);
    app
}

fn draw(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| render(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height).fold(String::new(), |screen, y| {
        let mut line = String::new();
        let mut x = 0;
        while x < width {
            let symbol = buffer[(x, y)].symbol();
            line.push_str(symbol);
            // A wide character owns the next cell too.
            x += u16::try_from(unicode_width::UnicodeWidthStr::width(symbol).max(1)).unwrap();
        }
        screen + line.trim_end() + "\n"
    })
}

fn capture(app: &mut App, pane: &str, text: &str) {
    app.pane_capture = Some(CapturedPane::new(
        pane.into(),
        Some("default".into()),
        text.into(),
    ));
}

fn selected(app: &App) -> &str {
    &app.waiting.selected_row().unwrap().name
}

#[test]
fn first_screen_lists_who_waits_and_shows_the_selected_one_live() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    let _ = press_key(&mut app, KeyCode::Char('j'));
    capture(
        &mut app,
        "%1",
        "● The new column is in place. One thing to settle before I write the migration.\n\n\
         \x1b[1m  Drop the old total column now, or keep it for one release?\x1b[0m\n\
         \x20 ❯ 1. Keep it for one release\n\
         \x20      Safe to roll back\n\
         \x20   2. Drop it now\n\
         \x20      Smaller table, no way back\n\
         \x20   3. Type something else\n\n\n",
    );
    let screen = draw(&mut app, 100, 24);
    println!("{screen}");
    let lines: Vec<&str> = screen.lines().collect();
    assert!(lines[0].starts_with(" tend watch"), "{screen}");
    assert!(lines[0].ends_with("2 waiting for you"), "{screen}");
    assert_eq!(
        lines[2],
        "  docs    codex   2m    Which docs build should I run?"
    );
    assert_eq!(
        lines[3],
        "> api     claude  35s   Drop the old total column now, or keep it for one release?"
    );
    assert_eq!(lines[4], "  1 working · 1 idle");
    assert!(lines[6].starts_with("  api · claude · shop"), "{screen}");
    assert!(lines[6].ends_with("(live, read-only)"), "{screen}");
    assert!(screen.contains("❯ 1. Keep it for one release"), "{screen}");
    assert!(screen.contains("3. Type something else"), "{screen}");
    for key in ["go there and answer", "Tab  all panes", "?  help"] {
        assert!(lines[23].contains(key), "{key}: {screen}");
    }
}

#[test]
fn the_picture_is_dim_even_after_a_reset_and_is_what_gets_captured() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    capture(&mut app, "%2", "\x1b[1mbold\x1b[0m plain");
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|f| render(f, &mut app)).unwrap();
    let dim: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|cell| cell.modifier.contains(Modifier::DIM))
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(dim.contains("bold plain"), "{dim}");
    assert_eq!(app.waiting.capture_pane().unwrap().pane_id, "%2");
    // The tree's own preview does not poll behind this screen.
    assert!(!app.inspector_visible);

    app.help_open = true;
    let _ = draw(&mut app, 100, 24);
    assert!(app.waiting.capture_pane().is_none());
}

#[test]
fn nobody_waiting_names_who_works_and_how_to_see_everything() {
    let agents = shop_agents().split_off(2);
    let mut app = waiting_app(agents, shop_panes());
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("0 waiting for you"), "{screen}");
    assert!(screen.contains("Nobody is waiting for you"), "{screen}");
    assert!(screen.contains("1 working  web"), "{screen}");
    assert!(screen.contains("1 idle     infra"), "{screen}");
    assert!(
        screen.contains("Tab shows every session, window and pane"),
        "{screen}"
    );
    assert!(!screen.contains("go there and answer"), "{screen}");
    assert!(matches!(
        press_key(&mut app, KeyCode::Enter),
        Action::NotApplicable(_)
    ));
}

#[test]
fn nobody_is_not_claimed_before_data_or_after_a_failed_read() {
    let mut app = App::with_config(WatchConfig {
        screen: WatchScreen::Waiting,
        ..WatchConfig::default()
    });
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("Reading agents"), "{screen}");
    assert!(!screen.contains("Nobody"), "{screen}");

    app.set_data(Vec::new(), shop_panes());
    app.last_error = Some(DaemonError {
        message: "daemon not reachable".into(),
        self_describing: true,
    });
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("daemon not reachable"), "{screen}");
    assert!(!screen.contains("Nobody"), "{screen}");
}

#[test]
fn the_first_row_is_the_one_tend_go_picks() {
    let mut agents = shop_agents();
    // An error outranks a longer wait; an idle agent that asked comes last.
    agents[2].state = AgentState::Error;
    agents[3].awaiting_reply = Some(tend::state::AwaitingReply {
        question: "Ship it?".into(),
        since: OffsetDateTime::now_utc(),
    });
    agents[3].state_entered_at = OffsetDateTime::now_utc() - time::Duration::hours(3);
    let app = waiting_app(agents, shop_panes());
    let order: Vec<_> = app.waiting.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(order, ["web", "docs", "api", "infra"]);
    assert_eq!(app.waiting.rows[3].question, "Ship it?");
}

#[test]
fn selection_stays_on_the_agent_when_the_list_reorders() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    let _ = press_key(&mut app, KeyCode::Down);
    assert_eq!(selected(&app), "api");

    let mut agents = shop_agents();
    agents[0].state = AgentState::Error;
    app.set_data(agents, shop_panes());
    assert_eq!(app.waiting.rows[0].name, "api");
    assert_eq!(selected(&app), "api");

    // Answered: the cursor stays at its place in the list.
    let mut agents = shop_agents();
    agents[0].state = AgentState::Working;
    app.set_data(agents, shop_panes());
    assert_eq!(selected(&app), "docs");
}

#[test]
fn enter_goes_to_the_pane_on_screen() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    for expected in ["%2", "%1"] {
        let screen = draw(&mut app, 100, 24);
        let shown = app.waiting.capture_pane().cloned().unwrap();
        assert!(screen.contains(&format!("  {} · ", selected(&app))));
        assert_eq!(shown.pane_id, expected);
        let Action::GoTo(target) = press_key(&mut app, KeyCode::Enter) else {
            panic!("Enter must go to the agent");
        };
        assert_eq!(target.pane, shown.pane_id);
        assert_eq!(target.endpoint.as_deref(), Some("default"));
        let _ = press_key(&mut app, KeyCode::Char('j'));
    }

    // Its pane closed since: say so rather than jump by a bare id.
    let mut app = waiting_app(shop_agents(), shop_panes().split_off(2));
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("pane is gone"), "{screen}");
    assert!(matches!(
        press_key(&mut app, KeyCode::Enter),
        Action::NotApplicable(_)
    ));
}

#[test]
fn tab_opens_the_tree_and_comes_back() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    let _ = press_key(&mut app, KeyCode::Char('j'));
    let _ = press_key(&mut app, KeyCode::Tab);
    assert_eq!(app.watch_cfg.screen, WatchScreen::Topology);
    let tree = draw(&mut app, 140, 24);
    assert!(tree.contains("Tab who waits for you"), "{tree}");
    assert!(tree.contains("1 sessions · 4 windows · 4 panes"), "{tree}");
    // The tree keeps `a` for ask.
    assert!(matches!(
        press_key(&mut app, KeyCode::Char('a')),
        Action::OpenAsk
    ));
    let _ = press_key(&mut app, KeyCode::Tab);
    assert_eq!(app.watch_cfg.screen, WatchScreen::Waiting);
    assert_eq!(selected(&app), "api");

    // While the filter is armed Tab stays with it.
    let _ = press_key(&mut app, KeyCode::Char('/'));
    assert_eq!(app.watch_cfg.screen, WatchScreen::Topology);
    assert!(app.explicit_search);
    let _ = press_key(&mut app, KeyCode::Tab);
    assert_eq!(app.watch_cfg.screen, WatchScreen::Topology);
}

#[test]
fn keys_of_the_hidden_tree_do_nothing_here() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    app.table_state.select(Some(0));
    for (code, modifiers) in [
        (KeyCode::Char('k'), KeyModifiers::ALT),
        (KeyCode::Char('x'), KeyModifiers::ALT),
        (KeyCode::Char('m'), KeyModifiers::ALT),
        (KeyCode::Char('m'), KeyModifiers::NONE),
        (KeyCode::Char('n'), KeyModifiers::NONE),
        (KeyCode::Char(':'), KeyModifiers::NONE),
        (KeyCode::Char('1'), KeyModifiers::NONE),
        (KeyCode::Char('3'), KeyModifiers::NONE),
    ] {
        let action = handle_event(Event::Key(KeyEvent::new(code, modifiers)), &mut app);
        assert!(matches!(action, Action::None), "{code:?} {modifiers:?}");
        assert!(app.confirm.is_none() && app.spawn.is_none() && app.command_palette.is_none());
        assert_eq!(app.watch_cfg.screen, WatchScreen::Waiting);
    }
    let _ = handle_event(Event::Paste("text".into()), &mut app);
    assert!(app.search_query.is_empty());
}

#[test]
fn paneless_waiters_are_counted_with_the_way_to_them() {
    let mut agents = shop_agents();
    agents[0].pane = None;
    let mut app = waiting_app(agents.clone(), shop_panes());
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("2 waiting for you"), "{screen}");
    assert!(
        screen.contains("1 waits without a pane (Tab, then P)"),
        "{screen}"
    );

    agents.remove(1);
    let mut app = waiting_app(agents, shop_panes());
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("1 waits without a pane"), "{screen}");
    assert!(!screen.contains("Nobody"), "{screen}");
}

#[test]
fn small_terminals_wide_text_and_control_characters_are_safe() {
    let mut agents = shop_agents();
    agents[1].last_notification =
        Some("이 열을\n지금 \x1b[31m지울까요?\u{202e} 아니면 한 릴리스 동안 둘까요?".into());
    let mut app = waiting_app(agents, shop_panes());
    capture(&mut app, "%2", &format!("{}\n질문입니다", "─".repeat(200)));
    for width in [1, 5, 20, 40, 60, 100] {
        for height in [1, 3, 6, 10, 24] {
            let _ = draw(&mut app, width, height);
            app.help_open = true;
            let _ = draw(&mut app, width, height);
            app.help_open = false;
        }
    }
    let screen = draw(&mut app, 40, 10);
    println!("{screen}");
    assert!(screen.contains("2 waiting for you"), "{screen}");
    assert!(screen.contains("docs"), "{screen}");
    assert!(screen.contains("이 열을 지금"), "{screen}");
    assert!(screen.contains("질문입니다"), "{screen}");
    assert!(screen.contains("?  help"), "{screen}");
    assert!(!screen.contains(['\x1b', '\u{202e}']));
}

#[test]
fn a_long_list_scrolls_with_the_cursor() {
    let panes: Vec<_> = (0..20)
        .map(|n| {
            let (window, pane) = (format!("@{n}"), format!("%{n}"));
            fake_topology_pane(
                "default",
                "$1",
                "s",
                &window,
                &format!("w{n:02}"),
                n,
                &pane,
                0,
            )
        })
        .collect();
    let agents = (0..20)
        .map(|n| {
            asks(
                &format!("a{n}"),
                &format!("%{n}"),
                AgentKind::Codex,
                "go?",
                500 - n,
            )
        })
        .collect();
    let mut app = waiting_app(agents, panes);
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("more below"), "{screen}");
    let _ = press_key(&mut app, KeyCode::End);
    let screen = draw(&mut app, 100, 24);
    assert!(screen.contains("> w19"), "{screen}");
    assert!(!screen.contains("more below"), "{screen}");
}

/// Every word of the help is on screen somewhere while scrolling through it.
#[test]
fn help_starts_with_the_first_screen_and_is_never_clipped() {
    let sizes = [(100, 24), (60, 24), (40, 10)];
    let screens = [WatchScreen::Waiting, WatchScreen::Topology];
    for (screen, (width, height)) in screens
        .into_iter()
        .flat_map(|screen| sizes.map(|size| (screen, size)))
    {
        let mut app = waiting_app(shop_agents(), shop_panes());
        app.watch_cfg.screen = screen;
        app.help_open = true;
        let mut seen = draw(&mut app, width, height);
        if width >= 60 && screen == WatchScreen::Waiting {
            // The first screen's own keys fit without scrolling.
            assert!(seen.contains("Who waits for you"), "{seen}");
            assert!(!seen.contains("j/k scroll"), "{seen}");
            assert!(!seen.contains("Alt-"), "{seen}");
        } else if width >= 60 {
            assert!(seen.contains("All panes"), "{seen}");
            assert!(seen.contains("j/k scroll"), "{seen}");
        }
        for _ in 0..200 {
            let _ = press_key(&mut app, KeyCode::Char('j'));
            seen.push_str(&draw(&mut app, width, height));
        }
        for word in help_overlay_text(screen)
            .iter()
            .flat_map(|line| line.split_whitespace())
        {
            assert!(seen.contains(word), "{width}x{height} lost {word:?}");
        }
        // The end is the end: one step back up moves at once.
        // Help that fits has nowhere to go.
        let end = app.help_scroll;
        let _ = press_key(&mut app, KeyCode::Char('k'));
        assert_eq!(app.help_scroll, end.saturating_sub(1));
    }
}

/// Two servers in different directories, both named `tend`, each with a `%1`:
/// the list keeps only their short name, so no window is named that may be the
/// other's, while the picture and Enter keep to the recorded server.
#[test]
fn a_same_named_server_is_never_taken_for_the_agents_own() {
    let mut agent = asks("api", "%1", AgentKind::ClaudeCode, "Drop it?", 35);
    agent.tmux_socket = Some("/a/tend".into());
    let panes = vec![
        fake_topology_pane("/b/tend", "$1", "other", "@1", "wrong", 0, "%1", 0),
        fake_topology_pane("/a/tend", "$1", "shop", "@1", "api", 0, "%1", 0),
    ];
    let mut app = waiting_app(vec![agent], panes);
    assert_eq!(selected(&app), "%1");
    // A picture of the other server's pane is not shown as this one's.
    app.pane_capture = Some(CapturedPane::new(
        "%1".into(),
        Some("/b/tend".into()),
        "someone else".into(),
    ));
    let screen = draw(&mut app, 100, 24);
    assert!(!screen.contains("someone else"), "{screen}");
    assert!(!screen.contains("wrong"), "{screen}");
    let (_, target, socket) = app.waiting.capture_target().unwrap();
    assert_eq!(target.unwrap().endpoint.as_deref(), Some("/a/tend"));
    assert_eq!(socket, Some("/a/tend"));
    let Action::GoTo(target) = press_key(&mut app, KeyCode::Enter) else {
        panic!("Enter must go to the agent");
    };
    assert_eq!(target.endpoint.as_deref(), Some("/a/tend"));
}

/// A row recorded without its server goes to the one its pane was found on.
#[test]
fn an_agent_without_a_server_opens_where_its_picture_comes_from() {
    let agent = asks("api", "%1", AgentKind::ClaudeCode, "Drop it?", 35);
    let mut app = waiting_app(vec![agent.clone()], shop_panes());
    let mut topology = app.topology.clone();
    let mut unrecorded = agent;
    unrecorded.tmux_socket = None;
    for session in &mut topology.sessions {
        session.key.endpoint.socket = "/b/tend".into();
        for pane in session.windows.iter_mut().flat_map(|w| &mut w.panes) {
            pane.key.window.session.endpoint.socket = "/b/tend".into();
        }
    }
    let panes = shop_panes();
    app.waiting.refresh(&[unrecorded], &panes, &topology);
    app.waiting.preview_visible = true;
    let (_, target, _) = app.waiting.capture_target().unwrap();
    assert_eq!(target.unwrap().endpoint.as_deref(), Some("/b/tend"));
    let Action::GoTo(target) = press_key(&mut app, KeyCode::Enter) else {
        panic!("Enter must go to the agent");
    };
    assert_eq!(target.endpoint.as_deref(), Some("/b/tend"));
}

/// Why Enter could not go stays readable in watch until the cursor moves.
#[test]
fn a_blocked_jump_is_explained_in_place_of_the_picture() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    let _ = draw(&mut app, 100, 24);
    assert!(app.waiting.block("on another tmux server".into()));
    assert!(draw(&mut app, 100, 24).contains("on another tmux server"));
    let _ = press_key(&mut app, KeyCode::Down);
    assert!(!draw(&mut app, 100, 24).contains("on another tmux server"));
}

#[test]
fn leaving_the_tree_drops_its_picture() {
    let mut app = waiting_app(shop_agents(), shop_panes());
    app.apply_screen(WatchScreen::Topology);
    capture(&mut app, "%1", "someone else");
    app.inspector_visible = true;
    app.apply_screen(WatchScreen::Waiting);
    assert!(app.pane_capture.is_none());
    // The loop captures before it draws: nothing of the tree may be read.
    assert!(!app.inspector_visible);
    app.waiting.preview_visible = true;
    app.apply_screen(WatchScreen::Topology);
    assert!(app.waiting.capture_target().is_none());
}

#[test]
fn search_on_an_empty_install_opens_the_tree_first() {
    let mut app = waiting_app(vec![], vec![]);
    let _ = press_key(&mut app, KeyCode::Char('/'));
    assert_eq!(app.watch_cfg.screen, WatchScreen::Topology);
    assert!(app.explicit_search);
}

#[test]
fn help_keeps_words_wider_than_the_window() {
    let text = help_overlay_text(WatchScreen::Topology);
    let letters = |line: &str| line.split_whitespace().collect::<String>();
    for width in [6, 14, 25, 38, 60] {
        let lines = super::super::render::help_lines(&text, width);
        assert!(lines.iter().all(|line| line.width() <= width), "{width}");
        let shown: String = lines
            .iter()
            .map(|line| letters(&line.to_string()))
            .collect();
        assert_eq!(
            shown,
            text.iter().map(|line| letters(line)).collect::<String>()
        );
    }
}
