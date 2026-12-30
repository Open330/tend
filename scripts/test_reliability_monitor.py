"""Freshness and provenance checks against private, synthetic readiness files."""
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import tempfile
import unittest

from reliability_monitor import MAX_BYTES, monitor


NOW = datetime(2026, 12, 30, 7, 0, tzinfo=timezone.utc)
SECRET = "sensitive-value"


def scan():
    checks = {name: {"status": "ok", "detail": SECRET}
              for name in ("cli", "daemon", "fleet", "dashboard", "notifier", "traffic")}
    checks["fleet"]["hosts"] = [{"alias": SECRET, "state": "online", "coverage": "complete"}]
    return {"schema": 1, "checked_at": NOW.isoformat(), "status": "ok", "checks": checks}


class MonitorTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / SECRET

    def result(self, data=None, expected=()):
        if data is not None:
            self.path.write_text(json.dumps(data), encoding="utf-8")
        evidence = monitor(self.path, 900, list(expected), now=NOW)
        self.assertNotIn(SECRET, json.dumps(evidence))
        return evidence

    def test_missing_scan_is_a_problem_and_is_not_created(self):
        self.assertEqual(self.result()["status"], "problem")
        self.assertFalse(self.path.exists())

    def test_uses_recorded_time_regardless_of_file_modification_time(self):
        report = scan()
        for age, expected in ((-1, "problem"), (0, "ok"), (900, "ok"), (901, "problem")):
            with self.subTest(age=age):
                report["checked_at"] = (NOW - timedelta(seconds=age)).isoformat()
                evidence = self.result(report)
                self.assertEqual(evidence["status"], expected)
                if age >= 0:
                    self.assertEqual(evidence["age_seconds"], age)
                self.assertEqual(json.loads(self.path.read_text()), report)

    def test_accepts_utc_and_explicit_offsets(self):
        for stamp in ("2026-12-30T07:00:00Z", "2026-12-30T16:00:00+09:00"):
            self.assertEqual(self.result(dict(scan(), checked_at=stamp))["age_seconds"], 0)

    def test_fresh_missing_host_finding_proves_monitor_ran(self):
        report = scan()
        fleet = report["checks"]["fleet"]
        report["status"] = fleet["status"] = "problem"
        fleet["hosts"][0].update(state="missing", coverage="unknown")
        self.assertEqual(self.result(report, [SECRET])["status"], "ok")
        gap = self.result(report, ["other", "other"])
        self.assertEqual(gap["status"], "unknown")
        self.assertEqual(gap["unrecorded_hosts"], 1)

    def test_daemon_down_report_does_not_claim_host_visibility(self):
        report = scan()
        report["status"] = report["checks"]["daemon"]["status"] = "problem"
        report["checks"]["fleet"] = {"status": "unknown", "detail": SECRET}
        self.assertEqual(self.result(report)["status"], "ok")
        self.assertEqual(self.result(report, [SECRET])["status"], "unknown")

    def test_partial_or_unrecognised_scans_never_pass(self):
        partial = scan()
        del partial["checks"]["notifier"]
        malformed = scan()
        malformed["checks"]["fleet"]["hosts"] = [{}]
        for report in (partial, malformed, {}, [], dict(scan(), schema=True),
                       dict(scan(), schema=2), dict(scan(), status="problem"),
                       dict(scan(), checked_at="2026-12-30T07:00:00")):
            self.assertEqual(self.result(report)["status"], "unknown")

    def test_unreadable_or_oversized_never_pass(self):
        for raw in (b"\xff", b"{", json.dumps(scan()).encode() + b" " * MAX_BYTES):
            self.path.write_bytes(raw)
            self.assertEqual(self.result()["status"], "unknown")
        self.path.unlink()
        self.path.mkdir()
        self.assertEqual(self.result()["status"], "unknown")

    @unittest.skipUnless(hasattr(os, "mkfifo"), "requires a POSIX FIFO")
    def test_pipe_needs_no_writer(self):
        os.mkfifo(self.path)
        self.assertEqual(self.result()["status"], "unknown")


if __name__ == "__main__":
    unittest.main()
