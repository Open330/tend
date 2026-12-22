#!/usr/bin/env python3
"""Check `tend health` against synthetic ledgers in a throwaway home.

Usage: reliability-check.py target/debug/tend

No daemon, tmux server or real user data is involved: every run gets an
environment built from scratch and a socket path nothing listens on. It pins
what callers rely on: strict JSON, the schema version and comparisons, exact
counts and verdicts for known load, no private values, and bounded handling of
bad input.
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
IDLE_PER_HOUR = 3600 // IDLE_STEP
METRICS = ["non_queue_calls_per_hour", "error_share", "queue_reads_per_hour", "queue_share"]
COMPARISON_KEYS = {"metric", "verdict", "current", "baseline", "ratio", "reason"}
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


def polling(current, baseline):
    """One coalesced line per hour for nine days, half an hour from any window
    edge: `current` reads each in the last day, `baseline` each before it."""
    rows = []
    for hour in reversed(range(9 * 24)):
        reads, age = current if hour < 24 else baseline, hour * 3600 + 1800
        if reads:
            first = (NOW - dt.timedelta(seconds=age + 240)).isoformat()
            rows.append(call(age, "watch", "decision_queue", first_at=first, coalesced_reads=reads,
                             conditional_samples=reads, conditional_hits=reads // 2))
    return rows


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
        # Off by default, and health judges nothing while it is off.
        self.configure("[collaboration]\nenabled = true\n")
        self.data = self.root / "data/tend"
        self.data.mkdir()

    def configure(self, text):
        (self.root / "config.toml").write_text(text)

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
        self.assertEqual(report["schema"], 1)
        self.assertEqual([item["metric"] for item in report["comparisons"]], METRICS)
        for item in report["comparisons"]:
            self.assertEqual(item.keys(), COMPARISON_KEYS)
            self.assertIn(item["verdict"], ("elevated", "not_elevated", "insufficient"))
            self.assertEqual(item["reason"] is not None, item["verdict"] == "insufficient", item)
        return report

    def comparison(self, report, metric):
        return next(item for item in report["comparisons"] if item["metric"] == metric)

    def test_missing_ledgers_still_give_a_report(self):
        report = self.parse(self.run_health())
        for window in ("current", "baseline"):
            self.assertEqual(report[window]["coverage"], "missing")
            self.assertIsNone(report[window]["counts"])
        self.assertEqual({item["verdict"] for item in report["comparisons"]}, {"insufficient"})

    def test_polling_growth_shows_when_it_already_dominates(self):
        report = self.report(sustained_idle() + polling(200, 80))
        for window, hours, reads in (("current", 24, 200), ("baseline", 168, 80)):
            with self.subTest(window=window):
                got = report[window]
                self.assertEqual(got["coverage"], "spanned")
                self.assertEqual(got["counts"]["queue_reads"], reads * hours)
                self.assertEqual(got["counts"]["calls"], (reads + IDLE_PER_HOUR) * hours)
                self.assertAlmostEqual(got["queue_reads_per_hour"], reads)
                self.assertAlmostEqual(got["queue_share"], reads / (reads + IDLE_PER_HOUR))
                self.assertGreater(got["queue_share"], 0.8)
                self.assertAlmostEqual(got["conditional_hit_share"], 0.5)
        rate = self.comparison(report, "queue_reads_per_hour")
        self.assertEqual(rate["verdict"], "elevated")
        self.assertAlmostEqual(rate["current"], 200)
        self.assertAlmostEqual(rate["baseline"], 80)
        self.assertAlmostEqual(rate["ratio"], 2.5)
        for metric in ("non_queue_calls_per_hour", "error_share", "queue_share"):
            self.assertEqual(self.comparison(report, metric)["verdict"], "not_elevated", metric)

    def test_polling_growth_threshold_and_sparse_windows(self):
        for current, baseline, verdict, ratio in (
                (160, 80, "elevated", 2.0),
                (159, 80, "not_elevated", 159 / 80),
                (4, 1, "insufficient", 4.0),  # 96 reads in the current window
                (200, 0, "insufficient", None)):
            with self.subTest(current=current, baseline=baseline):
                rate = self.comparison(self.report(sustained_idle() + polling(current, baseline)),
                                       "queue_reads_per_hour")
                self.assertEqual(rate["verdict"], verdict)
                if ratio is None:
                    self.assertIsNone(rate["ratio"])
                else:
                    self.assertAlmostEqual(rate["ratio"], ratio)

    def test_disabled_collaboration_is_never_judged(self):
        rows = sustained_idle() + polling(200, 80)
        # The control: this surge is a signal while collaboration is on.
        enabled = self.report(rows)
        self.assertIs(enabled["ledger"]["recording"], True)
        self.assertEqual(self.comparison(enabled, "queue_reads_per_hour")["verdict"], "elevated")
        for name, config in (("default", ""), ("explicit", "[collaboration]\nenabled = false\n")):
            with self.subTest(config=name):
                self.configure(config)
                report = self.report(rows)
                self.assertIs(report["ledger"]["recording"], False)
                for item in report["comparisons"]:
                    self.assertEqual(item["verdict"], "insufficient", item)
                    self.assertEqual(item["reason"], "collaboration is disabled in this config")
                # The retained surge is still reported, only not judged.
                self.assertEqual(report["current"]["counts"]["queue_reads"], 200 * 24)
                self.assertAlmostEqual(self.comparison(report, "queue_reads_per_hour")["ratio"], 2.5)

    def test_burst_and_errors_show_against_sustained_idle(self):
        idle_rows = sustained_idle()
        idle = self.report(idle_rows)
        noise = changed(idle, self.report(idle_rows))  # e.g. a measured run time
        busy = self.report(idle_rows + burst())
        self.assertTrue(changed(idle, busy) - noise, "a burst left the report unchanged")
        # Same calls at the same times: only their outcome differs.
        failing = self.report(idle_rows + burst(ok=False, error=f"unknown request {MARK}"))
        self.assertTrue(changed(busy, failing) - noise, "failures left the report unchanged")
        for report, extra, failed in ((idle, 0, 0), (busy, BURST_CALLS, 0), (failing, BURST_CALLS, BURST_CALLS)):
            counts = report["current"]["counts"]
            self.assertEqual((counts["calls"], counts["failed"]), (24 * IDLE_PER_HOUR + extra, failed))
        self.assertEqual(self.comparison(busy, "non_queue_calls_per_hour")["verdict"], "elevated")
        self.assertEqual(self.comparison(busy, "error_share")["verdict"], "not_elevated")
        self.assertEqual(self.comparison(failing, "error_share")["verdict"], "elevated")

    def test_damaged_lines_and_prompts_do_not_break_or_leak(self):
        (self.data / "prompts.ndjson").write_text(json.dumps({
            "v": 1, "kind": "claude_code", "session_id": f"{MARK}-session", "pane": "%1",
            "cwd": f"/home/{MARK}", "prompt": f"{MARK} prompt", "at": NOW.isoformat()}) + "\n")
        # A live writer can leave an incomplete last line.
        impossible = call(1800, "watch", "decision_queue", ok=False, coalesced_reads=5000)
        report = self.report(burst() + [impossible], tail=f'not json {MARK}\n{{"at":"{MARK}')
        self.assertEqual(report["ledger"]["malformed_lines"], 2)
        self.assertEqual(report["ledger"]["incomplete_last_lines"], 1)
        self.assertEqual(report["current"]["counts"]["calls"], BURST_CALLS)
        self.assertEqual(report["current"]["counts"]["queue_reads"], 0)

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
