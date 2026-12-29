#!/usr/bin/env python3
"""Hold a console's decision queue polling to a traffic budget.

Usage: decision-traffic-check.py TEND TENDD

A console polls three filters of a queue longer than its page, through a real
relay and a private daemon. Most polls find nothing new. A socket in front of
the daemon counts every command and byte the relay really sends and receives,
and each poll must stay within its own budget, so one bad poll cannot hide in
a total. The budgets are counts and sizes, never elapsed time. No SSH, network
or multiplexer.

The same daemon then answers exact request id reads (`check_request_ids`).
"""
import collections
import contextlib
import importlib
import json
import signal
import socket
import socketserver
import sys
import tempfile
import threading
from pathlib import Path
from types import SimpleNamespace

batch = importlib.import_module("decision-batch-check")

LIMIT = 100  # Home's page.
REVIEWS = 240
SUMMARY_BYTES = 400
ROUNDS = 60
CHANGE_EVERY = 10

# One poll is one connection, one daemon request and one Fleet reply.
POLL_COUNTS = {("commands", "hello"): 1, ("commands", "decision_queues"): 1, ("frames", "decision_queues"): 1}
QUEUE_REPLIES = (("reply bytes", "decision_queues"), ("frame bytes", "decision_queues"))
# Three "unchanged" results take about 700 bytes, the capability list about 5 KB.
UNCHANGED_BYTES = 1024
FIXED_LIMITS = {("request bytes", "hello"): 256, ("request bytes", "decision_queues"): 1024,
                ("reply bytes", "hello"): 8 * 1024}
# Two full pages, and what a card may carry besides its summary.
COLD_BYTES = 2 * LIMIT * (SUMMARY_BYTES + 1024)

REQUEST_IDS_CAPABILITY = "collaboration_request_ids_v1"
MAX_REQUEST_IDS = 100  # In one read; tendd matches nothing past it.


class Traffic:
    """Counts by (what, kind), taken one poll at a time."""

    def __init__(self):
        self.lock = threading.Lock()
        self.counts = collections.Counter()

    def add(self, count, size, kind, amount):
        with self.lock:
            self.counts[count, kind] += 1
            self.counts[size, kind] += amount

    def add_bytes(self, size, kind, amount):
        with self.lock:
            self.counts[size, kind] += amount

    def take(self):
        with self.lock:
            taken, self.counts = self.counts, collections.Counter()
        return taken


def kind_of(line):
    try:
        message = json.loads(line)
    except ValueError:
        return None
    return message.get("kind") if isinstance(message, dict) else None


class MeteredConnection(socketserver.StreamRequestHandler):
    """Join one client to the daemon, bytes and half-closes unchanged.

    Bytes are counted before they are passed on, so what a client has acted on
    is already counted. A reply belongs to the connection's latest request.
    """

    def handle(self):
        traffic, kind = self.server.traffic, None
        # Either end may hang up at any time.
        with contextlib.suppress(OSError), socket.socket(socket.AF_UNIX) as daemon:
            daemon.connect(self.server.daemon_path)

            def forward_replies():
                with contextlib.suppress(OSError):
                    while chunk := daemon.recv(65536):
                        traffic.add_bytes("reply bytes", kind, len(chunk))
                        self.request.sendall(chunk)
                    self.request.shutdown(socket.SHUT_WR)

            replies = threading.Thread(target=forward_replies, daemon=True)
            replies.start()
            with contextlib.suppress(OSError):
                for line in self.rfile:
                    kind = kind_of(line)
                    traffic.add("commands", "request bytes", kind, len(line))
                    daemon.sendall(line)
                daemon.shutdown(socket.SHUT_WR)
            replies.join()


