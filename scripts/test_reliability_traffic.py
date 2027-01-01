"""Test IPC evidence from synthetic schema-1 reports."""
import json
import unittest
from datetime import datetime, timedelta, timezone

from reliability_traffic import traffic


NOW = datetime(2026, 12, 30, 11, tzinfo=timezone.utc)


def window(end, reads=250, failed=0, samples=200):
    return {
        "start": (end - timedelta(hours=1)).isoformat(),
        "end": end.isoformat(), "coverage": "spanned",
        "counts": {
            "calls": reads + 10, "failed": failed, "queue_reads": reads,
            "boundary_calls": 15 if reads else 0,
            "queue": {
                "calls": reads, "failed": failed,
                "conditional": {"samples": samples, "hits": samples // 2, "unknown_calls": 0},
                "no_outcome_calls": reads - failed - samples,
            },
        },
    }


class TrafficTests(unittest.TestCase):
    def setUp(self):
        self.report = {
            "schema": 1, "generated_at": NOW.isoformat(),
            "ledger": {"recording": True, "last_record_at": "2026-12-30T10:57:15.123456789Z"},
            "current": window(NOW), "baseline": window(NOW - timedelta(hours=1), reads=300),
            "comparisons": [
                {"metric": "queue_reads_per_hour", "verdict": "not_elevated"},
                {"metric": "queue_share", "verdict": "not_elevated"},
                {"metric": "error_share", "verdict": "not_elevated"},
                {"metric": "non_queue_calls_per_hour", "verdict": "insufficient",
                 "reason": "under 100 non-queue calls in a window"},
            ],
        }

    def check(self, status="unknown"):
        result = traffic(self.report, now=NOW)
        self.assertEqual(result["status"], status, result)
        self.assertNotIn("SECRET", json.dumps(result, allow_nan=False))
        return result

    def test_queue_only_ratios_and_counts_for_both_windows(self):
        self.report["current"]["conditional_hit_share"] = 0.99  # includes non-queue calls
        result = self.check("ok")
        self.assertEqual(result["current"]["queue_unchanged_share"], .5)
        self.assertEqual(result["current"]["queue_outcome_coverage"], .8)
        self.assertEqual(result["current"]["boundary_calls"], 15)
        self.assertEqual(result["baseline"]["queue_reads"], 300)
        self.assertAlmostEqual(result["baseline"]["queue_outcome_coverage"], 2 / 3)

    def test_queue_failure_is_a_finding_even_below_error_share_threshold(self):
        self.report["current"] = window(NOW, failed=1)
        current = self.check("problem")["current"]
        self.assertEqual(current["queue_failed"], 1)
        self.assertEqual(current["queue_outcome_coverage"], 200 / 249)

    def test_flat_high_polling_requires_two_hours_of_confirmed_hits(self):
        for key, end in (("current", NOW), ("baseline", NOW - timedelta(hours=1))):
            self.report[key] = window(end, reads=620, samples=615)
            self.report[key]["counts"]["queue"]["conditional"]["hits"] = 615
        self.assertIn("Sustained", self.check("problem")["detail"])
        self.report["baseline"]["counts"]["boundary_calls"] = 16
        self.check("ok")
        self.report["baseline"]["counts"]["boundary_calls"] = 0
        self.report["baseline"]["counts"]["queue"]["conditional"]["hits"] = 608
        self.check("ok")

    def test_unmeasured_reads_are_not_changes(self):
        for key, end, n, hits in (("current", NOW, 919, 903),
                                  ("baseline", NOW - timedelta(hours=1), 753, 753)):
            self.report[key] = window(end, reads=n, samples=hits)
            self.report[key]["counts"]["queue"]["conditional"]["hits"] = hits
        self.check("problem")
        self.report["current"] = window(NOW, reads=919, samples=700)
        self.check("unknown")

    def test_health_verdicts(self):
        for row in self.report["comparisons"]:
            row.update(verdict="elevated", reason="SECRET")
            self.check("problem")
            row["verdict"] = "not_elevated"
        self.report["comparisons"][0]["verdict"] = "insufficient"
        self.check()

    def test_missing_comparison_or_disabled_recording(self):
        self.report["comparisons"].pop()
        self.check()
        self.report["ledger"]["recording"] = False
        self.assertIn("disabled", self.check()["detail"])

    def test_no_samples_or_drop_do_not_prove_improvement(self):
        self.report["current"] = window(NOW, 0, samples=0)
        self.assertIsNone(self.check()["current"]["queue_outcome_coverage"])
        self.report["current"] = window(NOW, samples=0)
        self.assertIsNone(self.check()["current"]["queue_unchanged_share"])
        self.report["current"] = window(NOW, 150, samples=150)
        self.check()

    def test_unavailable_or_incomplete(self):
        self.report["baseline"]["coverage"] = "partial"
        self.check()
        self.report["baseline"].update(coverage="missing", counts=None)
        self.assertIsNone(self.check()["baseline"])
        self.report["current"].update(coverage="missing", counts=None)
        self.assertIsNone(self.check()["current"])

    def test_stale_report_or_last_record(self):
        self.assertEqual(traffic(self.report, now=NOW + timedelta(hours=1))["status"], "unknown")
        for delta in (timedelta(minutes=-11), timedelta(minutes=1)):
            self.report["ledger"]["last_record_at"] = (NOW + delta).isoformat()
            self.check()

    def test_missing_or_malformed_input_is_not_printed(self):
        self.report["current"]["counts"]["queue"]["conditional"]["hits"] = "SECRET"
        self.check()
        for value in (None, {}, {"schema": "SECRET"}, [], False):
            self.report = value
            self.check()


if __name__ == "__main__":
    unittest.main()
