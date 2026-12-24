#!/usr/bin/env python3
"""Check batched decision queue reads through a real relay and private daemons.

Usage: decision-batch-check.py TEND TENDD

Speaks the relay's stdio protocol directly: no SSH, network or multiplexer.
"""
import contextlib
import datetime
import itertools
import json
import queue
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from fleet_fixture import Host, executable, stop

CAPABILITY = "fleet_decision_batch_v1"
MAX_FRAME_BYTES = 8 * 1024 * 1024
STALE_TOKEN = "dq1:" + "0" * 32
FILTERS = ("hide", "ordinary", "only")


class Relay:
    def __init__(self, host, tend):
        self.ids = (f"read-{n}" for n in itertools.count())
        self.lines = queue.Queue()
        self.rejected = set()
        self.strays = []
        with (host.root / "relay.log").open("a") as log:
            self.process = subprocess.Popen(
                [tend, "--socket", host.sock, "relay", "--stdio"], env=host.env, cwd=host.root,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log)
        self.reader = threading.Thread(target=self.read_lines, daemon=True)
        self.reader.start()

    def read_lines(self):
        for line in self.process.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def next_frame(self, deadline):
        try:
            line = self.lines.get(timeout=max(0, deadline - time.monotonic()))
        except queue.Empty:
            raise AssertionError("Timed out waiting for a relay frame") from None
        if line is None:
            return None
        assert len(line.rstrip(b"\n")) <= MAX_FRAME_BYTES, f"{len(line)} byte frame"
        return json.loads(line)

    def expect_hello(self):
        hello = self.next_frame(time.monotonic() + 20)
        assert hello and hello["kind"] == "hello", brief(hello)
        assert CAPABILITY in hello["hello"]["capabilities"], brief(hello)

    def send(self, **request):
        self.process.stdin.write(json.dumps(request).encode() + b"\n")
        self.process.stdin.flush()

    def receive(self, ids):
        """The next frame answering any of `ids`; other answers are kept as strays."""
        deadline = time.monotonic() + 60
        while True:
            frame = self.next_frame(deadline)
            assert frame is not None, f"The relay exited before answering {ids}"
            answered = answered_ids(frame)
            assert "" not in answered, f"The relay could not decode a request: {brief(frame)}"
            if answered & ids:
                return frame
            if answered:
                self.strays.append(frame)

    def reads(self, limit, wanted):
        reads = []
        for external, token in wanted:
            read = {"request_id": next(self.ids), "limit": limit, "external": external}
            if token is not None:
                read["if_unchanged"] = token
            reads.append(read)
        return reads

    def individually(self, limit, wanted):
        answers = []
        for read in self.reads(limit, wanted):
            self.send(kind="decision_queue", **read)
            answers.append(result_of(self.receive({read["request_id"]})))
        return answers

    def send_batch(self, reads, request_id=None):
        self.send(kind="decision_queues", request_id=request_id or reads[0]["request_id"], reads=reads)

    def batched(self, limit, wanted):
        reads = self.reads(limit, wanted)
        self.send_batch(reads)
        ids = {read["request_id"] for read in reads}
        frame = self.receive(ids)
        assert frame["kind"] == "decision_queues", brief(frame)
        assert len(frame["results"]) == len(reads) and answered_ids(frame) == ids, brief(frame)
        results = {result["request_id"]: result for result in frame["results"]}
        answers = []
        for read in reads:
            result = results[read["request_id"]]
            assert result["external"] == read["external"], brief(result)
            assert set(result["result"]) == {"Ok"}, brief(result)
            answers.append(result["result"]["Ok"])
        return answers

    def split(self, limit, wanted):
        """A batch too large for one frame, answered by one existing frame per read."""
        reads = self.reads(limit, wanted)
        self.send_batch(reads)
        pending = {read["request_id"] for read in reads}
        answers = {}
        while pending:
            frame = self.receive(pending)
            answers[frame["request_id"]] = result_of(frame)
            pending.remove(frame["request_id"])
        return [answers[read["request_id"]] for read in reads]

    def reject(self, label, reads, request_id=None):
        ids = {read["request_id"] for read in reads} | ({request_id} if request_id else set())
        self.rejected |= ids
        self.send_batch(reads, request_id)
        frame = self.receive(ids)
        assert frame["kind"] == "error" and frame["message"], f"{label}: {brief(frame)}"

    def finish(self):
        """End the relay cleanly and check nothing was answered twice or after a rejection."""
        self.process.stdin.close()
        deadline = time.monotonic() + 20
        while (frame := self.next_frame(deadline)) is not None:
            if answered_ids(frame):
                self.strays.append(frame)
        assert self.process.wait(timeout=10) == 0, self.process.returncode
        for frame in self.strays:
            assert frame["kind"] == "error" and answered_ids(frame) <= self.rejected, brief(frame)

    def close(self):
        stop(self.process)
        self.reader.join(timeout=5)
        with contextlib.suppress(OSError):
            self.process.stdin.close()
        self.process.stdout.close()


