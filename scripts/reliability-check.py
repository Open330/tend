#!/usr/bin/env python3
"""Check `tend health` against synthetic ledgers in a throwaway home.

Usage: reliability-check.py target/debug/tend

No daemon, tmux server or real user data is involved: every run gets an
environment built from scratch and a socket path nothing listens on. The
report's schema is not pinned, only what callers rely on: strict JSON, no
private values, bounded handling of bad input, and a report that reacts to
load and to failures.
"""
import datetime as dt
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

TEND = None
NOW = dt.datetime.now(dt.timezone.utc)
MARK = "PRIVATE-c41f"  # In every fixture value a health report must not repeat.
IDLE_STEP = 300
BURST_CALLS = 600
TIMESTAMP = re.compile(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d")
BAD_DURATIONS = ("", "0h", "-1h", "24", "24x", "h", "soon", "9223372036854775807d")


def call(age_seconds, client, operation, **fields):
    """One schema-valid collaboration-audit line, `age_seconds` before NOW."""
    return {"v": 1, "at": (NOW - dt.timedelta(seconds=age_seconds)).isoformat(),
            "operation": operation,
            "actor": {"client_kind": client, "caller_pid": 1, "origin_match": "matched",
                      "executable": f"/home/{MARK}/bin/tend"},
            "represented_origin": {"pane": "%1", "socket": f"/tmp/{MARK}.sock"},
            "represented_session_id": f"{MARK}-session", "represented_session_name": f"{MARK}-name",
            "target": f"{MARK}-target", "request_id": f"{MARK}-request",
            "request_bytes": 100, "response_bytes": 200, "elapsed_us": 1000, "ok": True, **fields}


def sustained_idle():
    """One quiet badge read every five minutes for nine days, oldest first.

    The half-step offset keeps every row 150 s away from a window edge.
    """
    ages = range(IDLE_STEP // 2, 9 * 86400, IDLE_STEP)
    return [call(age, "watch", "counts") for age in reversed(ages)]


def burst(**fields):
    """Ten calls a second for one minute, an hour ago."""
    return [call(3600 - index / 10, "mcp", "send", **fields) for index in range(BURST_CALLS)]


def leaves(value, path=()):
    """Every scalar by path, with timestamps masked: they differ on each run."""
    if isinstance(value, dict):
        items = value.items()
    elif isinstance(value, list):
        items = enumerate(value)
    else:
        masked = isinstance(value, str) and TIMESTAMP.match(value)
        return {path: "<time>" if masked else value}
    return {key: leaf for name, child in items for key, leaf in leaves(child, path + (name,)).items()}


def changed(left, right):
    left, right, missing = leaves(left), leaves(right), object()
    return {path for path in left.keys() | right.keys()
            if left.get(path, missing) != right.get(path, missing)}


def reject_constant(name):
    raise ValueError(f"{name} is not JSON")


class HealthTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="tend-health-")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.socket = self.root / "absent.sock"
        self.env = {"HOME": str(self.root), "PATH": str(self.root / "bin"), "LANG": "C.UTF-8", "TZ": "UTC",
                    "TEND_SOCKET": str(self.socket), "TEND_CONFIG": str(self.root / "config.toml")}
        for key, name in (("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"),
                          ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache"),
                          ("XDG_RUNTIME_DIR", "runtime"), ("TMUX_TMPDIR", "tmux"), ("TMPDIR", "tmp")):
            (self.root / name).mkdir(mode=0o700)
            self.env[key] = str(self.root / name)
        (self.root / "config.toml").write_text("")
        self.data = self.root / "data/tend"
        self.data.mkdir()

    def run_health(self, since="24h", compare="7d"):
        result = subprocess.run([TEND, "health", f"--since={since}", f"--compare={compare}", "--json"],
                                env=self.env, cwd=self.root, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=30)
        self.assertNotIn("panicked", result.stderr)
        self.assertNotIn(MARK, result.stdout + result.stderr, "private fixture value in the output")
        self.assertFalse(self.socket.exists(), "a read-only report started a daemon")
        return result

    def report(self, rows, tail=""):
        """Seed the ledger, split over its rotated generation, and read it."""
        split = NOW - dt.timedelta(days=1)
        old = [row for row in rows if dt.datetime.fromisoformat(row["at"]) < split]
        live = [row for row in rows if dt.datetime.fromisoformat(row["at"]) >= split]
        ledger = self.data / "collaboration-audit.ndjson"
        files = {ledger.with_name(ledger.name + ".1"): "".join(json.dumps(row) + "\n" for row in old),
                 ledger: "".join(json.dumps(row) + "\n" for row in live) + tail}
        for path, text in files.items():
            path.write_text(text)
        report = self.parse(self.run_health())
        for path, text in files.items():
            self.assertEqual(path.read_text(), text, "health must not change the ledger")
        return report

    def parse(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout, parse_constant=reject_constant)
        self.assertIsInstance(report, dict)
        self.assertTrue(report)
        return report

    def test_missing_ledgers_still_give_a_report(self):
        self.parse(self.run_health())

    def test_burst_and_errors_show_against_sustained_idle(self):
        idle_rows = sustained_idle()
        idle = self.report(idle_rows)
        noise = changed(idle, self.report(idle_rows))  # e.g. a measured run time
        busy = self.report(idle_rows + burst())
        self.assertTrue(changed(idle, busy) - noise, "a burst left the report unchanged")
        # Same calls at the same times: only their outcome differs.
        failing = self.report(idle_rows + burst(ok=False, error=f"unknown request {MARK}"))
        self.assertTrue(changed(busy, failing) - noise, "failures left the report unchanged")

    def test_damaged_lines_and_prompts_do_not_break_or_leak(self):
        (self.data / "prompts.ndjson").write_text(json.dumps({
            "v": 1, "kind": "claude_code", "session_id": f"{MARK}-session", "pane": "%1",
            "cwd": f"/home/{MARK}", "prompt": f"{MARK} prompt", "at": NOW.isoformat()}) + "\n")
        # A live writer can leave an incomplete last line.
        self.report(burst(), tail=f'not json {MARK}\n{{"at":"{MARK}')

    def test_invalid_durations_fail_cleanly(self):
        for option in ("since", "compare"):
            for value in BAD_DURATIONS:
                with self.subTest(option=option, value=value):
                    result = self.run_health(**{option: value})
                    self.assertGreater(result.returncode, 0)
                    self.assertEqual(result.stdout, "")
                    self.assertTrue(result.stderr.strip(), "no explanation on stderr")
                    # Without this, a build lacking `health` would pass here.
                    self.assertNotIn("unrecognized subcommand", result.stderr)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: reliability-check.py TEND_BINARY")
    TEND = str(Path(sys.argv.pop()).resolve(strict=True))
    unittest.main()
