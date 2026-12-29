#!/usr/bin/env python3
"""Check that decision changes wake a subscriber, over IPC and a real relay.

Usage: decision-event-check.py TEND TENDD

One private daemon: no SSH, network or multiplexer. Filing a review and
deciding it must each wake both streams, and only then change the token of
the decision queue.
"""
import contextlib
import importlib
import json
import queue
import signal
import socket
import sys
import tempfile
import time
from pathlib import Path

batch = importlib.import_module("decision-batch-check")

DAEMON_CAPABILITY = "decision_subscribe_v1"
FLEET_CAPABILITY = "fleet_decision_events_v1"
# Below the relay's 10 s and the daemon's 15 s keepalives.
PROMPT_SECONDS = 5
QUIET_SECONDS = 1


class Subscription:
    """A `decision_subscribe` stream: an ack, then revisions and blank keepalives."""

    def __init__(self, host):
        self.buffer = b""
        self.stream = socket.socket(socket.AF_UNIX)
        try:
            self.stream.settimeout(10)
            self.stream.connect(str(host.sock))
            self.stream.sendall(json.dumps(
                {"protocol": host.protocol, "kind": "decision_subscribe"}).encode() + b"\n")
            ack = self.next_message(10)
            assert ack and ack.get("ok") is True, f"decision_subscribe was not accepted: {ack}"
        except BaseException:
            self.close()
            raise

    def next_message(self, seconds):
        """The next message, or None when none comes in time."""
        deadline = time.monotonic() + seconds
        while True:
            while b"\n" in self.buffer:
                line, _, self.buffer = self.buffer.partition(b"\n")
                if line.strip():
                    return json.loads(line)
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return None
            self.stream.settimeout(remaining)
            try:
                chunk = self.stream.recv(65536)
            except TimeoutError:
                return None
            assert chunk, "The daemon closed the decision stream"
            self.buffer += chunk

    def wake(self, seconds):
        message = self.next_message(seconds)
        if message is None:
            return False
        assert set(message) == {"revision"} and type(message["revision"]) is int, message
        return True

    def close(self):
        self.stream.close()


def relay_wake(relay, seconds):
    """Whether the relay sends a mailbox revision in time; plain keepalives do not count."""
    deadline = time.monotonic() + seconds
    while (remaining := deadline - time.monotonic()) > 0:
        try:
            line = relay.lines.get(timeout=remaining)
        except queue.Empty:
            return False
        assert line is not None, "The relay exited"
        frame = json.loads(line)
        assert frame["kind"] != "resync_required", batch.brief(frame)
        if frame["kind"] == "keepalive" and frame.get("mailbox_revision") is not None:
            return True
    return False


def settle(name, wake):
    """Drop earlier wakes, so the next one belongs to the next change."""
    deadline = time.monotonic() + 20
    while wake(QUIET_SECONDS):
        assert time.monotonic() < deadline, f"{name} never went quiet"


def check_events(host, reader, events, subscription):
    hello = events.next_frame(time.monotonic() + 20)
    assert hello and hello["kind"] == "hello", batch.brief(hello)
    assert FLEET_CAPABILITY in hello["hello"]["capabilities"], batch.brief(hello)
    wakes = {"decision_subscribe": subscription.wake,
             "the relay": lambda seconds: relay_wake(events, seconds)}

    def read(token):
        return reader.individually(50, [("hide", token)])[0]

    answer = read(None)

    def change(label, act):
        """Hold the queue's token, `act`, and return the review and the changed queue's cards."""
        token = answer["decision_queue_token"]
        same = read(token)
        assert same.get("decision_queue_unchanged") is True and same["decision_queue_token"] == token, (
            f"before {label}: {batch.brief(same)}")
        for name, wake in wakes.items():
            settle(name, wake)
        review = act()
        started = time.monotonic()
        for name, wake in wakes.items():
            remaining = max(0.1, started + PROMPT_SECONDS - time.monotonic())
            assert wake(remaining), f"{label} did not wake {name} within {PROMPT_SECONDS} s"
        elapsed = time.monotonic() - started
        changed = read(token)
        assert not changed.get("decision_queue_unchanged") and changed["decision_queue_token"] != token, (
            f"after {label}: {batch.brief(changed)}")
        print(f"{label} woke both streams within {elapsed:.2f} s and changed the queue token.")
        return review, changed

    review, answer = change("Filing a review", lambda: batch.file_review(host, "events"))
    assert review in batch.cards(answer), batch.brief(answer)
    _, answer = change("Deciding it", lambda: host.ipc(
        "review_dispose", id=review, disposition="returned", by={"kind": "user"}))
    assert review not in batch.cards(answer), batch.brief(answer)


def main():
    tend, tendd = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    # Unwind on termination too, so the daemon and scratch home always go.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    with tempfile.TemporaryDirectory(prefix="dev-", dir="/tmp") as scratch:
        # The fixture's own relay reads the queue; a second one only listens.
        with batch.running(Path(scratch).resolve() / "events", tend, tendd) as (host, reader):
            capabilities = host.ipc("hello")["capabilities"]
            assert DAEMON_CAPABILITY in capabilities, f"tendd does not advertise {DAEMON_CAPABILITY}"
            with contextlib.closing(Subscription(host)) as subscription, \
                    contextlib.closing(batch.Relay(host, tend)) as events:
                check_events(host, reader, events, subscription)
                events.finish()


if __name__ == "__main__":
    main()