def brief(value):
    return json.dumps(value)[:2000]


def answered_ids(frame):
    if frame["kind"] == "decision_queues":
        return {result["request_id"] for result in frame["results"]}
    return {frame["request_id"]} if frame["kind"] in ("result", "error") else set()


def result_of(frame):
    assert frame["kind"] == "result", brief(frame)
    return frame["result"]


def cards(answer):
    return {item.get("request_id") or item["id"] for item in answer["decision_queue"]["items"]}


def same_answers(relay, limit, wanted):
    expected = relay.individually(limit, wanted)
    actual = relay.batched(limit, wanted)
    for (external, _), one, other in zip(wanted, expected, actual, strict=True):
        assert one == other, f"{external}: individual {brief(one)}, batched {brief(other)}"
    return actual


def question(card, sender, padding=0):
    console = {"agent_kind": "unknown", "agent_session_id": "console", "pane": "console",
               "room": {"host": "web", "window_id": "dashboard"}, "state": "idle", "console": True}
    # Padding goes in the alias, not the body: card revisions hash the body
    # several times, and a debug tendd has 3 seconds to answer the relay.
    return {"id": card, "from": {**sender, "alias": "fixture" + " " * padding}, "to": console,
            "kind": "question", "body": f"Synthetic {card}?", "expects_reply": True, "notify": False,
            "work_mode": "read_only", "human_action": "choice", "status": "queued",
            "created_at": datetime.datetime.now(datetime.timezone.utc).isoformat()}


@contextlib.contextmanager
def running(root, tend, tendd, padding=0):
    """A daemon holding one ordinary and one external question, and its relay."""
    host = Host(root, tend, tendd)
    # Answers -V, or tend would look for an installed tmux; there is no server.
    fake_tmux = host.bin / "tmux"
    executable(fake_tmux, '#!/bin/sh\n[ "$1" = -V ] && { echo "tmux 3.4"; exit 0; }\n'
                          'echo "no server running on fixture" >&2\nexit 1\n')
    host.mux = [str(fake_tmux)]
    host.config.write_text("[collaboration]\nenabled = true\n[notifier]\nenabled = false\n")
    ordinary = {"agent_kind": "codex", "agent_session_id": "fixture", "pane": "%1",
                "room": {"host": "tmux", "window_id": "@1"}, "state": "idle"}
    external = {"agent_kind": "unknown", "agent_session_id": "external:p1:e1", "pane": "",
                "room": {"host": "external", "window_id": "e1"}, "state": "idle",
                "external": {"participant_id": "p1", "engagement_id": "e1"}}
    # tendd imports this file into a new mailbox. Only agents in panes and
    # external participants can ask over its APIs, and neither exists here.
    mailbox = host.root / "data/tend/collaboration.json"
    mailbox.parent.mkdir(mode=0o700)
    mailbox.write_text(json.dumps({"version": 1, "requests": [
        question("ordinary-card", ordinary, padding), question("external-card", external, padding)]}))
    relay = None
    try:
        host.start_daemon("--no-dashboard")
        relay = Relay(host, tend)
        relay.expect_hello()
        yield host, relay
        relay.finish()
    except Exception:
        for name in ("daemon.log", "relay.log"):
            log = host.root / name
            if log.exists():
                print(f"--- {host.root.name} {name}\n{log.read_text()[-8000:]}", file=sys.stderr)
        raise
    finally:
        try:
            if relay:
                relay.close()
        finally:
            host.close()


def file_review(host, work):
    return host.ipc("review_create", review={
        "target": {"kind": "work", "workspace": "fixture", "work": work},
        "summary": f"Review {work}", "requested_by": {"kind": "agent"}})["review_item"]["id"]


