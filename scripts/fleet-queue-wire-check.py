#!/usr/bin/env python3
"""Count the decision queue frames one cold Home read costs on the real relay.

A controller and an owner host run as private daemons. Only SSH is replaced,
by a wrapper that logs the queue frames passing through `tend relay --stdio`.
With `fleet_decision_batch_v1` the three reads share one request and one
reply. A second controller, whose relay Hello has that capability removed,
must send three single reads and show the same cards.
"""
from contextlib import closing
import json
import os
from pathlib import Path
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
from urllib.request import ProxyHandler, Request, build_opener
import uuid

BATCH = "fleet_decision_batch_v1"
FILTERS = ["hide", "only", "ordinary"]
HOME_LIMIT = 100


def relay(tend, log_path, strip_batch):
    """Forward every line unchanged, except a Hello whose capability is removed.

    A line is logged before it is forwarded, so whatever a controller has
    acted on is already in the log.
    """
    lock = threading.Lock()
    queue_ids = set()
    with open(log_path, "a", encoding="utf-8") as log, subprocess.Popen(
            [tend, "relay", "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:

        def record(direction, frame):
            with lock:
                log.write(json.dumps({"direction": direction, "frame": frame}) + "\n")
                log.flush()

        def forward_requests():
            try:
                for line in sys.stdin.buffer:
                    frame = json.loads(line)
                    if frame["kind"] in ("decision_queue", "decision_queues"):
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


def cold_home(root, tend, tendd, owner, strip_batch):
    """Read Home once on a new controller; return its cards and the queue frames."""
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
            hellos = frames("response")
            assert [frame["kind"] for frame in hellos] == ["hello"], hellos
            assert BATCH in hellos[0]["hello"]["capabilities"], f"the relay does not advertise {BATCH}"
            assert not frames("request"), "a queue was read before Home asked"

            request = Request(f"http://127.0.0.1:{port}/api/home", headers={"Authorization": f"Bearer {token}"})
            with build_opener(ProxyHandler({})).open(request, timeout=35) as response:
                board = json.load(response)
        except Exception:
            print((controller.root / "daemon.log").read_text()[-8000:]
                  if (controller.root / "daemon.log").exists() else "no daemon log", file=sys.stderr)
            raise
        cards = sorted(card["id"] for group in board["lanes"]["needs_you"]["groups"]
                       for card in group["items"] if card["host"] == "owner")
        return cards, frames("request"), frames("response")[1:]


def check_reads(reads):
    assert sorted(read["external"] for read in reads) == FILTERS, reads
    assert all(read["limit"] == HOME_LIMIT and read.get("if_unchanged") is None for read in reads), reads
    asked = {read["request_id"]: read["external"] for read in reads}
    assert len(asked) == len(FILTERS) and all(asked), reads
    return asked


def check_batched(requests, responses):
    assert [frame["kind"] for frame in requests] == ["decision_queues"], requests
    asked = check_reads(requests[0]["reads"])
    assert requests[0]["request_id"] == requests[0]["reads"][0]["request_id"], requests
    assert [frame["kind"] for frame in responses] == ["decision_queues"], responses
    results = responses[0]["results"]
    assert len(results) == len(asked), results
    assert {result["request_id"]: result["external"] for result in results} == asked, results
    assert all("Ok" in result["result"] for result in results), results
    return {result["external"]: item_ids(result["result"]["Ok"]) for result in results}


def check_single(requests, responses):
    assert [frame["kind"] for frame in requests] == ["decision_queue"] * len(FILTERS), requests
    asked = check_reads(requests)
    assert [frame["kind"] for frame in responses] == ["result"] * len(FILTERS), responses
    assert {frame["request_id"] for frame in responses} == set(asked), responses
    return {asked[frame["request_id"]]: item_ids(frame["result"]) for frame in responses}


def test(root, tend, tendd):
    with closing(private_host(root / "owner", tend, tendd)) as owner:
        owner.start("[collaboration]\nenabled = true\n[notifier]\nenabled = false\n", "--no-dashboard")
        reviews = sorted(owner.ipc("review_create", review={
            "target": {"kind": "work", "workspace": "release", "work": f"task-{i}"},
            "summary": f"Review {i}", "requested_by": {"kind": "agent"},
        })["review_item"]["id"] for i in range(2))
        expected = {"hide": reviews, "only": [], "ordinary": reviews}

        cards, requests, responses = cold_home(root / "batched", tend, tendd, owner, strip_batch=False)
        assert check_batched(requests, responses) == expected, responses
        assert len(cards) == len(reviews), cards
        batched = (len(requests), len(responses))

        older_cards, requests, responses = cold_home(root / "single", tend, tendd, owner, strip_batch=True)
        assert check_single(requests, responses) == expected, responses
        assert older_cards == cards, (older_cards, cards)
        print(f"Cold /api/home queue frames (requests, responses): batched {batched}, "
              f"without {BATCH} {(len(requests), len(responses))}; same {len(cards)} cards.")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(f"usage: {sys.argv[0]} TEND TENDD")
    with tempfile.TemporaryDirectory(prefix="fqw-", dir="/tmp") as scratch:
        test(Path(scratch).resolve(), *(Path(arg).resolve(strict=True) for arg in sys.argv[1:]))
