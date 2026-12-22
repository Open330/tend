//! The top-level `tend --help`, grouped by what each command is for.
//!
//! clap lists subcommands in one flat block, which at ~45 commands buries the
//! handful used every day among setup and debugging tools. The help body is
//! built from [`GROUPS`]; a test fails when a visible subcommand is missing
//! from it, so new commands cannot silently drop out of the help.
//!
//! The default help shows three examples. `--help --all` lists the grouped
//! inventory and Labs; `tend work --help --all` includes Work authoring. All
//! command names still parse.

use clap::Command;
use std::ffi::OsString;
use std::fmt::Write as _;

use crate::onboarding::{tr, Language, UiLanguage};

/// Every visible top-level subcommand, by purpose, in display order.
pub(crate) const GROUPS: &[(&str, &[&str])] = &[
    (
        "Everyday",
        &["new", "status", "your-turn", "watch", "attend", "start"],
    ),
    (
        "Other views",
        &["agents", "dashboard", "peek", "sidebar", "recap", "review"],
    ),
    (
        "Collaborate",
        &[
            "peer", "peers", "workers", "msg", "identity", "ask", "skill", "external",
        ],
    ),
    (
        "Tasks & layout",
        &[
            "work",
            "workspace",
            "worktrees",
            "servers",
            "window",
            "agent",
        ],
    ),
    ("Save & restore", &["snapshot", "restore", "reload"]),
    ("Fleet", &["fleet"]),
    ("Run & automate", &["proc", "automation", "swap"]),
    (
        "Setup",
        &[
            "init", "onboard", "doctor", "health", "config", "upgrade", "daemon", "registry", "mcp",
        ],
    ),
];

/// Top-level commands hidden from the default help, shown by `--all`.
pub(crate) const ADVANCED: &[(&str, &[&str])] = &[("Labs", &["stats", "timeline"])];

/// `tend work` authoring subcommands hidden from `tend work --help`, shown
/// by `--all`. The Mac app and editors call them; people rarely type them.
pub(crate) const ADVANCED_WORK: &[&str] = &["compose", "preset", "pipeline", "route"];

/// Strips `--all` from a pure help request and says whether it was there.
/// A pure request is `--all` plus only help words (`-h`, `--help`, `help`)
/// and at most `work`: `tend --help --all`, `tend help --all`,
/// `tend work --help --all`, `tend help work --all`, `tend work help --all`.
/// Anything else is left exactly as typed, so an `--all` meant for a
/// command (`tend swap --all -h`) or forwarded to a child process
/// (`tend proc run -- echo --all --help`) is never touched.
pub(crate) fn take_help_all(argv: Vec<OsString>) -> (Vec<OsString>, bool) {
    let rest = argv.get(1..).unwrap_or_default();
    let count = |word: &str| rest.iter().filter(|arg| *arg == word).count();
    let help = rest
        .iter()
        .any(|arg| arg == "-h" || arg == "--help" || arg == "help");
    let pure = rest.iter().all(|arg| {
        ["--all", "-h", "--help", "help", "work", "task"]
            .iter()
            .any(|word| arg == word)
    });
    if count("--all") != 1 || !help || !pure || count("work") + count("task") > 1 {
        return (argv, false);
    }
    (
        argv.into_iter().filter(|arg| arg != "--all").collect(),
        true,
    )
}

/// With `all`, un-hides [`ADVANCED`] and `work`'s [`ADVANCED_WORK`] so clap
/// lists them; without it, `tend work --help` ends with how to see them.
pub(crate) fn with_advanced(mut command: Command, all: bool) -> Command {
    if !all {
        return command.mut_subcommand("work", |work| {
            work.after_help(
                "More: `tend work --help --all` also lists Work authoring \
                 (pipeline, route, preset, compose).",
            )
        });
    }
    for name in ADVANCED.iter().flat_map(|(_, names)| names.iter()) {
        command = command.mut_subcommand(*name, |sub| sub.hide(false));
    }
    command.mut_subcommand("work", |work| {
        ADVANCED_WORK.iter().fold(work, |work, name| {
            work.mut_subcommand(*name, |sub| sub.hide(false))
        })
    })
}

