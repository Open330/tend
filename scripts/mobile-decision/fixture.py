"""Run a phone client against a real controller and relay, dropping the committed reply.

Every reply to the decision is dropped until the client has lost at least
`MIN_DROPS` in a row (its own retries, under one submission key); then it
is closed and reopened, and the check on reopen must find one receipt.
"""
import http.client
import json
import os
from pathlib import Path
import shlex
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from fleet_fixture import Host, executable, wait_for, wait_listening

# Consecutive lost replies before the client is relaunched.
MIN_DROPS = 3


def run(root, tend, tendd, command):
    controller, owner = (Host(root / name, tend, tendd) for name in ("a", "b"))
    token = uuid.uuid4().hex
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print("::add-mask::" + token, flush=True)
    executable(controller.bin / "ssh", "#!/bin/sh\nexec env -i " + shlex.join(
        [f"{k}={v}" for k, v in owner.env.items()
         if k.startswith(("XDG_", "TMUX_", "TEND_")) or k in ("HOME", "PATH", "SHELL")] + [str(tend), "relay", "--stdio"]) + "\n")
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    try:
        owner.start("[collaboration]\nenabled = true\n", "--no-dashboard")
        review = owner.ipc("review_create", review={
            "target": {"kind": "session", "session_id": "remote-fixture"},
            "summary": "Publish the remote decision fixture?",
            "requested_by": {"kind": "agent"},
        })["review_item"]["id"]
        controller.start(f'''[fleet]
enabled = true
[fleet.hosts.build]
ssh = "scratch"
mode = "control"
[dashboard]
enabled = true
bind = "127.0.0.1:{port}"
auth = "token"
token = "{token}"
''')
        wait_for(lambda: any(h["alias"] == "build" and h["state"] == "online"
                             for h in controller.ipc("fleet_snapshot")["fleet"]["hosts"]), "remote relay")
        wait_listening(port, controller.process)
        exercise(owner, port, token, review, command)
    finally:
        controller.close()
        owner.close()


