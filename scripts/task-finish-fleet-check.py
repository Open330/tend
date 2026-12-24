#!/usr/bin/env python3
"""Recover a start and finish a task through two scratch daemons and the real relay."""
import datetime
import json
from pathlib import Path
import shlex
import socket
import subprocess
import sys
import tempfile
import threading
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import uuid

from fleet_fixture import Host, executable, stop, wait_for, wait_listening

def relay_dropping_one_reply(tend, dropped):
    with subprocess.Popen([tend, "relay", "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as relay:
        dropped_ids = set()

        def forward_requests():
            for line in sys.stdin.buffer:
                frame = json.loads(line)
                if frame["kind"] == "start_recovery" and not dropped.exists():
                    dropped_ids.add(frame["request_id"])
                relay.stdin.write(line)
                relay.stdin.flush()
            relay.stdin.close()

        threading.Thread(target=forward_requests, daemon=True).start()
        for line in relay.stdout:
            frame = json.loads(line)
            if frame.get("request_id") in dropped_ids:
                dropped_ids.discard(frame["request_id"])
                dropped.touch()
                continue
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()


if sys.argv[1] == "--relay":
    relay_dropping_one_reply(sys.argv[2], Path(sys.argv[3]))
    sys.exit(0)


TEND, TENDD = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
IDENTITY = {"workspace_id": "app", "work_id": "TASK-FLEET"}
KEY = "scratch-operator-token-" + uuid.uuid4().hex


def git(host, repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], env=host.env, text=True, timeout=10).strip()


def seed(host):
    repo, tree, remote = (host.root / name for name in ("repo", "tree", "remote.git"))
    git(host, host.root, "init", "-q", "--bare", str(remote))
    git(host, host.root, "init", "-q", "-b", "main", str(repo))
    git(host, repo, "config", "user.name", "Fixture")
    git(host, repo, "config", "user.email", "fixture@example.invalid")
    (repo / "result.txt").write_text(
        "owner line\ntask line\nkeep 1\nkeep 2\nkeep 3\nkeep 4\nupstream line\n")
    git(host, repo, "add", "result.txt")
    git(host, repo, "commit", "-qm", "Base")
    base = git(host, repo, "rev-parse", "HEAD")
    git(host, repo, "remote", "add", "origin", "https://github.com/fixture/app.git")
    git(host, repo, "remote", "set-url", "--push", "origin", str(remote))
    git(host, repo, "worktree", "add", "-q", "-b", "task/fleet", str(tree))
    path = tree / "result.txt"
    path.write_text(path.read_text().replace("owner line", "private at start"))
    git(host, tree, "add", "result.txt")
    start_tree = git(host, tree, "write-tree")
    start = git(host, tree, "commit-tree", start_tree, "-p", base, "-m", "Task snapshot")
    git(host, tree, "reset", "-q", "HEAD", "--", "result.txt")
    path.write_text(path.read_text().replace("task line", "filed on the owner"))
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
                          "path": str(tree), "branch": "task/fleet", "base": "main", "base_commit": base, "start_snapshot": start}})
    review = host.ipc("review_create", review={
        "target": {"kind": "work", "workspace": "app", "work": IDENTITY["work_id"]},
        "summary": "Fixed", "requested_by": {"kind": "agent"},
    })["review_item"]
    return repo, tree, remote, review["id"]


def idle_task_pane(host, tree):
    window, pane = host.tmux("new-window", "-d", "-P", "-F", "#{window_id} #{pane_id}",
                             "-t", "fixture:", "-c", str(tree), "sleep 300").split()
    host.tmux("set-option", "-t", "fixture", "@tend_workspace_id", IDENTITY["workspace_id"])
    for option, value in (("work_id", IDENTITY["work_id"]), ("managed_work", "1"),
                          ("work_cwd", str(tree))):
        host.tmux("set-option", "-w", "-t", window, f"@tend_{option}", value)
    for option, value in (("managed_agent", "1"), ("agent", "claude"),
                          ("agent_workspace_id", IDENTITY["workspace_id"]),
                          ("agent_work_id", IDENTITY["work_id"])):
        host.tmux("set-option", "-p", "-t", pane, f"@tend_{option}", value)
    agent = {"kind": "claude_code", "agent_session_id": "fixture-idle",
             "pane": pane, "tmux_socket": host.env["TEND_TMUX_SOCKET"], "cwd": str(tree)}
    for event in ("started", "turn_stopped"):
        host.ipc("ingest", event={"id": agent, "type": event, "idle_confirmed": True,
                                  "at": datetime.datetime.now(datetime.UTC).isoformat()})
    return pane


