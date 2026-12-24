#!/usr/bin/env python3
"""Count the decision queue requests one cold Home read costs on the real relay.

A controller and an owner host run as private daemons. Only SSH is replaced,
by a wrapper that logs the queue frames passing through `tend relay --stdio`
and, from a private socket in front of the owner's daemon, the queue requests
the relay sends that daemon. With `fleet_decision_batch_v1` and
`decision_queue_batch_v1` the three reads share one Fleet request, one reply
and one daemon request. A second controller, whose relay Hello has the Fleet
capability removed, must send three single reads, each its own daemon request,
and show the same cards.
"""
from contextlib import closing, suppress
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import shlex
import shutil
import socket
from socketserver import TCPServer
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener
import uuid

BATCH = "fleet_decision_batch_v1"
DAEMON_BATCH = "decision_queue_batch_v1"
QUEUE_KINDS = ("decision_queue", "decision_queues")
FILTERS = ["hide", "only", "ordinary"]
HOME_LIMIT = 100


def forward_ipc(client, daemon_path, record):
    """Join one relay connection to the daemon, bytes and half-closes unchanged.

    A subscriber closes its sending side and keeps reading, so each direction
    ends on its own.
    """
    with client, socket.socket(socket.AF_UNIX) as daemon:
        daemon.connect(daemon_path)

        def forward_replies():
            with suppress(OSError):  # Either end may hang up mid-reply.
                while chunk := daemon.recv(65536):
                    client.sendall(chunk)
                client.shutdown(socket.SHUT_WR)

        replies = threading.Thread(target=forward_replies, daemon=True)
        replies.start()
        with suppress(OSError), client.makefile("rb") as lines:
            for line in lines:
                try:
                    request = json.loads(line)
                except ValueError:
                    request = None  # The daemon's to refuse.
                if isinstance(request, dict) and request.get("kind") in QUEUE_KINDS:
                    record("ipc", request)
                daemon.sendall(line)
            daemon.shutdown(socket.SHUT_WR)
        replies.join()


def serve_ipc(listener, daemon_path, record):
    while True:
        client, _ = listener.accept()
        threading.Thread(target=forward_ipc, args=(client, daemon_path, record), daemon=True).start()


