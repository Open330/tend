"""Exercise the real tendd waker with a provider stand-in and private tmux."""
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

# An executable named claude gives tmux real foreground-process evidence.
# Fixture commands drive provider hooks and launch the reviewer.
PROVIDER = r"""
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    const char *session = NULL;
    for (int i = 1; i + 1 < argc; i++) {
        if (strcmp(argv[i], "--session-id") == 0) session = argv[i + 1];
    }
    if (!session) return 2;

    FILE *hook = popen("\"$TEND_TEST_CLI\" hook claude --event session_start", "w");
    if (!hook) return 3;
    fprintf(hook, "{\"session_id\":\"%s\",\"cwd\":\"%s\"}\n",
            session, getenv("TEND_TEST_ROOT"));
    if (pclose(hook) != 0) return 4;

    puts("Claude Code\n❯ \n ? for shortcuts");
    fflush(stdout);
    char path[2048];
    snprintf(path, sizeof(path), "%s/received-%s", getenv("TEND_TEST_ROOT"), session);
    char line[8192];
    while (fgets(line, sizeof(line), stdin)) {
        if (strncmp(line, "! ", 2) == 0) {
            int status = system(line + 2);
            if (status != 0) fprintf(stderr, "fixture command failed: %d\n", status);
        } else {
            FILE *log = fopen(path, "a");
            if (!log) return 5;
            fputs(line, log);
            fclose(log);
            line[strcspn(line, "\r\n")] = '\0';
            hook = popen("\"$TEND_TEST_CLI\" hook claude --event user_prompt_submit", "w");
            if (!hook) return 6;
            fprintf(hook, "{\"session_id\":\"%s\",\"prompt\":\"%s\"}\n", session, line);
            if (pclose(hook) != 0) return 7;
        }
    }
    return 0;
}
"""


def until(description, check):
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(0.08)
    raise AssertionError(f"Timed out waiting for {description}")


class Fixture:
    def __init__(self, root, cli, daemon):
        self.root, self.cli, self.daemon_binary = root, cli, daemon
        self.server = ["tmux", "-L", f"c4c-{uuid.uuid4().hex[:12]}", "-f", "/dev/null"]
        self.env = {
            key: value for key, value in os.environ.items()
            if not key.startswith(("TMUX", "RMUX", "TEND_", "CODEX_", "CLAUDE_"))
        }
        for name in ("config", "data", "state", "cache"):
            self.env[f"XDG_{name.upper()}_HOME"] = str(root / name)
            (root / name).mkdir()
        for name in ("bin", "runtime", "tmux", "claude", "codex"):
            (root / name).mkdir()
        self.config = root / "tend.toml"
        self.daemon_socket = root / "daemon.sock"
        self.env.update({
            "XDG_RUNTIME_DIR": str(root / "runtime"),
            "SHELL": "/bin/sh",
            "TEND_HOST": "tmux",
            "TMUX_TMPDIR": str(root / "tmux"),
            "TEND_CONFIG": str(self.config),
            "TEND_SOCKET": str(self.daemon_socket),
            "TEND_TEST_CLI": str(cli),
            "TEND_TEST_ROOT": str(root),
            "CLAUDE_CONFIG_DIR": str(root / "claude"),
            "CODEX_HOME": str(root / "codex"),
            "PATH": f"{root / 'bin'}:{os.environ['PATH']}",
        })
        self.daemon = None
        self.client = None

    def run(self, args):
        return subprocess.run(
            args, env=self.env, cwd=self.root, text=True, capture_output=True,
            check=True, timeout=40,
        ).stdout

    def tmux(self, *args):
        return self.run([*self.server, *args])

    def tend(self, *args):
        return self.run([self.cli, *args])

    def setup(self):
        source = self.root / "claude.c"
        source.write_text(PROVIDER)
        self.run(["cc", source, "-o", self.root / "bin/claude"])
        self.tmux("new-session", "-d", "-s", "seed", "/bin/sh")
        socket = self.tmux("display-message", "-p", "#{socket_path}").strip()
        assert Path(socket).resolve().is_relative_to(self.root.resolve())
        self.env["TEND_TMUX_SOCKET"] = socket
        self.tmux("set-environment", "-g", "TEND_TMUX_SOCKET", socket)
        self.tmux("set-option", "-g", "default-shell", "/bin/sh")
        self.seed = self.tmux("display-message", "-p", "-t", "seed:", "#{pane_id}").strip()
        self.start_daemon("idle_only")

    def start_daemon(self, wake):
        self.stop_daemon()
        self.config.write_text(
            '[screen_detect]\nenabled=false\n[reconciler]\nenabled=false\n'
            '[collaboration]\nenabled=true\nwake_payload="full"\n'
            f'wake="{wake}"\n'
        )
        with (self.root / "daemon.log").open("a") as log:
            self.daemon = subprocess.Popen(
                [self.daemon_binary], env=self.env, cwd=self.root, stdout=log, stderr=log,
            )
        until("the private daemon socket", self.daemon_socket.is_socket)

    def stop_daemon(self):
        if self.daemon is not None:
            self.daemon.terminate()
            self.daemon.wait(timeout=10)
            self.daemon = None

    def attach_client(self):
        self.client = subprocess.Popen(
            [*self.server, "-C", "attach-session", "-t", "seed"], env=self.env,
            cwd=self.root, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
        )
        until("the private client attaching", lambda: self.tmux("list-clients").strip())

    def detach_client(self):
        if self.client is not None:
            self.client.terminate()
            self.client.wait(timeout=10)
            self.client = None

    def close(self):
        self.detach_client()
        self.stop_daemon()
        subprocess.run([*self.server, "kill-server"], env=self.env, capture_output=True, timeout=10)

    def command_in(self, pane, command):
        self.tmux("send-keys", "-t", pane, "-l", f"! {command}")
        self.tmux("send-keys", "-t", pane, "Enter")

    def json_in(self, pane, args):
        output = self.root / f"command-{uuid.uuid4().hex}.json"
        self.command_in(pane, f"{shlex.join([str(self.cli), *args])} > {shlex.quote(str(output))}")
        def result():
            try:
                return json.loads(output.read_text())
            except (FileNotFoundError, json.JSONDecodeError):
                return None
        return until(f"{args[0]} to respond", result)

    def launch(self, creator=None):
        args = [
            "agent", "start", "--host", "tmux", "--agent", "claude", "--placement",
            "pane", "--target", self.seed, "--cwd", str(self.root), "--json",
        ]
        result = json.loads(self.tend(*args)) if creator is None else self.json_in(creator, args)
        launch_id = result["launch_id"]
        record = json.loads((self.root / "data/tend/spawns" / f"{launch_id}.json").read_text())
        return result["pane"], launch_id, record["expected_session"]

    def review(self, sender, target):
        return self.json_in(sender, ["peer", target, "--intent", "review", "Private fixture review body"])

    def hook(self, pane, session, event):
        payload = shlex.quote(json.dumps({"session_id": session, "prompt": "Working on a task"}))
        cli = shlex.quote(str(self.cli))
        self.command_in(pane, f"printf %s {payload} | {cli} hook claude --event {event}")

    def state(self, session, expected):
        def matches():
            rows = json.loads(self.tend("agents", "--json"))
            return any(
                row["agent_session_id"] == session and row["state"] == expected for row in rows
            )
        until(f"{session} to be {expected}", matches)

    def turn(self, count):
        until(f"{count} local cards", lambda: self.tend("status").splitlines()[0] == f"Your turn ({count})")

    def accept(self, pane, request_id):
        self.json_in(pane, ["msg", "accept", request_id, "--json"])

    def received(self, session):
        path = self.root / f"received-{session}"
        return path.read_text().splitlines() if path.exists() else []


