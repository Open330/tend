#!/usr/bin/env python3
"""Finish an accepted task through two scratch daemons and the real stdio relay."""
import datetime
import json
import os
from pathlib import Path
import shlex
import socket
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import uuid

TEND, TENDD = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
IDENTITY = {"workspace_id": "app", "work_id": "TASK-FLEET"}
KEY = "scratch-operator-token-" + uuid.uuid4().hex


def wait_for(predicate, description, seconds=20):
    limit = time.monotonic() + seconds
    while time.monotonic() < limit:
        try:
            if value := predicate():
                return value
        except (OSError, ValueError):
            pass
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {description}")


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def executable(path, text):
    path.write_text(text)
    path.chmod(0o700)


class Host:
    def __init__(self, root):
        root.mkdir()
        self.root = root
        self.sock = root / "d.sock"
        self.bin = root / "bin"
        self.bin.mkdir()
        self.config = root / "config.toml"
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(("TEND_", "TMUX", "RMUX", "GIT_", "CLAUDE_", "CODEX_", "COPILOT_", "AAS_"))}
        for key, name in (("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"),
                          ("XDG_RUNTIME_DIR", "runtime"), ("XDG_STATE_HOME", "state"),
                          ("XDG_CACHE_HOME", "cache"), ("TMUX_TMPDIR", "tmux")):
            folder = root / name
            folder.mkdir(mode=0o700)
            self.env[key] = str(folder)
        self.env.update(PATH=str(self.bin) + os.pathsep + self.env["PATH"],
                        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
                        TEND_SOCKET=str(self.sock), TEND_CLI=str(TEND),
                        TEND_HOST="tmux", TEND_HOSTS="tmux", TEND_CONFIG=str(self.config),
                        TEND_TMUX_SOCKET=str(root / f"tmux/tmux-{os.getuid()}/finish"))
        self.mux = ["tmux", "-L", "finish", "-f", "/dev/null"]
        self.process = None

    def start(self, config, *args):
        self.config.write_text(config)
        subprocess.run(self.mux + ["new-session", "-d", "-s", "fixture", "sleep 300"],
                       env=self.env, check=True, timeout=10)
        with (self.root / "daemon.log").open("w") as log:
            self.process = subprocess.Popen([TENDD, "--socket", self.sock, *args],
                                            env=self.env, stdout=log, stderr=log)
        self.protocol = wait_for(lambda: self.ipc("hello", protocol=6).get("protocol"), "tendd")

    def ipc(self, kind, protocol=None, **body):
        message = dict(body, protocol=protocol or self.protocol, kind=kind)
        with socket.socket(socket.AF_UNIX) as stream:
            stream.settimeout(10)
            stream.connect(str(self.sock))
            stream.sendall(json.dumps(message).encode() + b"\n")
            answer = json.loads(stream.makefile().readline())
        assert answer["ok"], answer
        return answer

    def finish(self, host, action, token=None):
        return self.ipc("task_finish", host=host, request={
            "identity": IDENTITY, "action": action, "token": token,
        })["task_finish"]

    def close(self):
        if self.process:
            stop(self.process)
        subprocess.run(self.mux + ["kill-server"], env=self.env, capture_output=True, timeout=10)


def git(host, repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], env=host.env, text=True, timeout=10).strip()


def seed(host):
    repo, tree, remote = (host.root / name for name in ("repo", "tree", "remote.git"))
    git(host, host.root, "init", "-q", "--bare", str(remote))
    git(host, host.root, "init", "-q", "-b", "main", str(repo))
    commit = ("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-q", "--allow-empty", "-m")
    git(host, repo, *commit, "Base")
    base = git(host, repo, "rev-parse", "HEAD")
    git(host, repo, "remote", "add", "origin", "https://github.com/fixture/app.git")
    git(host, repo, "remote", "set-url", "--push", "origin", str(remote))
    git(host, repo, "worktree", "add", "-q", "-b", "task/fleet", str(tree))
    git(host, tree, *commit, "Fix")
    head = git(host, tree, "rev-parse", "HEAD")
    # Fixture provenance is local to B, using the same marker and record that
    # tend new writes when Git creates the worktree.
    mark = uuid.uuid4().hex
    Path(git(host, tree, "rev-parse", "--absolute-git-dir"), "tend-receipt").write_text(mark)
    receipts = host.root / "data/tend/worktrees"
    receipts.mkdir(parents=True, exist_ok=True)
    (receipts / f"{mark}.json").write_text(json.dumps({
        "id": mark, "repo": str(repo), "path": str(tree), "branch": "task/fleet",
        "base": "main", "start_head": base, "state": "created",
        "common_dir": str(repo / ".git"),
        "origin": {"kind": "work", "workspace": "app", "work": IDENTITY["work_id"]},
        "created_at": datetime.datetime.now(datetime.UTC).isoformat(),
    }))
    host.ipc("work_edit", identity=IDENTITY, edit={"title": "Fix", "stage": "review",
             "checkout": {"mode": "worktree", "selected": str(repo), "source": str(repo),
                          "path": str(tree), "branch": "task/fleet", "base": "main", "base_commit": base}})
    review = host.ipc("review_create", review={
        "target": {"kind": "work", "workspace": "app", "work": IDENTITY["work_id"]},
        "summary": "Fixed", "requested_by": {"kind": "agent"},
    })["review_item"]
    return tree, remote, head, review["id"]