def check_reads(host, relay):
    first = file_review(host, "first")
    full = same_answers(relay, 50, [(external, None) for external in FILTERS])
    ordinary = {"ordinary-card", first}
    assert [cards(answer) for answer in full] == [ordinary, ordinary, {"external-card"}], brief(full)
    held = dict(zip(FILTERS, (answer["decision_queue_token"] for answer in full), strict=True))
    assert all(held.values()), brief(held)

    def unchanged(wanted):
        answers = same_answers(relay, 50, wanted)
        for answer in answers:
            assert answer.get("decision_queue_unchanged", False) == ("decision_queue" not in answer), brief(answer)
        return [answer.get("decision_queue_unchanged", False) for answer in answers]

    # A token answers only its own read, whatever the reads beside it hold.
    assert unchanged([("ordinary", STALE_TOKEN), ("only", held["only"]), ("hide", None)]) == [False, True, False]
    assert unchanged([("only", held["hide"]), ("hide", held["hide"])]) == [False, True]
    assert unchanged(list(held.items())) == [True, True, True]
    second = file_review(host, "second")
    assert unchanged(list(held.items())) == [False, False, True]
    changed = same_answers(relay, 50, [("hide", held["hide"]), ("only", None)])
    assert cards(changed[0]) == ordinary | {second}, brief(changed)
    print("Full and mixed conditional batches matched individual reads.")


def check_rejections(relay):
    def reads(*filters):
        return relay.reads(50, [(external, None) for external in filters])

    same_id = reads("hide", "only")
    same_id[1]["request_id"] = same_id[0]["request_id"]
    limits = reads("hide", "only")
    limits[1]["limit"] = 51
    mismatched = reads("hide", "only")
    invalid = [
        ("no reads", [], next(relay.ids)),
        ("one read", reads("hide"), None),
        ("four reads", reads("hide", "ordinary", "only", "hide"), None),
        ("repeated filter", reads("hide", "hide"), None),
        ("include filter", reads("hide", "include"), None),
        ("repeated request ID", same_id, None),
        ("different limits", limits, None),
        ("outer ID of another read", mismatched, mismatched[1]["request_id"]),
    ]
    for label, batch, request_id in invalid:
        relay.reject(label, batch, request_id)
        # The same connection still serves a valid batch, at its own limit.
        answers = same_answers(relay, 1, [("ordinary", None), ("only", None)])
        assert [len(cards(answer)) for answer in answers] == [1, 1], f"{label}: {brief(answers)}"
        assert answers[0]["decision_queue"]["truncated"], f"{label}: {brief(answers)}"
    print(f"All {len(invalid)} invalid batches were rejected, each followed by a valid one.")


def check_split(relay):
    wanted = [(external, None) for external in FILTERS]
    expected = relay.individually(50, wanted)
    assert sum(len(json.dumps(answer)) for answer in expected) > MAX_FRAME_BYTES
    actual = relay.split(50, wanted)
    for external, one, other in zip(FILTERS, expected, actual, strict=True):
        assert one == other, f"{external}: individual {brief(one)}, split {brief(other)}"
    # Small enough again: one frame, on the same connection.
    held = [(external, answer["decision_queue_token"])
            for external, answer in zip(FILTERS, actual, strict=True)]
    assert all(answer["decision_queue_unchanged"] for answer in same_answers(relay, 50, held))
    print("An oversized batch was answered by individual frames.")


def check_failure_output():
    """A failure over a frame of several MiB must not flood the CI log."""
    padding = "x" * (MAX_FRAME_BYTES // 2)

    def failure(frame, check):
        relay = Relay.__new__(Relay)  # No process: the frame is already queued.
        relay.lines = queue.Queue()
        relay.lines.put(json.dumps(frame).encode() + b"\n")
        try:
            check(relay)
        except AssertionError as error:
            return str(error)
        raise AssertionError(f"Accepted a bad {frame['kind']} frame")

    failures = [
        failure({"kind": "error", "request_id": "", "message": padding}, lambda relay: relay.receive({"read"})),
        failure({"kind": "error", "request_id": "read", "message": padding},
                lambda relay: result_of(relay.receive({"read"}))),
        failure({"kind": "result", "request_id": "read", "result": padding}, Relay.expect_hello),
        failure({"kind": "hello", "hello": {"capabilities": [padding]}}, Relay.expect_hello),
    ]
    for message in failures:
        assert '"kind"' in message and len(message) < 2500, f"{len(message)} characters: {message[:200]}"
    print("Failures over large frames stayed short.")


def main():
    check_failure_output()
    tend, tendd = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    # Unwind on termination too, so the daemons and scratch home always go.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    with tempfile.TemporaryDirectory(prefix="dqb-", dir="/tmp") as scratch:
        root = Path(scratch).resolve()
        with running(root / "reads", tend, tendd) as (host, relay):
            check_reads(host, relay)
            check_rejections(relay)
        # Each of the three pages fits one frame; together they pass its 8 MiB.
        with running(root / "large", tend, tendd, padding=2816 * 1024) as (_, relay):
            check_split(relay)


if __name__ == "__main__":
    main()