def verify(fixture):
    sender, _, sender_session = fixture.launch()
    human, _, human_session = fixture.launch()
    reviewer, launch_id, reviewer_session = fixture.launch(creator=sender)

    held = fixture.review(sender, human)
    assert held["delivery_state"] == "held" and held["route"] == "your_turn", held
    fixture.turn(1)
    assert fixture.received(human_session) == []
    fixture.accept(human, held["request_id"])
    fixture.turn(0)

    fixture.hook(reviewer, reviewer_session, "user_prompt_submit")
    fixture.state(reviewer_session, "working")
    queued = fixture.review(sender, reviewer)
    assert queued["route"] == "review_notice", queued
    fixture.turn(0)
    assert fixture.received(reviewer_session) == []
    fixture.hook(reviewer, reviewer_session, "stop")
    expected = [f"1 review queued: tend msg accept {queued['request_id']}"]
    until("the one-line review wake", lambda: fixture.received(reviewer_session) == expected)
    # The stand-in emits a prompt hook after receiving the notice.
    fixture.state(reviewer_session, "working")

    stale = fixture.review(sender, reviewer)
    assert stale["route"] == "review_notice", stale
    fixture.tmux("set-option", "-pu", "-t", reviewer, "@tend_launch_id")
    fixture.hook(reviewer, reviewer_session, "stop")
    fixture.turn(1)
    assert fixture.received(reviewer_session) == expected
    fixture.accept(reviewer, stale["request_id"])
    fixture.turn(0)
    fixture.tmux("set-option", "-p", "-t", reviewer, "@tend_launch_id", launch_id)

    fixture.attach_client()
    attached = fixture.review(sender, reviewer)
    assert attached["delivery_state"] == "held", attached
    fixture.turn(1)
    assert fixture.received(reviewer_session) == expected
    fixture.accept(reviewer, attached["request_id"])
    fixture.turn(0)
    fixture.detach_client()

    fixture.start_daemon("never")
    fixture.hook(sender, sender_session, "session_start")
    fixture.hook(reviewer, reviewer_session, "session_start")
    fixture.state(reviewer_session, "idle")
    disabled = fixture.review(sender, reviewer)
    assert disabled["delivery_state"] == "held", disabled
    fixture.turn(1)
    assert fixture.received(reviewer_session) == expected


def main():
    if shutil.which("tmux") is None:
        print("Skipping protected-review fixture: tmux is unavailable")
        return
    cli, daemon = map(Path, sys.argv[1:])
    assert daemon.is_file(), "build tendd next to tend before running the protected-review fixture"
    # A short directory also fits macOS's Unix socket path limit.
    with tempfile.TemporaryDirectory(prefix="tend-c4c-", dir="/tmp") as directory:
        fixture = Fixture(Path(directory), cli, daemon)
        try:
            fixture.setup()
            verify(fixture)
        except Exception:
            for log in sorted(fixture.root.glob("*.log")):
                print(log.read_text()[-5000:], file=sys.stderr)
            if fixture.daemon is not None:
                for pane in fixture.tmux("list-panes", "-a", "-F", "#{pane_id}").splitlines():
                    print(fixture.tmux("capture-pane", "-p", "-t", pane), file=sys.stderr)
            raise
        finally:
            fixture.close()


if __name__ == "__main__":
    main()
