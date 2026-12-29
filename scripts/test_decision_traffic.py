"""The decision traffic gate must fail on each regression it exists to catch.

No daemon here: `decision-traffic-check.py` runs the same workload over real ones.
"""
import collections
import contextlib
import hashlib
import importlib
import io
import json
from pathlib import Path
import socket
import socketserver
import tempfile
import threading
import unittest

check = importlib.import_module("decision-traffic-check")


class FakeQueue:
    """A queue answering polls in memory, with at most one fault."""

    def __init__(self, fault=None):
        self.fault = fault
        self.reviews = []
        self.traffic = collections.Counter()

    def file(self, number):
        self.reviews.append(f"review-{number}")
        return self.reviews[-1]

    def decide(self, review):
        self.reviews.remove(review)

    def take(self):
        taken, self.traffic = self.traffic, collections.Counter()
        return taken

    def answer(self, external, held):
        ids = ["external-card"] if external == "only" else ["ordinary-card", *self.reviews]
        summary = "s" * check.SUMMARY_BYTES * (10 if self.fault == "heavy cards" else 1)
        queue = {"items": [{"id": card, "summary": summary} for card in ids[:check.LIMIT]],
                 "truncated": len(ids) > check.LIMIT and self.fault != "lost truncation"}
        token = "dq1:" + hashlib.sha256(json.dumps(queue).encode()).hexdigest()[:32]
        if held and self.fault == "stale":
            token = held
        if held == token and self.fault != "ignored token":
            return {"decision_queue_token": token, "decision_queue_unchanged": True}
        return {"decision_queue_token": token, "decision_queue": queue}

    def read(self, wanted):
        answers = [self.answer(external, held) for external, held in wanted]
        size = len(json.dumps(answers))
        if self.fault == "chatty unchanged" and size < check.UNCHANGED_BYTES:
            size += check.UNCHANGED_BYTES
        kind, times = ("decision_queue", 3) if self.fault == "unbatched" else ("decision_queues", 1)
        self.traffic.update({
            ("commands", "hello"): times, ("request bytes", "hello"): 50, ("reply bytes", "hello"): 5000,
            ("commands", kind): times, ("request bytes", kind): 500, ("reply bytes", kind): size,
            ("frames", "decision_queues"): 1, ("frame bytes", "decision_queues"): size,
            # A subscription's keepalives come by the clock.
            ("reply bytes", "decision_subscribe"): 10**6})
        if self.fault == "extra command":
            self.traffic["commands", "snapshot"] += 1
        return answers


class BudgetTests(unittest.TestCase):
    def poll(self, fault=None):
        queue, out = FakeQueue(fault), io.StringIO()
        with contextlib.redirect_stdout(out):
            check.run(queue.read, queue.take, queue.file, queue.decide)
        return out.getvalue()

    def test_a_healthy_workload_is_mostly_unchanged_and_passes(self):
        self.assertIn("168/180 reads unchanged", self.poll())

    def test_each_regression_fails_the_gate(self):
        for fault, message in {
            "ignored token": "Poll 1: 3 whole pages sent, expected 0",
            "stale": r"Poll 10 \(oldest review decided\): the hide page is wrong or stale",
            "lost truncation": "The cold poll: the hide page is wrong or stale",
            "heavy cards": "The cold poll broke its traffic budget: reply bytes decision_queues",
            "chatty unchanged": "Poll 1 broke its traffic budget: reply bytes decision_queues",
            "unbatched": "commands decision_queue: 3, expected 0",
            "extra command": "commands snapshot: 1, expected 0",
        }.items():
            with self.subTest(fault=fault), self.assertRaisesRegex(AssertionError, message):
                self.poll(fault)

    def test_unchanged_must_name_the_held_token(self):
        for held, answer in [
            (None, {"decision_queue_token": "a"}),
            ("a", {"decision_queue_token": "b"}),
            ("a", {"decision_queue_token": "a", "decision_queue": {}}),
        ]:
            with self.subTest(held=held, answer=answer):
                console = check.Console()
                console.pages = {name: {"decision_queue_token": held} for name in check.batch.FILTERS}
                with self.assertRaisesRegex(AssertionError, "bad unchanged answer"):
                    console.take([dict(answer, decision_queue_unchanged=True)] * 3)


