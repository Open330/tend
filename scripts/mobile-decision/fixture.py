"""Run a phone client against a real controller and relay, dropping the committed reply."""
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
from fleet_fixture import Host, executable, wait_for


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
        exercise(owner, port, token, review, command)
    finally:
        controller.close()
        owner.close()


def exercise(owner, port, token, review, command):
    dropped = threading.Event()
    reopened = threading.Event()
    checked = threading.Event()
    submission = None
    timings = {}
    decision_path = f"/api/decisions/reviews/{review}"

    class Proxy(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass  # Requests may contain fixture pairing credentials.

        def request(self):
            nonlocal submission, timings
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            if self.path.startswith("/__fixture/"):
                if self.path == "/__fixture/reopen" and self.command == "POST":
                    assert dropped.is_set()
                    reopened.set()
                elif self.path == "/__fixture/timings" and self.command == "POST":
                    timings = json.loads(body)
                elif self.path != "/__fixture/status":
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps({"dropped": dropped.is_set()}).encode())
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
                    assert receipt["state"] == "recorded" and receipt["submission"] == sent["submission"]
                    assert submission is None or submission == sent["submission"]
                    submission = sent["submission"]
                    self.close_connection = True
                    dropped.set()
                    return
                if self.path == "/api/decisions/submissions" and submission:
                    sent = json.loads(body)
                    if sent["id"] == review and sent["host"] == "build" and sent["submission"] == submission:
                        if not reopened.is_set():
                            self.close_connection = True
                            return
                        assert json.loads(data)["receipt"] == {"state": "recorded", "submission": submission}
                        checked.set()
                self.send_response(response.status)
                for k, v in response.getheaders():
                    if k.lower() not in ("connection", "transfer-encoding", "content-length"):
                        self.send_header(k, v)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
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
            subprocess.run(command, env=env, check=True)
        finally:
            proxy.shutdown()
    assert dropped.is_set() and reopened.is_set() and checked.is_set(), "missing drop, relaunch, or keyed receipt check"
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
    report = {"seconds": timings, "total": total, "durable_accepts": 1}
    if detail is not None:
        report.update(app=detail, test_clock=harness)
    print(json.dumps(report), flush=True)
    if detail is not None and (summary := os.environ.get("GITHUB_STEP_SUMMARY")):
        with open(summary, "a") as out:
            out.write("### iPhone lost-reply timings (s)\n\n| | seconds |\n|---|---|\n"
                      f"| App: process start → board ready (relaunch) | {detail['relaunch_ready']:.2f} |\n"
                      f"| App: process start → receipt (relaunch) | {detail['relaunch_receipt']:.2f} |\n"
                      f"| Gated relaunch: terminate + reopen + process start → receipt | {timings['relaunch_and_receipt']:.2f} |\n"
                      f"| Gated total, app times (< 60) | {total:.2f} |\n"
                      f"| Test clock: lost reply → receipt found | {harness['relaunch_and_receipt']:.2f} |\n"
                      f"| Excluded harness time (XCTest launch, queries) | {harness['total'] - total:.2f} |\n"
                      f"| Test clock total (cap 150) | {harness['total']:.2f} |\n")
    assert total < 60, f"interaction took {total:.2f}s"
    # A hung run still fails even when the app's own times are fine.
    if harness is not None:
        assert harness["total"] < 150, f"test clock took {harness['total']:.2f}s"


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="tdm-", dir="/tmp") as tmp:
        run(Path(tmp).resolve(), Path(sys.argv[1]).resolve(strict=True),
            Path(sys.argv[2]).resolve(strict=True), sys.argv[3:])