def post(port, path, body, token=KEY, expected=200, *, lose_reply=False):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = Request(f"http://127.0.0.1:{port}{path}", data=json.dumps(body).encode(), headers=headers)
    try:
        with urlopen(request, timeout=45) as response:
            assert response.status == expected, response.status
            return None if lose_reply else json.load(response)
    except HTTPError as error:
        result = json.load(error)
        assert error.code == expected, result
        return result


def pair(port, scope):
    asked = post(port, "/auth/devices/request", {
        "name": "fixture phone", "platform": "ios", "scope": scope,
    }, None, 201)
    post(port, "/api/devices/approve", {"user_code": asked["user_code"], "scope": scope})
    return post(port, "/auth/devices/token", {"device_code": asked["device_code"]}, None, 201)["token"]


def review_receipt(port, review, key, token=KEY):
    return post(port, "/api/decisions/submissions", {
        "kind": "review", "id": review, "host": "owner", "submission": key, "generation": 1,
    }, token)["receipt"]


def recover_start(a, b, port, dropped, decide, operate):
    launched = b.root / "launched"
    executable(b.bin / "claude", f"""#!/bin/sh
if [ "$1" = --version ]; then
    echo '2.0.0 (Claude Code stand-in)'
    exit 0
fi
echo launched >> {shlex.quote(str(launched))}
printf '❯ \n  ? for shortcuts\n'
exec sleep 300
""")
    assert not launched.exists()

    def failed(work):
        selected = b.root / work.lower()
        selected.mkdir()
        identity = {"workspace_id": "app", "work_id": work}
        request = {"prompt": "Do the task", "selected": str(selected), "agent": "claude", "work_id": work}
        b.ipc("work_edit", identity=identity, edit={
            "title": "Do the task", "prompt": request["prompt"], "stage": "in_progress",
            "checkout": {"mode": "checkout", "selected": str(selected), "path": str(selected)},
        })
        b.ipc("start_failed", report={
            "identity": identity, "message": "fixture start failed", "request": request,
        })
        queue = b.ipc("decision_queue", origin={"console": True, "pane": ""})["decision_queue"]
        item = next(item for item in queue["items"] if item.get("work_id") == work)
        return identity, item["request_id"], item["generation"]

    _, request_id, generation = failed("TASK-RETRY")
    key = str(uuid.uuid4())
    path = f"/api/decisions/requests/{request_id}"
    body = {"answer": "Retry", "host": "owner", "submission": key, "generation": generation}
    refused = post(port, path, body, decide, 403)
    assert "operate" in refused["error"].lower(), refused
    assert not launched.exists()

    # The local general Fleet IPC cannot be used as an operate relay.
    hosts = a.ipc("fleet_snapshot")["fleet"]["hosts"]
    node = next(host["node_id"] for host in hosts if host["alias"] == "owner")
    recovery = {
        "id": request_id, "generation": generation, "attempt": 1, "choice": "retry",
        "submission": {"key": key, "actor": "fixture"},
    }
    a.ipc("fleet_command", host="owner", expected=False,
          operation={"kind": "start_recovery", "target": node, "recovery": recovery})
    b.ipc("start_recovery", target=node, expected=False, recovery=dict(recovery, attempt=2))
    assert not launched.exists()

    # B records the answer but the fixture loses its relay reply. A reads
    # B's original card before acknowledging the Retry to the device.
    receipt = post(port, path, body, operate)["receipt"]
    assert dropped.exists() and receipt == {"state": "recorded", "submission": key, "host": "owner"}, receipt
    wait_for(launched.exists, "the recovered agent", seconds=45)
    checked = post(port, "/api/decisions/submissions", {
        "kind": "request", "id": request_id, "host": "owner", "submission": key, "generation": generation,
    }, operate)["receipt"]
    assert checked == receipt, checked
    assert post(port, path, body, operate)["receipt"] == receipt
    post(port, path, dict(body, answer="Discard"), operate, 422)
    assert launched.read_text().splitlines() == ["launched"]

    identity, request_id, generation = failed("TASK-DISCARD")
    key = str(uuid.uuid4())
    receipt = post(port, f"/api/decisions/requests/{request_id}", {
        "host": "owner", "answer": "Discard", "submission": key, "generation": generation,
    }, operate)["receipt"]
    assert receipt == {"state": "recorded", "submission": key, "host": "owner"}, receipt
    wait_for(lambda: b.ipc("work_record_show", identity=identity)["work_record"]["metadata"]["stage"] == "done",
             "Discard on B")
    assert launched.read_text().splitlines() == ["launched"]