def exercise(owner, port, token, review, command):
    dropped = threading.Event()
    reopened = threading.Event()
    checked = threading.Event()
    lock = threading.Lock()
    submission = None
    # Replies lost in a row before the reopen: decision posts and checks.
    drops = 0
    passed = 0
    failures = []
    timings = {}
    decision_path = f"/api/decisions/reviews/{review}"

    class Proxy(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass  # Requests may contain fixture pairing credentials.

        def request(self):
            # A failed check inside a handler only closes its connection;
            # keep it so the fixture fails after the run.
            try:
                self.handle_request()
            except Exception as error:  # noqa: BLE001
                with lock:
                    failures.append(f"{self.command} {self.path.split('?')[0]}: {error!r}")
                self.close_connection = True

        def handle_request(self):
            nonlocal submission, timings, drops, passed
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            if self.path.startswith("/__fixture/"):
                if self.path == "/__fixture/reopen" and self.command == "POST":
                    assert drops >= MIN_DROPS, f"reopened after {drops} lost replies"
                    reopened.set()
                elif self.path == "/__fixture/timings" and self.command == "POST":
                    timings = json.loads(body)
                elif self.path != "/__fixture/status":
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps({"dropped": dropped.is_set(), "drops": drops}).encode())
                return
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
            try:
                headers = {k: v for k, v in self.headers.items() if k.lower() not in ("connection", "accept-encoding")}
                conn.request(self.command, self.path, body=body, headers=headers)
                response = conn.getresponse()
                data = response.read()
                if self.path == decision_path and self.command == "POST":
                    sent = json.loads(body)
                    receipt = json.loads(data)["receipt"]
                    assert sent["host"] == "build" and sent["disposition"] == "accepted"
                    # A retry under the same key replays the one record.
                    assert receipt["state"] == "recorded", receipt
                    assert receipt["submission"] == sent["submission"]
                    assert submission is None or submission == sent["submission"]
                    assert not reopened.is_set(), "sent again after the reopen"
                    with lock:
                        submission = sent["submission"]
                        drops += 1
                    self.close_connection = True
                    dropped.set()
                    return
                if self.path == "/api/decisions/submissions" and submission:
                    sent = json.loads(body)
                    if sent["id"] == review and sent["host"] == "build" and sent["submission"] == submission:
                        if not reopened.is_set():
                            # Recorded already: this drop loses a true receipt.
                            assert json.loads(data)["receipt"] == {"state": "recorded", "submission": submission}, data
                            with lock:
                                drops += 1
                            self.close_connection = True
                            return
                        assert json.loads(data)["receipt"] == {"state": "recorded", "submission": submission}
                        with lock:
                            passed += 1
                        checked.set()
                try:
                    self.send_response(response.status)
                    for k, v in response.getheaders():
                        if k.lower() not in ("connection", "transfer-encoding", "content-length"):
                            self.send_header(k, v)
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                except (BrokenPipeError, ConnectionResetError):
                    # The browser left (a reload drops what it was loading):
                    # not the server's fault. What matters is checked below.
                    self.close_connection = True
            finally:
                conn.close()

        do_GET = do_POST = request

    with ThreadingHTTPServer(("127.0.0.1", 0), Proxy) as proxy:
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{proxy.server_port}"
        env = dict(os.environ, TEND_SERVER=url, TEND_TOKEN=token,
                   TEST_RUNNER_TEND_SERVER=url, TEST_RUNNER_TEND_TOKEN=token,
                   TEST_RUNNER_TEND_MOBILE_DECISION="1")
        try:
            # A client that failed its own cap still posted its timings:
            # keep that run's report, then fail with the client's error.
            client = subprocess.run(command, env=env)
        finally:
            proxy.shutdown()
    if client.returncode and not timings:
        raise subprocess.CalledProcessError(client.returncode, command)
    assert not failures, f"fixture checks failed in the proxy: {failures}"
    assert dropped.is_set() and reopened.is_set() and checked.is_set(), "missing drop, relaunch, or keyed receipt check"
    assert drops >= MIN_DROPS, f"only {drops} consecutive lost replies"
    db = owner.root / "data/tend/reviews.sqlite3"
    with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as ledger:
        events = ledger.execute("SELECT event FROM review_events WHERE item_id=? ORDER BY rowid", (review,)).fetchall()
    assert events == [("requested",), ("accepted",)], events
    # The iPhone test gates the app's own times: "detail" splits app ready
    # from receipt restore, and "harness" is the test's clock (with XCTest's
    # launch work), reported but not gated. The browser posts only phases.
    detail, harness = timings.pop("detail", None), timings.pop("harness", None)
    if Path(command[0]).name == "xcodebuild":
        assert {"first_ready", "first_card", "relaunch_ready", "relaunch_receipt",
                "terminate_and_reopen"} <= set(detail or {}), detail
        assert {"find", "relaunch_and_receipt", "total"} <= set(harness or {}), harness
    assert set(timings) == {"find", "decide_and_drop", "relaunch_and_receipt"}
    assert all(isinstance(t, (int, float)) and t >= 0 for t in timings.values())
    total = sum(timings.values())
    report = {"seconds": timings, "total": total, "durable_accepts": 1,
              "consecutive_drops": drops, "receipt_checks": passed}
    if detail is not None:
        report.update(app=detail, test_clock=harness)
    print(json.dumps(report), flush=True)
    if out := os.environ.get("TEND_MOBILE_REPORT"):
        Path(out).write_text(json.dumps(report) + "\n")
    if detail is not None and (summary := os.environ.get("GITHUB_STEP_SUMMARY")):
        with open(summary, "a") as out:
            out.write(f"### iPhone lost-reply timings (s), {drops} replies lost in a row\n\n| | seconds |\n|---|---|\n"
                      f"| App: process start → board ready (relaunch) | {detail['relaunch_ready']:.2f} |\n"
                      f"| App: process start → receipt (relaunch) | {detail['relaunch_receipt']:.2f} |\n"
                      f"| Gated relaunch: terminate + reopen + process start → receipt | {timings['relaunch_and_receipt']:.2f} |\n"
                      f"| Gated total, app times (< 60) | {total:.2f} |\n"
                      f"| Test clock: lost reply → receipt found | {harness['relaunch_and_receipt']:.2f} |\n"
                      f"| Excluded harness time (XCTest launch, queries) | {harness['total'] - total:.2f} |\n"
                      f"| Test clock total (cap 150) | {harness['total']:.2f} |\n")
    if client.returncode:
        raise subprocess.CalledProcessError(client.returncode, command)
    assert total < 60, f"interaction took {total:.2f}s"
    # A hung run still fails even when the app's own times are fine.
    if harness is not None:
        assert harness["total"] < 150, f"test clock took {harness['total']:.2f}s"


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="tdm-", dir="/tmp") as tmp:
        run(Path(tmp).resolve(), Path(sys.argv[1]).resolve(strict=True),
            Path(sys.argv[2]).resolve(strict=True), sys.argv[3:])