class RequestIdsTests(unittest.TestCase):
    def check(self, fault=None):
        def ipc(kind, **body):
            if kind == "hello":
                return {"capabilities": [] if fault == "no capability" else [check.REQUEST_IDS_CAPABILITY]}
            if kind != "collaboration_list":
                return {"review_item": {"id": "review", "target": {"request_id": "ordinary-card"}}}
            ids = body["query"].get("request_ids")
            if fault == "filter ignored" or (fault == "empty is no filter" and ids == []):
                ids = None
            elif ids and len(ids) > check.MAX_REQUEST_IDS and fault != "unbounded":
                ids = []
            hidden = body["metadata_only"] and fault != "text leaked"
            rows = [{"id": card, "status": "queued", "body": "" if hidden else f"Synthetic {card}?"}
                    for card in ("external-card", "ordinary-card") if ids is None or card in ids]
            total = 2 if fault == "unfiltered total" else len(rows)
            return {"collaboration_page": {"requests": rows, "total": total, "has_more": False}}

        with contextlib.redirect_stdout(io.StringIO()):
            check.check_request_ids(ipc)

    def test_an_exact_bounded_filter_passes_and_each_fault_fails(self):
        self.check()
        for fault, message in {
            "no capability": "tendd lacks collaboration_request_ids_v1",
            "filter ignored": "^one id: found",
            "unfiltered total": "^one id: found .* total 2",
            "text leaked": "^one id: a metadata read carried",
            "empty is no filter": "^no ids: found",
            "unbounded": "^one id too many: found",
        }.items():
            with self.subTest(fault=fault), self.assertRaisesRegex(AssertionError, message):
                self.check(fault)


class MeterTests(unittest.TestCase):
    def test_the_meter_counts_exact_bytes_and_changes_none(self):
        class Daemon(socketserver.StreamRequestHandler):
            def handle(self):
                for line in self.rfile:
                    self.wfile.write(b"re:" + line)

        requests = [b'{"kind":"hello"}\n', b'{"kind": "decision_queues", "pad": "\xed\x95\x9c"}\n', b"not json\n"]
        kinds = ["hello", "decision_queues", None]
        with tempfile.TemporaryDirectory(dir="/tmp") as directory:
            daemon_path, path = Path(directory) / "d.sock", Path(directory) / "m.sock"
            traffic = check.Traffic()
            with socketserver.ThreadingUnixStreamServer(str(daemon_path), Daemon) as daemon:
                serving = threading.Thread(target=daemon.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
                serving.start()
                try:
                    with check.metered_socket(path, daemon_path, traffic):
                        with socket.socket(socket.AF_UNIX) as client:
                            client.settimeout(10)
                            client.connect(str(path))
                            with client.makefile("rb") as replies:
                                for request in requests:
                                    client.sendall(request)
                                    self.assertEqual(replies.readline(), b"re:" + request)
                                client.shutdown(socket.SHUT_WR)
                                self.assertEqual(replies.read(), b"")
                    with socket.socket(socket.AF_UNIX) as late, self.assertRaises(ConnectionRefusedError):
                        late.connect(str(path))
                finally:
                    daemon.shutdown()
                    serving.join()
        expected = collections.Counter()
        for kind, request in zip(kinds, requests, strict=True):
            expected.update({("commands", kind): 1, ("request bytes", kind): len(request),
                             ("reply bytes", kind): len(request) + 3})
        self.assertEqual(traffic.take(), expected)
        self.assertEqual(traffic.take(), collections.Counter())


if __name__ == "__main__":
    unittest.main()