class FinishHost(Host):
    def finish(self, host, action, token=None):
        return self.ipc("task_finish", host=host, request={
            "identity": IDENTITY, "action": action, "token": token,
        })["task_finish"]


def test(root):
    a, b = FinishHost(root / "a", TEND, TENDD), FinishHost(root / "b", TEND, TENDD)
    dropped = a.root / "dropped-start-reply"
    github_calls = b.root / "github-calls"
    github_failure = b.root / "github-failure"
    executable(b.bin / "gh", f"""#!/bin/sh
case "$1 $2" in
  'pr create') if [ -f {shlex.quote(str(github_failure))} ]; then
                 echo 'Fixture PR creation failed' >&2
                 exit 1
               fi
               echo created >> {shlex.quote(str(github_calls))}
               echo https://github.com/fixture/app/pull/1 ;;
esac
""")
    # Replace only the SSH transport. Both tendd processes and B's CLI relay
    # are real, and the relay sees only B's socket and scratch profile.
    executable(a.bin / "ssh", "#!/bin/sh\nunset TEND_CONFIG TEND_SOCKET\nexec env "
               + " ".join(shlex.quote(f"{k}={v}") for k, v in b.env.items()
                          if k.startswith(("TEND_", "XDG_", "TMUX_", "GIT_")) or k in ("PATH", "HOME", "SHELL"))
               + " " + shlex.join([sys.executable, str(Path(__file__).resolve()), "--relay", str(TEND), str(dropped)]) + "\n")
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    try:
        b.start("[reconciler]\ninterval_secs = 1\n[collaboration]\nenabled = true\n", "--no-dashboard")
        repo, tree, remote, review = seed(b)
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
        wait_listening(port, a.process)
        decide = pair(port, "decide")
        recover_start(a, b, port, dropped, decide, pair(port, "operate"))
        path = f"/api/decisions/reviews/{review}"
        filed = (tree / "result.txt").read_text()
        (tree / "result.txt").write_text("working tree moved on\n")
        evidence = a.ipc("review_evidence_diff", host="owner", review_id=review)["review_evidence_diff"]
        assert evidence["host"] == "owner" and "+filed on the owner" in evidence["diff"], evidence
        assert "working tree moved on" not in evidence["diff"], evidence
        assert "private at start" not in evidence["diff"] and evidence["private_paths_omitted"] == 0, evidence
        (tree / "result.txt").write_text(filed)
        key = str(uuid.uuid4())
        accept = {"host": "owner", "disposition": "accepted", "submission": key, "generation": 1}
        # The submitting client never receives the Accept response body.
        post(port, path, accept, lose_reply=True)
        binding = b.ipc("review_get", id=review)["review_item"]["disposition"]["accepted_patch"]
        assert binding["digest"] == evidence["patch_digest"] and binding["generation"] == 1, binding
        queue = b.ipc("decision_queue", origin={"console": True, "pane": ""})["decision_queue"]
        assert all(item.get("id") != review for item in queue["items"]), queue
        receipt = review_receipt(port, review, key)
        assert receipt == {"state": "recorded", "submission": key}, receipt
        assert post(port, path, accept)["receipt"] == receipt
        assert review_receipt(port, review, str(uuid.uuid4()))["state"] == "recorded_earlier"
        assert review_receipt(port, review, key, decide)["state"] == "answered_elsewhere"
        assert post(port, "/api/decisions/submissions", {
            "kind": "review", "id": review, "host": "owner", "submission": key, "generation": 2,
        })["receipt"]["state"] == "changed"
        # The native row's IPC, with no checkout or Work on A.
        assert a.finish("owner", "status")["accepted"]
        uncommitted = a.finish("owner", "pr_preview")
        assert not uncommitted["enabled"] and uncommitted["commit"]["files"] == [
            {"path": "result.txt", "change": "modified"}], uncommitted
        committed = a.finish("owner", "commit", uncommitted["commit"]["token"])
        assert committed["receipt"]["state"] == "done", committed
        assert (tree / "result.txt").read_text() == filed
        assert "private at start" not in git(b, tree, "show", "HEAD:result.txt")
        assert git(b, tree, "diff", "--cached", "--name-only") == ""

        git(b, tree, "restore", "result.txt")
        path = repo / "result.txt"
        path.write_text(path.read_text().replace("upstream line", "rebased upstream"))
        git(b, repo, "commit", "-qam", "Upstream edit to the same file")
        git(b, tree, "rebase", "main")
        head = git(b, tree, "rev-parse", "HEAD")
        assert "rebased upstream" in git(b, tree, "show", "HEAD:result.txt")
        result = tree / "result.txt"
        result.write_text(result.read_text().replace("owner line", "private at start"))
        git(b, tree, "commit", "-qam", "Include an unreviewed hunk")
        refused = a.finish("owner", "pr_preview")
        assert not refused["enabled"] and "differ from the accepted task patch" in refused["reason"], refused
        git(b, tree, "reset", "--hard", head)
        preview = a.finish("owner", "pr_preview")
        assert preview["enabled"] and preview["host"] == "owner", preview
        assert (preview["branch"], preview["remote"], preview["remote_url"]) == ("task/fleet", "origin", str(remote))
        wrong = a.finish(None, "pr", preview["token"])
        assert wrong["receipt"]["state"] == "refused", wrong
        other_node = next(row["node_id"] for row in a.ipc("fleet_snapshot")["fleet"]["hosts"] if row["local"])
        wrong_target = b.ipc("task_finish", target=other_node, request={
            "identity": IDENTITY, "action": "pr", "token": preview["token"],
        })["task_finish"]
        assert wrong_target["receipt"]["state"] == "refused" and "owning host" in wrong_target["error"], wrong_target
        stale = a.finish("owner", "pr", preview["token"] + "0")
        assert stale["receipt"]["state"] == "refused", stale
        assert not github_calls.exists()

        a.ipc("fleet_command", host="owner", operation={"kind": "disconnect"})
        wait_for(lambda: not online(), "B offline")
        assert review_receipt(port, review, key)["state"] == "unknown"
        pending = a.finish("owner", "pr", preview["token"])
        assert pending["receipt"]["state"] == "pending", pending
        assert git(b, remote, "for-each-ref", "refs/heads/task/fleet") == ""
        assert not github_calls.exists()
        a.ipc("fleet_command", host="owner", operation={"kind": "connect"})
        wait_for(online, "B reconnected")
        github_failure.touch()
        partial = a.finish("owner", "pr", preview["token"])
        assert partial["receipt"]["state"] == "partial" and "Pushed task/fleet" in partial["error"], partial
        assert git(b, remote, "rev-parse", "refs/heads/task/fleet") == head
        assert not github_calls.exists()
        github_failure.unlink()
        preview = a.finish("owner", "pr_preview")
        created = a.finish("owner", "pr", preview["token"])
        assert created["receipt"]["state"] == "done" and created["receipt"]["host"] == "owner", created
        assert git(b, remote, "rev-parse", "refs/heads/task/fleet") == head
        assert github_calls.read_text().splitlines() == ["created"]

        pane = idle_task_pane(b, tree)
        cleanup = a.finish("owner", "cleanup_preview")
        assert cleanup["worktree"]["remove"] and [owned["pane"] for owned in cleanup["close"]] == [pane], cleanup
        agent = subprocess.Popen(["sleep", "60"], cwd=tree, env=b.env)
        try:
            b.ipc("register", name="live worker", pid=agent.pid, cwd=str(tree))
            refused = a.finish("owner", "cleanup", cleanup["token"])
            assert refused["receipt"]["state"] == "refused", refused
            assert tree.is_dir() and pane in b.tmux("list-panes", "-a", "-F", "#{pane_id}").splitlines()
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
        assert cleaned["closed"] == [pane] and pane not in b.tmux("list-panes", "-a", "-F", "#{pane_id}").splitlines()
        print("Remote review receipts, task-only commit and rebased PR, Retry, Discard, and Clean up passed.")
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