/// Copyable commands for the three things a newcomer can do first.
pub(crate) fn examples(language: UiLanguage) -> String {
    let observe = tr(language, "Watch existing agents", "실행 중인 에이전트 보기");
    let start = tr(language, "Start task", "작업 시작");
    let answer = tr(
        language,
        "Go to the agent waiting for your answer",
        "응답을 기다리는 에이전트로 이동",
    );
    let prompt = tr(
        language,
        "Fix the login timeout",
        "로그인 시간 초과 문제 수정",
    );
    let all = tr(
        language,
        "See all commands with `tend --help --all`.",
        "모든 명령을 보려면 `tend --help --all`을 실행하세요.",
    );
    format!("  # {observe}\n  tend watch\n\n  # {start}\n  tend new \"{prompt}\"\n\n  # {answer}\n  tend attend\n\n{all}\n\n")
}

pub(crate) fn grouped_commands(command: &Command, all: bool) -> String {
    if !all {
        return examples(Language::Auto.resolve());
    }
    let groups = GROUPS.iter().chain(ADVANCED);
    let width = groups
        .clone()
        .flat_map(|(_, names)| names.iter())
        .map(|name| display_name(command, name).chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (heading, names) in groups {
        let _ = writeln!(out, "{heading}:");
        for name in *names {
            let about = command
                .find_subcommand(name)
                .and_then(|sub| sub.get_about())
                .map(|about| first_sentence(&about.to_string()))
                .unwrap_or_default();
            let _ = writeln!(out, "  {:<width$}  {about}", display_name(command, name));
        }
        out.push('\n');
    }
    out
}

/// `attend (go)`: the name plus its visible aliases.
fn display_name(command: &Command, name: &str) -> String {
    let aliases: Vec<&str> = command
        .find_subcommand(name)
        .map(|sub| sub.get_visible_aliases().collect())
        .unwrap_or_default();
    if aliases.is_empty() {
        name.to_owned()
    } else {
        format!("{name} ({})", aliases.join(", "))
    }
}

/// Longest summary shown per command; the full text stays in
/// `tend <command> --help`.
const SUMMARY_CHARS: usize = 72;

/// The help line up to its first sentence or dash clause, whichever comes
/// first, capped at [`SUMMARY_CHARS`].
fn first_sentence(about: &str) -> String {
    let line = about.lines().next().unwrap_or_default().trim();
    let end = [" — ", ". ", ": "]
        .iter()
        .flat_map(|delimiter| line.match_indices(delimiter).map(|(at, _)| at))
        .filter(|&at| is_sentence_break(&line[..at]))
        .min()
        .unwrap_or(line.len());
    let sentence = line[..end].trim_end_matches('.');
    if sentence.chars().count() <= SUMMARY_CHARS {
        return sentence.to_owned();
    }
    let cut: String = sentence.chars().take(SUMMARY_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// A delimiter ends the summary unless it sits inside parentheses
/// ("(default: `$TMUX_PANE`)") or follows a one-word label ("Debug: …").
fn is_sentence_break(before: &str) -> bool {
    before.matches('(').count() == before.matches(')').count() && before.contains(' ')
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};
    use std::collections::HashSet;

    #[test]
    fn every_visible_command_is_in_exactly_one_group() {
        let command = crate::Args::command();
        let visible: HashSet<&str> = command
            .get_subcommands()
            .filter(|sub| !sub.is_hide_set())
            .map(Command::get_name)
            .collect();
        let mut grouped = HashSet::new();
        for (_, names) in ADVANCED {
            for name in *names {
                let sub = command.find_subcommand(name).expect(name);
                assert!(sub.is_hide_set(), "`{name}` is advanced: hide it");
            }
        }
        for (_, names) in GROUPS {
            for name in *names {
                assert!(grouped.insert(*name), "`{name}` is listed twice");
                assert!(
                    visible.contains(name),
                    "`{name}` is grouped but not a visible command"
                );
            }
        }
        let missing: Vec<_> = visible.difference(&grouped).collect();
        assert!(
            missing.is_empty(),
            "add these to help_groups::GROUPS: {missing:?}"
        );
    }

    #[test]
    fn internal_entrypoints_are_hidden_but_still_parse() {
        let command = crate::Args::command();
        for name in ["hook", "relay", "status-line"] {
            let sub = command.find_subcommand(name).expect(name);
            assert!(sub.is_hide_set(), "`{name}` is invoked by tools, not typed");
        }
        assert!(crate::Args::try_parse_from(["tend", "status-line", "--needs-attention"]).is_ok());
        let help = grouped_commands(&command, false);
        assert!(help.contains("tend attend"));
        assert!(grouped_commands(&command, true).contains("attend (go)"));
        assert!(!help.contains("relay"));
    }

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn help_all_lists_labs_and_work_authoring() {
        for language in [UiLanguage::En, UiLanguage::Ko] {
            let everyday = examples(language);
            let examples: Vec<_> = everyday
                .lines()
                .filter_map(|line| line.strip_prefix("  tend "))
                .collect();
            assert_eq!(examples.len(), 3, "{everyday}");
            assert_eq!(examples[0], "watch");
            assert!(examples[1].starts_with("new \""), "{everyday}");
            assert_eq!(examples[2], "attend");
            assert!(everyday.contains("--help --all"));
            assert!(!everyday.contains("doctor"));
        }

        let all = with_advanced(crate::Args::command(), true);
        let listed = grouped_commands(&all, true);
        assert!(
            listed.contains("Labs:") && listed.contains("  stats") && listed.contains("  timeline")
        );
        for entry in [
            "doctor",
            "peek",
            "sidebar",
            "daemon",
            "registry",
            "your-turn",
            "review",
        ] {
            assert!(listed.contains(&format!("  {entry}")), "{listed}");
        }
        assert!(!all.find_subcommand("stats").expect("stats").is_hide_set());
        let work = all.find_subcommand("work").expect("work");
        for name in ADVANCED_WORK {
            assert!(
                !work.find_subcommand(name).expect(name).is_hide_set(),
                "{name}"
            );
        }
        let plain = crate::Args::command();
        let work = plain.find_subcommand("work").expect("work");
        for name in ADVANCED_WORK {
            assert!(
                work.find_subcommand(name).expect(name).is_hide_set(),
                "{name}"
            );
        }
    }

    #[test]
    fn help_all_is_taken_only_from_a_help_request() {
        assert_eq!(
            take_help_all(argv(&["tend", "--help", "--all"])),
            (argv(&["tend", "--help"]), true)
        );
        assert_eq!(
            take_help_all(argv(&["tend", "--all", "-h"])),
            (argv(&["tend", "-h"]), true)
        );
        assert_eq!(
            take_help_all(argv(&["tend", "work", "--help", "--all"])),
            (argv(&["tend", "work", "--help"]), true)
        );
        assert_eq!(
            take_help_all(argv(&["tend", "help", "--all"])),
            (argv(&["tend", "help"]), true)
        );
        assert_eq!(
            take_help_all(argv(&["tend", "help", "work", "--all"])),
            (argv(&["tend", "help", "work"]), true)
        );
        assert_eq!(
            take_help_all(argv(&["tend", "work", "help", "--all"])),
            (argv(&["tend", "work", "help"]), true)
        );
        // Left exactly as typed: a command's own --all, forwarded child
        // arguments (with or without `--`), and plain help.
        for kept in [
            &["tend", "swap", "--all", "--to", "same"][..],
            &["tend", "swap", "--all", "-h"],
            &[
                "tend",
                "proc",
                "run",
                "--detach",
                "--",
                "/bin/echo",
                "--all",
                "--help",
            ],
            &[
                "tend",
                "proc",
                "run",
                "--detach",
                "/bin/echo",
                "--all",
                "-h",
            ],
            &["tend", "--help"],
            &["tend", "--all"],
        ] {
            assert_eq!(take_help_all(argv(kept)), (argv(kept), false), "{kept:?}");
        }
    }

    /// Hidden from help, still typed and scripted the same way.
    #[test]
    fn advanced_commands_still_parse() {
        assert!(matches!(parse(&["tend", "stats"]), crate::Cmd::Stats(_)));
        assert!(matches!(
            parse(&["tend", "timeline"]),
            crate::Cmd::Timeline(_)
        ));
        for argv in [
            &["tend", "work", "preset", "--help"][..],
            &["tend", "work", "pipeline", "--help"],
            &["tend", "work", "route", "--help"],
            &["tend", "work", "compose", "--help"],
        ] {
            let error = crate::Args::try_parse_from(argv).expect_err("help exits");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp,
                "{argv:?}"
            );
        }
    }

    /// Former top-level names that now live under a parent command.
    const MOVED: &[&str] = &[
        "logs", "sync", "prune", "panes", "run", "attach", "detach", "register", "report",
        "activity", "host",
    ];

    fn parse(argv: &[&str]) -> crate::Cmd {
        crate::Args::try_parse_from(argv)
            .unwrap_or_else(|error| panic!("{argv:?}: {error}"))
            .cmd
            .expect("explicit subcommand")
    }

    /// Commands that moved under a parent keep their old top-level name as a
    /// hidden alias, so scripts and hook configs written against it still run.
    #[test]
    fn moved_commands_keep_their_old_names() {
        let command = crate::Args::command();
        for old in MOVED {
            let sub = command.find_subcommand(old).expect(old);
            assert!(sub.is_hide_set(), "`{old}` moved under a parent; hide it");
        }

        let crate::Cmd::Logs(old) = parse(&["tend", "logs", "-n", "5", "-N"]) else {
            panic!("`tend logs` must still parse");
        };
        let crate::Cmd::Daemon {
            action: crate::daemon::Action::Logs(new),
        } = parse(&["tend", "daemon", "logs", "-n", "5", "-N"])
        else {
            panic!("`tend daemon logs` must parse");
        };
        assert_eq!(format!("{old:?}"), format!("{new:?}"));

        let prune = ["--older-than", "30m", "--all", "-y"];
        let old_argv: Vec<&str> = ["tend", "prune"].iter().chain(&prune).copied().collect();
        let new_argv: Vec<&str> = ["tend", "registry", "prune"]
            .iter()
            .chain(&prune)
            .copied()
            .collect();
        let crate::Cmd::Prune(old) = parse(&old_argv) else {
            panic!("`tend prune` must still parse");
        };
        let crate::Cmd::Registry {
            action: crate::RegistryCmd::Prune(new),
        } = parse(&new_argv)
        else {
            panic!("`tend registry prune` must parse");
        };
        assert_eq!(format!("{old:?}"), format!("{new:?}"));
        assert!(matches!(parse(&["tend", "sync"]), crate::Cmd::Sync));
        assert!(matches!(
            parse(&["tend", "registry", "sync"]),
            crate::Cmd::Registry {
                action: crate::RegistryCmd::Sync
            }
        ));
        assert!(matches!(parse(&["tend", "panes"]), crate::Cmd::Panes));

        let run = ["--name", "job", "--detach", "--", "sleep", "-x"];
        let old_argv: Vec<&str> = ["tend", "run"].iter().chain(&run).copied().collect();
        let new_argv: Vec<&str> = ["tend", "proc", "run"]
            .iter()
            .chain(&run)
            .copied()
            .collect();
        let crate::Cmd::Run(old) = parse(&old_argv) else {
            panic!("`tend run` must still parse");
        };
        let crate::Cmd::Proc {
            action: crate::ProcCmd::Run(new),
        } = parse(&new_argv)
        else {
            panic!("`tend proc run` must parse");
        };
        assert_eq!(format!("{old:?}"), format!("{new:?}"));
        assert_eq!(new.command, ["sleep", "-x"]);

        let register = ["--name", "loop", "--pid", "42", "--pane", "%3"];
        let old_argv: Vec<&str> = ["tend", "register"]
            .iter()
            .chain(&register)
            .copied()
            .collect();
        let new_argv: Vec<&str> = ["tend", "proc", "register"]
            .iter()
            .chain(&register)
            .copied()
            .collect();
        let crate::Cmd::Register(old) = parse(&old_argv) else {
            panic!("`tend register` must still parse");
        };
        let crate::Cmd::Proc {
            action: crate::ProcCmd::Register(new),
        } = parse(&new_argv)
        else {
            panic!("`tend proc register` must parse");
        };
        assert_eq!(format!("{old:?}"), format!("{new:?}"));

        assert!(matches!(
            parse(&["tend", "attach", "s1"]),
            crate::Cmd::Attach { session } if session == "s1"
        ));
        assert!(matches!(
            parse(&["tend", "proc", "attach", "s1"]),
            crate::Cmd::Proc { action: crate::ProcCmd::Attach { session } } if session == "s1"
        ));
        assert!(matches!(
            parse(&["tend", "detach", "s1"]),
            crate::Cmd::Detach { session } if session == "s1"
        ));
        assert!(matches!(
            parse(&["tend", "proc", "detach", "s1"]),
            crate::Cmd::Proc { action: crate::ProcCmd::Detach { session } } if session == "s1"
        ));
    }

    #[test]
    fn stats_views_keep_their_old_names() {
        let report = ["--since", "week", "--limit", "3", "--markdown"];
        let old_argv: Vec<&str> = ["tend", "report"].iter().chain(&report).copied().collect();
        let new_argv: Vec<&str> = ["tend", "stats", "report"]
            .iter()
            .chain(&report)
            .copied()
            .collect();
        let crate::Cmd::Report(old) = parse(&old_argv) else {
            panic!("`tend report` must still parse");
        };
        let crate::Cmd::Stats(new) = parse(&new_argv) else {
            panic!("`tend stats report` must parse");
        };
        let Some(crate::stats::StatsCmd::Report(view_args)) = new.action() else {
            panic!("`tend stats report` must select the report view");
        };
        assert_eq!(format!("{:?}", old.args), format!("{view_args:?}"));
        assert_eq!((old.window.since.as_str(), new.since()), ("week", "week"));

        let activity = ["--since", "today", "--type", "agent", "--limit", "5"];
        let old_argv: Vec<&str> = ["tend", "activity"]
            .iter()
            .chain(&activity)
            .copied()
            .collect();
        let new_argv: Vec<&str> = ["tend", "stats", "activity"]
            .iter()
            .chain(&activity)
            .copied()
            .collect();
        let crate::Cmd::Activity(old) = parse(&old_argv) else {
            panic!("`tend activity` must still parse");
        };
        let crate::Cmd::Stats(new) = parse(&new_argv) else {
            panic!("`tend stats activity` must parse");
        };
        let Some(crate::stats::StatsCmd::Activity(view_args)) = new.action() else {
            panic!("`tend stats activity` must select the activity view");
        };
        assert_eq!(format!("{:?}", old.args), format!("{view_args:?}"));
        assert_eq!((old.window.since.as_str(), new.since()), ("today", "today"));
    }

    /// Shared options read the same on either side of the view name; options
    /// that only the summary understands are refused before a view instead
    /// of being dropped silently.
    #[test]
    fn stats_options_are_order_independent_or_refused() {
        let before = parse(&[
            "tend", "stats", "--since", "week", "--theme", "mono", "report",
        ]);
        let after = parse(&[
            "tend", "stats", "report", "--since", "week", "--theme", "mono",
        ]);
        let (crate::Cmd::Stats(before), crate::Cmd::Stats(after)) = (before, after) else {
            panic!("both spellings select `tend stats`");
        };
        assert_eq!(format!("{before:?}"), format!("{after:?}"));
        assert_eq!(before.since(), "week");

        let placement = |argv: &[&str]| {
            let mut command = crate::Args::command();
            let matches = command.clone().try_get_matches_from(argv).expect(argv[2]);
            crate::stats::check_flag_placement(&mut command, &matches)
        };
        assert!(placement(&["tend", "stats", "--graph"]).is_ok());
        assert!(placement(&["tend", "stats", "--since", "week", "report"]).is_ok());
        assert!(placement(&["tend", "stats", "report", "--limit", "3"]).is_ok());
        for misplaced in [["--graph", ""], ["--limit", "3"]] {
            let argv: Vec<&str> = ["tend", "stats"]
                .into_iter()
                .chain(misplaced.into_iter().filter(|part| !part.is_empty()))
                .chain(["report"])
                .collect();
            let error = placement(&argv).expect_err("summary flag before a view");
            assert!(error.to_string().contains(misplaced[0]), "{error}");
        }
    }

    #[test]
    fn host_moved_under_fleet() {
        let host = ["label", "dev", "tier=worker", "--overwrite"];
        let old_argv: Vec<&str> = ["tend", "host"].iter().chain(&host).copied().collect();
        let new_argv: Vec<&str> = ["tend", "fleet", "host"]
            .iter()
            .chain(&host)
            .copied()
            .collect();
        let crate::Cmd::Host(old) = parse(&old_argv) else {
            panic!("`tend host` must still parse");
        };
        let crate::Cmd::Fleet(new) = parse(&new_argv) else {
            panic!("`tend fleet host` must parse");
        };
        let new = format!("{new:?}");
        assert!(new.contains("Host("), "{new}");
        assert!(new.contains(&format!("{old:?}")), "{new}");
    }

    #[test]
    fn about_is_cut_to_its_first_sentence() {
        assert_eq!(
            first_sentence("Jump to the agent — focus it. More"),
            "Jump to the agent"
        );
        assert_eq!(first_sentence("List peers. Then more."), "List peers");
        assert_eq!(first_sentence("Single line."), "Single line");
        assert_eq!(first_sentence("Ask it. The rest — more"), "Ask it");
        assert_eq!(
            first_sentence("Update tend: `git pull` → install"),
            "Update tend"
        );
        assert_eq!(
            first_sentence("Show prompts for the pane (default: `$TMUX_PANE`)."),
            "Show prompts for the pane (default: `$TMUX_PANE`)"
        );
        assert_eq!(
            first_sentence("Debug: print the active pane-host inventory."),
            "Debug: print the active pane-host inventory"
        );
        assert!(first_sentence(&"word ".repeat(40)).chars().count() <= SUMMARY_CHARS);
    }
}
