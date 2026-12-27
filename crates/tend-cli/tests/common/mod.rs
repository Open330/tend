//! An environment for tests that launch a stand-in agent, in which the real
//! ones cannot be found.
//!
//! Naming a few variables is not enough: without `TEND_CONFIG` the CLI and
//! tendd read the operator's config (whose `account = "auto"` launches the
//! installed agent through `aas`), and an inherited `CLAUDE_CONFIG_DIR` or
//! `HOME` hands over a signed-in account. So nothing is inherited here but
//! the locale and the temp directory.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Every command a launch could run as an agent or an account router. Each
/// gets a stand-in that refuses, ahead of the system directories.
const LAUNCHABLE: &[&str] = &[
    "claude", "codex", "agy", "opencode", "gemini", "aas", "cmux", "rmux",
];

pub struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// Lay out a private home under `root`, with a refusing stand-in for
    /// every agent.
    pub fn new(root: &Path) -> Self {
        let sandbox = Self {
            root: root.to_path_buf(),
        };
        for dir in ["home", "config-home", "data-home", "state-home", "cache"] {
            std::fs::create_dir_all(root.join(dir)).expect("create a sandbox directory");
        }
        std::fs::create_dir_all(sandbox.bin()).expect("create the stand-in directory");
        std::fs::write(sandbox.config(), "").expect("write an empty config");
        for name in LAUNCHABLE {
            sandbox.agent(
                name,
                "#!/bin/sh\necho 'a test tried to run an installed agent' >&2\nexit 97\n",
            );
        }
        if tend::tmux::tmux_installed() {
            let _ =
                std::os::unix::fs::symlink(tend::tmux::tmux_binary(), sandbox.bin().join("tmux"));
        }
        sandbox
    }

    fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }

    fn config(&self) -> PathBuf {
        self.root.join("sandbox.toml")
    }

    /// Put `script` in place of the agent `name`.
    pub fn agent(&self, name: &str, script: &str) {
        tend::test_support::write_executable(&self.bin().join(name), script, 0o755);
    }

    /// The stand-ins, then the system's own tools; never the directories
    /// agents are installed in.
    pub fn path(&self) -> String {
        format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.bin().display())
    }

    /// Start `command` from nothing, inside this sandbox. Call it before any
    /// other `env`, which it would clear.
    pub fn apply(&self, command: &mut Command) {
        command.env_clear();
        for key in ["LANG", "LC_ALL", "LC_CTYPE", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .env("HOME", self.root.join("home"))
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm-256color")
            .env("PATH", self.path())
            .env("TEND_CONFIG", self.config())
            .env("TEND_SOCKET", self.root.join("tendd.sock"))
            .env("XDG_CONFIG_HOME", self.root.join("config-home"))
            .env("XDG_DATA_HOME", self.root.join("data-home"))
            .env("XDG_STATE_HOME", self.root.join("state-home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"));
    }

    /// Assert, launching no agent, that a process started through
    /// [`Self::apply`] finds only stand-ins and holds nothing of the
    /// operator's. Every launching test calls this before its first launch.
    pub fn assert_isolated(&self) {
        let mut env = Command::new("/usr/bin/env");
        self.apply(&mut env);
        let env = env.output().expect("run env");
        for line in String::from_utf8_lossy(&env.stdout).lines() {
            let (key, value) = line.split_once('=').unwrap_or((line, ""));
            assert!(
                matches!(key, "LANG" | "LC_ALL" | "LC_CTYPE" | "TMPDIR")
                    || matches!(key, "SHELL" | "TERM" | "PATH")
                    || Path::new(value).starts_with(&self.root),
                "{key} reaches outside the sandbox"
            );
        }
        for name in LAUNCHABLE {
            let mut find = Command::new("/bin/sh");
            self.apply(&mut find);
            let found = find
                .args(["-c", &format!("command -v {name}")])
                .output()
                .expect("look up an agent");
            assert_eq!(
                Path::new(String::from_utf8_lossy(&found.stdout).trim()),
                self.bin().join(name),
                "{name} resolves outside the sandbox"
            );
        }
        let config = tend::Config::load_or_default(Some(&self.config())).expect("sandbox config");
        for program in tend::agent_control::AGENT_PROGRAMS {
            assert!(
                config.account_route(program).is_none(),
                "{program} would be routed to an account"
            );
        }
    }
}