def test(root):
    a, b = Host(root / "a"), Host(root / "b")
    github_calls = b.root / "github-calls"
    executable(b.bin / "gh", f"""#!/bin/sh
case "$1 $2" in
  'pr create') echo created >> {shlex.quote(str(github_calls))}
               echo https://github.com/fixture/app/pull/1 ;;
esac
""")
    # Replace only the SSH transport. Both tendd processes and B's CLI relay
    # are real, and the relay sees only B's socket and scratch profile.
    executable(a.bin / "ssh", "#!/bin/sh\nunset TEND_CONFIG TEND_SOCKET\nexec env "
               + " ".join(shlex.quote(f"{k}={v}") for k, v in b.env.items()
                          if k.startswith(("TEND_", "XDG_", "TMUX_", "GIT_")) or k == "PATH")
               + f" {shlex.quote(str(TEND))} relay --stdio\n")
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    try:
        b.start("[reconciler]\ninterval_secs = 1\n", "--no-dashboard")
        tree, remote, head, review = seed(b)
        a.start(f'''[fleet]
enabled = true
[fleet.hosts.owner]
ssh = "fixture"
mode = "control"
[dashboard]
enabled = true
bind = "127.0.0.1:{port}"
auth = "token"
token = "{KEY}"
''')

        def online():
            hosts = a.ipc("fleet_snapshot")["fleet"]["hosts"]
            return any(row["alias"] == "owner" and row["state"] == "online" for row in hosts)

        wait_for(online, "B's relay")
        # Mac opens remote Accept in its operator-authenticated Dashboard.
        accept = Request(f"http://127.0.0.1:{port}/api/decisions/reviews/{review}",
                         data=json.dumps({"host": "owner", "disposition": "accepted"}).encode(),
                         headers={"Authorization": f"Bearer {KEY}", "Content-Type": "application/json"})
        try:
            with urlopen(accept, timeout=10) as response:
                assert json.load(response)["review"]["work_close"]["state"] == "done"
        except HTTPError as error:
            raise AssertionError(error.read().decode()) from error
        # The native row's IPC, with no checkout or Work on A.
        assert a.finish("owner", "status")["accepted"]
        preview = a.finish("owner", "pr_preview")
        assert preview["enabled"] and preview["host"] == "owner", preview
        assert (preview["branch"], preview["remote"], preview["remote_url"]) == ("task/fleet", "origin", str(remote))
        wrong = a.finish(None, "pr", preview["token"])
        assert wrong["receipt"]["state"] == "refused", wrong
        stale = a.finish("owner", "pr", preview["token"] + "0")
        assert stale["receipt"]["state"] == "refused", stale
        assert not github_calls.exists()

        a.ipc("fleet_command", host="owner", operation={"kind": "disconnect"})
        wait_for(lambda: not online(), "B offline")
        pending = a.finish("owner", "pr", preview["token"])
        assert pending["receipt"]["state"] == "pending", pending
        assert git(b, remote, "for-each-ref", "refs/heads/task/fleet") == ""
        assert not github_calls.exists()
        a.ipc("fleet_command", host="owner", operation={"kind": "connect"})
        wait_for(online, "B reconnected")
        created = a.finish("owner", "pr", preview["token"])
        assert created["receipt"]["state"] == "done" and created["receipt"]["host"] == "owner", created
        assert git(b, remote, "rev-parse", "refs/heads/task/fleet") == head
        assert github_calls.read_text().splitlines() == ["created"]

        cleanup = a.finish("owner", "cleanup_preview")
        assert cleanup["worktree"]["remove"], cleanup
        agent = subprocess.Popen(["sleep", "60"], cwd=tree, env=b.env)
        try:
            b.ipc("register", name="live worker", pid=agent.pid, cwd=str(tree))
            refused = a.finish("owner", "cleanup", cleanup["token"])
            assert refused["receipt"]["state"] == "refused", refused
            assert tree.is_dir()
            blocked = a.finish("owner", "cleanup_preview")
            assert "live agent" in blocked["reason"], blocked
        finally:
            stop(agent)
        def cleanup_ready():
            reply = a.finish("owner", "cleanup_preview")
            return reply if reply.get("worktree", {}).get("remove") and not reply.get("reason") else None

        cleanup = wait_for(cleanup_ready, "the agent to exit")
        assert cleanup["worktree"]["remove"], cleanup
        cleaned = a.finish("owner", "cleanup", cleanup["token"])
        assert cleaned["receipt"]["state"] == "done" and cleaned["receipt"]["host"] == "owner", cleaned
        assert cleaned["removed_worktree"] == str(tree) and not tree.exists(), cleaned
        print("Remote Accept, PR, and Clean up passed. Wrong-host, stale, offline and live-agent cases passed.")
    except Exception:
        for host in (a, b):
            log = host.root / "daemon.log"
            if log.exists():
                print(log.read_text()[-8000:], file=sys.stderr)
        raise
    finally:
        a.close()
        b.close()


with tempfile.TemporaryDirectory(prefix="tf-") as fixture:
    test(Path(fixture).resolve())