class MeteredServer(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True
    request_queue_size = 64


@contextlib.contextmanager
def metered_socket(path, daemon_path, traffic):
    """Serve the daemon's socket at `path` too, counting what passes."""
    with MeteredServer(str(path), MeteredConnection) as server:
        server.traffic, server.daemon_path = traffic, str(daemon_path)
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield
        finally:
            server.shutdown()
            thread.join()


class MeteredRelay(batch.Relay):
    """A relay whose answers are counted; keepalives come by the clock and are not."""

    def __init__(self, host, tend, traffic):
        self.traffic = traffic
        super().__init__(host, tend)

    def read_lines(self):
        for line in self.process.stdout:
            kind = kind_of(line)
            if kind in ("decision_queues", "result", "error"):
                self.traffic.add("frames", "frame bytes", kind, len(line))
            self.lines.put(line)
        self.lines.put(None)


class Console:
    """What a polling console holds: each filter's last whole page and token."""

    def __init__(self):
        self.pages = {}

    def wanted(self):
        return [(external, self.pages.get(external, {}).get("decision_queue_token"))
                for external in batch.FILTERS]

    def take(self, answers):
        """Apply one poll's answers and return how many were whole pages."""
        whole = 0
        for (external, held), answer in zip(self.wanted(), answers, strict=True):
            if answer.get("decision_queue_unchanged"):
                assert held and answer["decision_queue_token"] == held and "decision_queue" not in answer, (
                    f"{external}: bad unchanged answer {batch.brief(answer)}")
            else:
                self.pages[external] = answer
                whole += 1
        return whole

    def check(self, label, reviews):
        """The held pages are the current queue, whichever answers built them."""
        ordinary = (["ordinary-card", *reviews][:LIMIT], len(reviews) >= LIMIT)
        for external, expected in zip(batch.FILTERS, (ordinary, ordinary, (["external-card"], False)), strict=True):
            queue = self.pages[external]["decision_queue"]
            shown = [item.get("request_id") or item["id"] for item in queue["items"]]
            assert (shown, queue["truncated"]) == expected, (
                f"{label}: the {external} page is wrong or stale: {len(shown)} cards, "
                f"truncated {queue['truncated']}, starting {shown[:3]}, expected {expected[0][:3]}")


def enforce(label, spent, queue_bytes):
    """One poll's counts must match exactly and its bytes stay within budget."""
    counts = {key: spent[key] for key in spent if key[0] in ("commands", "frames")}
    over = [f"{' '.join(map(str, key))}: {counts.get(key, 0)}, expected {POLL_COUNTS.get(key, 0)}"
            for key in sorted(counts.keys() | POLL_COUNTS.keys(), key=str)
            if counts.get(key, 0) != POLL_COUNTS.get(key, 0)]
    limits = {**FIXED_LIMITS, **dict.fromkeys(QUEUE_REPLIES, queue_bytes)}
    over += [f"{' '.join(key)}: {spent[key]}, budget {limit}"
             for key, limit in limits.items() if spent[key] > limit]
    assert not over, f"{label} broke its traffic budget: {'; '.join(over)}"


def run(read, take_traffic, file, decide):
    """Poll a long, mostly unchanged queue, checking every page and its cost."""
    reviews = [file(number) for number in range(REVIEWS)]
    console = Console()
    take_traffic()  # What came before the first poll is not polling.

    def poll(label, changed, queue_bytes):
        whole = console.take(read(console.wanted()))
        spent = take_traffic()
        console.check(label, reviews)
        assert whole == changed, f"{label}: {whole} whole pages sent, expected {changed}"
        enforce(label, spent, queue_bytes)
        return spent

    cold = poll("The cold poll", len(batch.FILTERS), COLD_BYTES)
    page_bytes = max(cold[key] for key in QUEUE_REPLIES)
    assert min(cold[key] for key in QUEUE_REPLIES) > 64 * UNCHANGED_BYTES, "The queue is too small to show a saving"

    total, whole = collections.Counter(), 0
    for number in range(1, ROUNDS + 1):
        label, changed = f"Poll {number}", 0
        if number % CHANGE_EVERY == CHANGE_EVERY // 2:
            # Past the end of the page: nothing the console shows has changed.
            reviews.append(file(REVIEWS + number))
            label += " (review filed past the page)"
        elif number % CHANGE_EVERY == 0:
            decide(reviews.pop(0))
            changed = 2  # Both ordinary pages move up by one; the external one does not.
            label += " (oldest review decided)"
        # A page that moved costs a cold one, give or take its timestamps' digits.
        total += poll(label, changed, page_bytes + UNCHANGED_BYTES if changed else UNCHANGED_BYTES)
        whole += changed

    reads = ROUNDS * len(batch.FILTERS)
    print(f"{ROUNDS} polls of {len(reviews)} reviews in pages of {LIMIT}: {reads - whole}/{reads} reads unchanged.")
    for key in QUEUE_REPLIES:
        print(f"  {' '.join(key)}: {total[key]} (cold poll {cold[key]}; {ROUNDS * cold[key]} without tokens)")
    print(f"  hello reply bytes: {total['reply bytes', 'hello']}; commands: {total['commands', 'hello']} hello, "
          f"{total['commands', 'decision_queues']} decision_queues")


def file_review(host, number):
    work = f"task-{number:04}"
    return host.ipc("review_create", review={
        "target": {"kind": "work", "workspace": "fixture", "work": work},
        "summary": f"Review {work} ".ljust(SUMMARY_BYTES, "x"),
        "requested_by": {"kind": "agent"}})["review_item"]["id"]


def check_request_ids(ipc):
    """The request behind a filed review is found by exact id, without its text.

    Read over IPC as `tend review aging` does; the command itself lists only
    results at least a day old, which none filed here can be.
    """
    assert REQUEST_IDS_CAPABILITY in ipc("hello")["capabilities"], f"tendd lacks {REQUEST_IDS_CAPABILITY}"
    filed = ipc("review_create", review={
        "target": {"kind": "request", "request_id": "ordinary-card"},
        "summary": "Result of a request", "requested_by": {"kind": "agent"}})["review_item"]["id"]
    linked = ipc("review_get", id=filed)["review_item"]["target"]["request_id"]

    def read(metadata_only=True, **query):
        answer = ipc("collaboration_list", origin={"pane": "", "console": True}, mailbox="all", scope="all",
                     metadata_only=metadata_only, query={"limit": MAX_REQUEST_IDS, **query})
        return answer, {request["id"]: request for request in answer["collaboration_page"]["requests"]}

    # Both requests are there to be mixed up, with text that could leak.
    _, everything = read(metadata_only=False)
    for card in (linked, "external-card"):
        assert everything[card]["body"] == f"Synthetic {card}?", f"{card} was not seeded with its text"

    unknown = [f"unknown-{number}" for number in range(MAX_REQUEST_IDS)]
    for label, ids, expected in (
            ("one id", [linked], [linked]),
            ("two ids", [linked, "external-card"], ["external-card", linked]),
            ("repeated and unknown ids", [linked, linked, unknown[0]], [linked]),
            ("only unknown ids", unknown, []),
            ("no ids", [], []),
            ("as many ids as allowed", [linked, *unknown[1:]], [linked]),
            ("one id too many", [linked, *unknown], [])):
        answer, found = read(request_ids=ids)
        page = answer["collaboration_page"]
        shown = [request["id"] for request in page["requests"]]
        assert (sorted(shown), page["total"], page["has_more"]) == (expected, len(expected), False), (
            f"{label}: found {shown[:3]}, total {page['total']}, more {page['has_more']}, expected {expected}")
        for card, request in found.items():
            assert request["status"] == "queued", f"{label}: {card} is {request['status']}"
        assert "Synthetic" not in json.dumps(answer), f"{label}: a metadata read carried a request's text"
    print("Requests were found by exact id only, without their text.")


def main():
    tend, tendd = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    # Unwind on termination too, so the daemon and scratch home always go.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    with tempfile.TemporaryDirectory(prefix="dtc-", dir="/tmp") as scratch:
        # The fixture's own relay stays idle; reviews are filed past the meter.
        with batch.running(Path(scratch).resolve() / "traffic", tend, tendd) as (host, _):
            traffic = Traffic()
            path = host.root / "metered.sock"
            metered = SimpleNamespace(root=host.root, sock=path, env={**host.env, "TEND_SOCKET": str(path)})
            with metered_socket(path, host.sock, traffic), \
                    contextlib.closing(MeteredRelay(metered, tend, traffic)) as relay:
                relay.expect_hello()
                run(lambda wanted: relay.batched(LIMIT, wanted), traffic.take,
                    lambda number: file_review(host, number),
                    lambda review: host.ipc("review_dispose", id=review, disposition="returned",
                                            by={"kind": "user"}))
                relay.finish()
                late = [key for key in traffic.take() if key[0] in ("commands", "frames")]
                assert not late, f"Traffic after the last poll: {late}"
            check_request_ids(host.ipc)  # Past the meter, once nothing is counted.


if __name__ == "__main__":
    main()