def relay(tend, log_path, strip_batch):
    """Forward every line unchanged, except a Hello whose capability is removed.

    A line is logged before it is forwarded, so whatever a controller has
    acted on is already in the log. The relay reaches its daemon only through
    this process's own socket, beside the log in the run's private folder.
    """
    lock = threading.Lock()
    queue_ids = set()
    ipc_path = f"{log_path}.{os.getpid()}"
    listener = socket.socket(socket.AF_UNIX)
    listener.bind(ipc_path)
    listener.listen(64)
    with open(log_path, "a", encoding="utf-8") as log, subprocess.Popen(
            [tend, "relay", "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            env={**os.environ, "TEND_SOCKET": ipc_path}) as child:

        def record(direction, frame):
            with lock:
                log.write(json.dumps({"direction": direction, "frame": frame}) + "\n")
                log.flush()

        threading.Thread(target=serve_ipc, args=(listener, os.environ["TEND_SOCKET"], record),
                         daemon=True).start()

        def forward_requests():
            try:
                for line in sys.stdin.buffer:
                    frame = json.loads(line)
                    if frame["kind"] in QUEUE_KINDS:
                        queue_ids.add(frame["request_id"])
                        queue_ids.update(read["request_id"] for read in frame.get("reads", []))
                        record("request", frame)
                    child.stdin.write(line)
                    child.stdin.flush()
                child.stdin.close()
            except BrokenPipeError:
                pass  # The relay ended; its closed stdout ends the wrapper.

        threading.Thread(target=forward_requests, daemon=True).start()
        for line in child.stdout:
            frame = json.loads(line)
            if frame["kind"] == "hello":
                record("response", frame)
                if strip_batch:
                    capabilities = frame["hello"]["capabilities"]
                    frame["hello"]["capabilities"] = [c for c in capabilities if c != BATCH]
                    line = json.dumps(frame).encode() + b"\n"
            elif frame["kind"] == "decision_queues" or frame.get("request_id") in queue_ids:
                record("response", frame)
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()
        # The request thread may still hold stdin, which a normal exit locks.
        os._exit(child.wait())


if __name__ == "__main__" and sys.argv[1:2] == ["--relay"]:
    relay(sys.argv[2], sys.argv[3], sys.argv[4] == "strip")

from fleet_fixture import Host, executable, wait_for  # noqa: E402 (the wrapper runs isolated)


def private_host(root, tend, tendd):
    """A fixture host that inherits none of the caller's environment."""
    host = Host(root, tend, tendd)
    # An rmux shim named tmux would not honour the private tmux socket.
    path = os.pathsep.join(p for p in os.environ["PATH"].split(os.pathsep) if "rmux" not in p)
    tmux = shutil.which("tmux", path=path)
    assert tmux, "tmux is required"
    (host.bin / "tmux").symlink_to(tmux)
    (root / "tmp").mkdir(mode=0o700)
    kept = ("HOME", "SHELL", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR", "XDG_STATE_HOME",
            "XDG_CACHE_HOME", "TMUX_TMPDIR", "GIT_CONFIG_NOSYSTEM", "GIT_CONFIG_GLOBAL", "TEND_SOCKET",
            "TEND_CLI", "TEND_HOST", "TEND_HOSTS", "TEND_CONFIG", "TEND_TMUX_SOCKET")
    host.env = {key: host.env[key] for key in kept}
    host.env.update(PATH=f"{host.bin}:/usr/bin:/bin", TMPDIR=str(root / "tmp"), LANG="C.UTF-8")
    return host


def item_ids(result):
    assert result["accepted"] and not result.get("decision_queue_unchanged"), result
    queue = result["decision_queue"]
    assert not queue["truncated"] and not queue.get("unavailable"), queue
    return sorted(item["id"] for item in queue["items"])


def wait_listening(port, process, seconds=20):
    """Wait until the dashboard accepts TCP connections, without an HTTP request.

    tendd serves IPC while its dashboard task is still starting, so an online
    Fleet host does not mean the dashboard port is open.
    """
    def listening():
        assert process.poll() is None, f"tendd exited with {process.returncode} before its dashboard listened"
        with socket.create_connection(("127.0.0.1", port), timeout=1) as probe:
            # A closed ephemeral port can connect to itself on loopback.
            return probe.getsockname() != probe.getpeername()

    wait_for(listening, f"the dashboard on port {port}", seconds)


def read_home(port, token):
    """Send one GET. A failure is the check's result, so it is never retried."""
    request = Request(f"http://127.0.0.1:{port}/api/home", headers={"Authorization": f"Bearer {token}"})
    with build_opener(ProxyHandler({})).open(request, timeout=35) as response:
        return json.load(response)


def check_readiness():
    """The wait outlasts a late listener, sends no request, and is bounded."""
    requests = []

    class Unavailable(BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.path)
            self.send_error(503)

        def log_message(self, *_):
            pass

    def fails(error, call):
        try:
            call()
        except error as caught:
            return str(caught)
        raise AssertionError(f"expected {error.__name__}")

    running = SimpleNamespace(poll=lambda: None)
    exited = SimpleNamespace(poll=lambda: 1, returncode=1)
    with TCPServer(("127.0.0.1", 0), Unavailable, bind_and_activate=False) as server:
        server.server_bind()  # Bound but not listening: connections are refused.
        port = server.server_address[1]
        assert "Connection refused" in fails(URLError, lambda: read_home(port, "token"))
        assert "Timed out" in fails(AssertionError, lambda: wait_listening(port, running, seconds=0.3))
        assert "exited with 1" in fails(AssertionError, lambda: wait_listening(port, exited))

        def serve_late():
            time.sleep(0.3)
            server.server_activate()
            server.serve_forever(poll_interval=0.05)

        serving = threading.Thread(target=serve_late, daemon=True)
        serving.start()
        wait_listening(port, running, seconds=5)
        assert "503" in fails(HTTPError, lambda: read_home(port, "token"))
        server.shutdown()
        serving.join()
    assert requests == ["/api/home"], requests


def cold_home(root, tend, tendd, owner, strip_batch):
    """Read Home once on a new controller.

    Returns its cards, the Fleet queue requests and responses, and the queue
    requests the owner's daemon received.
    """
    wire = root.with_suffix(".jsonl")
    token = uuid.uuid4().hex
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]

    def frames(direction):
        return [entry["frame"] for entry in map(json.loads, wire.read_text().splitlines())
                if entry["direction"] == direction]

    with closing(private_host(root, tend, tendd)) as controller:
        wrapper = [sys.executable, "-I", str(Path(__file__).resolve()), "--relay", str(tend), str(wire),
                   "strip" if strip_batch else "keep"]
        executable(controller.bin / "ssh", f"""#!/bin/sh
while [ "$1" != "--" ] && [ "$#" -gt 0 ]; do shift; done
[ "$*" = "-- owner tend relay --stdio" ] || exit 1
exec env -i {shlex.join([f"{k}={v}" for k, v in owner.env.items()] + wrapper)}
""")
        try:
            controller.start(f"""[fleet]
enabled = true
[fleet.hosts.owner]
ssh = "owner"
mode = "control"
[collaboration]
enabled = true
[notifier]
enabled = false
[dashboard]
enabled = true
bind = "127.0.0.1:{port}"
auth = "token"
token = "{token}"
""")
            wait_for(lambda: any(host["alias"] == "owner" and host["state"] == "online"
                                 for host in controller.ipc("fleet_snapshot")["fleet"]["hosts"]),
                     "the owner's relay")
            wait_listening(port, controller.process)
            hellos = frames("response")
            assert [frame["kind"] for frame in hellos] == ["hello"], hellos
            assert BATCH in hellos[0]["hello"]["capabilities"], f"the relay does not advertise {BATCH}"
            assert not frames("request") and not frames("ipc"), "a queue was read before Home asked"

            board = read_home(port, token)
        except Exception:
            print((controller.root / "daemon.log").read_text()[-8000:]
                  if (controller.root / "daemon.log").exists() else "no daemon log", file=sys.stderr)
            raise
        cards = sorted(card["id"] for group in board["lanes"]["needs_you"]["groups"]
                       for card in group["items"] if card["host"] == "owner")
        return cards, frames("request"), frames("response")[1:], frames("ipc")


def check_filters(reads):
    assert sorted(read["external"] for read in reads) == FILTERS, reads
    assert all(read["limit"] == HOME_LIMIT and read.get("if_unchanged") is None for read in reads), reads


def check_reads(reads):
    check_filters(reads)
    asked = {read["request_id"]: read["external"] for read in reads}
    assert len(asked) == len(FILTERS) and all(asked), reads
    return asked


def check_batched(requests, responses, ipc):
    assert [frame["kind"] for frame in requests] == ["decision_queues"], requests
    asked = check_reads(requests[0]["reads"])
    assert requests[0]["request_id"] == requests[0]["reads"][0]["request_id"], requests
    assert [request["kind"] for request in ipc] == ["decision_queues"], ipc
    assert check_reads(ipc[0]["reads"]) == asked, (ipc, requests)
    assert [frame["kind"] for frame in responses] == ["decision_queues"], responses
    results = responses[0]["results"]
    assert len(results) == len(asked), results
    assert {result["request_id"]: result["external"] for result in results} == asked, results
    assert all("Ok" in result["result"] for result in results), results
    return {result["external"]: item_ids(result["result"]["Ok"]) for result in results}


def check_single(requests, responses, ipc):
    assert [frame["kind"] for frame in requests] == ["decision_queue"] * len(FILTERS), requests
    asked = check_reads(requests)
    assert [request["kind"] for request in ipc] == ["decision_queue"] * len(FILTERS), ipc
    check_filters(ipc)
    assert [frame["kind"] for frame in responses] == ["result"] * len(FILTERS), responses
    assert {frame["request_id"] for frame in responses} == set(asked), responses
    return {asked[frame["request_id"]]: item_ids(frame["result"]) for frame in responses}


def test(root, tend, tendd):
    with closing(private_host(root / "owner", tend, tendd)) as owner:
        owner.start("[collaboration]\nenabled = true\n[notifier]\nenabled = false\n", "--no-dashboard")
        capabilities = owner.ipc("hello")["capabilities"]
        assert DAEMON_BATCH in capabilities, f"the owner's daemon does not advertise {DAEMON_BATCH}"
        reviews = sorted(owner.ipc("review_create", review={
            "target": {"kind": "work", "workspace": "release", "work": f"task-{i}"},
            "summary": f"Review {i}", "requested_by": {"kind": "agent"},
        })["review_item"]["id"] for i in range(2))
        expected = {"hide": reviews, "only": [], "ordinary": reviews}

        cards, *wire = cold_home(root / "batched", tend, tendd, owner, strip_batch=False)
        assert check_batched(*wire) == expected, wire
        assert len(cards) == len(reviews), cards
        batched = tuple(map(len, wire))

        older_cards, *wire = cold_home(root / "single", tend, tendd, owner, strip_batch=True)
        assert check_single(*wire) == expected, wire
        assert older_cards == cards, (older_cards, cards)
        print(f"Cold /api/home queue traffic (Fleet requests, Fleet responses, daemon requests): "
              f"batched {batched}, without {BATCH} {tuple(map(len, wire))}; same {len(cards)} cards.")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(f"usage: {sys.argv[0]} TEND TENDD")
    check_readiness()
    with tempfile.TemporaryDirectory(prefix="fqw-", dir="/tmp") as scratch:
        test(Path(scratch).resolve(), *(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
