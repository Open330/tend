"""Offline checks using the JSON shapes of review aging and backlog --plan."""
import json
from pathlib import Path
import subprocess
import sys
import unittest

from reliability_queue import _lifecycle, queue_checks


class QueueTests(unittest.TestCase):
    def setUp(self):
        self.life = dict(old_results=3, findings=[], no_evidence_ids=[], patch_incomplete_ids=[])
        self.aging = dict(days=7, complete=True, truncated=False, unavailable=[], lifecycle=self.life)
        self.backlog = dict(older_than_secs=604800, liveness_checked=True,
                            claims={"items": [], "more": False}, plan=[])

    def claim(self, category, *ids):
        self.backlog["claims"]["items"].extend(dict(id=i) for i in ids)
        self.backlog["plan"].append(dict(section="claims", category=category,
                                         delivery="may_have_run", ids=list(ids)))

    def test_independent_sources(self):
        self.claim("interrupted", "a")
        checks = queue_checks({}, self.backlog)
        self.assertEqual(checks["lifecycle"]["status"], "unknown")
        self.assertEqual(checks["recovery"]["status"], "problem")
        checks = queue_checks(self.aging, {})
        self.assertEqual(checks["lifecycle"]["status"], "ok")
        self.assertEqual(checks["recovery"]["status"], "unknown")

    def test_review_counts_are_not_request_counts_or_decisions(self):
        links = [dict(review_id=i, request_id="original") for i in ("one", "two")]
        self.aging["originals"] = dict(requests=1, results=2,
                                       groups=[dict(status="completed", count=2, results=links)])
        result = queue_checks(self.aging, {})["lifecycle"]
        self.assertEqual(result["completed_original_pending_reviews"], 2)
        self.assertEqual(result["old_reviews"], 3)
        self.assertEqual(result["status"], "ok")
        self.aging["originals"]["groups"][0]["status"] = "over_limit"
        result = queue_checks(self.aging, {})["lifecycle"]
        self.assertEqual(result["completed_original_pending_reviews"], 0)
        self.assertEqual(result["unknown_original_reviews"], 2)
        self.assertEqual(result["status"], "unknown")

    def test_deduplicate_each_measure_and_never_leak_ids(self):
        self.life.update(no_evidence_ids=["private"], patch_incomplete_ids=["private"],
                         findings=[dict(relation="duplicate_candidate", ids=["private", "young"]),
                                   dict(relation="duplicate_candidate", ids=["young", "private"]),
                                   dict(relation="later_run_filed", ids=["private"])])
        self.claim("binding_unavailable", "private")
        self.backlog["plan"][0]["recovery_state"] = "closed"
        self.claim("recipient_unregistered", "other")
        self.backlog["plan"].append(dict(section="reviews", ids=["private"]))
        checks = queue_checks(self.aging, self.backlog)
        self.assertNotIn("private", json.dumps(checks))
        life = checks["lifecycle"]
        self.assertEqual(life["status"], "unknown")
        for field in ("duplicate_candidate_sets", "reviews_with_later_run",
                      "reviews_without_evidence", "incomplete_patches"):
            self.assertEqual(life[field], 1)
        recovery = checks["recovery"]
        self.assertEqual(recovery["status"], "problem")
        self.assertEqual(recovery["interrupted_claims"], 1)
        self.assertEqual(recovery["recipient_unverified"], 1)
        self.assertEqual(recovery["flagged_claims"], 2)
        self.assertEqual(recovery["may_have_run"], 2)

    def test_completed_batches_are_disjoint_local_and_evidence_based(self):
        ids = ["patch", "missing", "later", "copy", "review"]
        results = [dict(review_id=i, request_id="private") for i in ids]
        self.aging["originals"] = dict(requests=2, results=6, groups=[
            dict(status="completed", count=5, results=results),
            dict(status="claimed", count=1, results=[dict(review_id="busy", request_id="active")]),
        ])
        self.life.update(old_results=6, no_evidence_ids=["patch", "missing"],
                         patch_incomplete_ids=["patch"], findings=[
                             dict(relation="duplicate_candidate", ids=["later", "copy", "young"]),
                             dict(relation="later_run_filed", ids=["missing", "later"])])
        summary = queue_checks(self.aging, {})["lifecycle"]
        self.assertNotIn("private", json.dumps(summary))
        self.assertEqual(summary["completed_original_steps"], {
            "inspect_incomplete_patch": 1, "locate_evidence": 1, "compare_later_run": 1,
            "compare_duplicates": 1, "inspect_evidence": 1})
        preview = _lifecycle(self.aging, preview=True)
        self.assertEqual(preview["pending_reviews"], 5)
        self.assertEqual([row for rows in preview["batches"].values() for row in rows], results)
        self.aging["truncated"] = True
        self.assertTrue(_lifecycle(self.aging, preview=True)["partial"])
        results[-1] = results[0]
        with self.assertRaises(ValueError):
            _lifecycle(self.aging, preview=True)

    def test_age_alone_does_not_make_an_incident(self):
        self.claim("waiting", "old")
        both = queue_checks(self.aging, self.backlog)
        self.assertEqual([check["status"] for check in both.values()], ["ok", "ok"])
        self.assertEqual(both["recovery"]["flagged_claims"], 0)

    def test_local_preview_does_not_pass_missing_or_partial_input(self):
        script = Path(__file__).with_name("reliability_queue.py")
        for data, code in [("private", 3), (json.dumps(self.aging), 0),
                           (json.dumps(dict(self.aging, complete=False)), 3)]:
            result = subprocess.run([sys.executable, script, "--preview-completed"],
                                    input=data, text=True, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, code)
            self.assertNotIn("private", result.stdout + result.stderr)
            if data == "private":
                self.assertEqual(result.stdout, "")
            else:
                self.assertEqual(json.loads(result.stdout)["partial"], code == 3)

    def test_partial_reports_do_not_hide_known_problems_or_claim_success(self):
        self.aging["complete"] = False
        self.backlog["claims"]["more"] = True
        both = queue_checks(self.aging, self.backlog)
        self.assertEqual([check["status"] for check in both.values()], ["unknown", "unknown"])
        self.claim("recipient_not_tracked", "old")
        recovery = queue_checks({}, self.backlog)["recovery"]
        self.assertEqual(recovery["status"], "problem")
        self.assertTrue(recovery["partial"])

    def test_missing_delivery_and_liveness_are_not_healthy(self):
        self.claim("waiting", "old")
        for change in (dict(liveness_checked=False), dict(plan=[]),
                       dict(plan=[dict(section="claims", category="waiting", ids=["old"])])):
            result = queue_checks({}, {**self.backlog, **change})
            self.assertEqual(result["recovery"]["status"], "unknown")

    def test_invalid_nested_data_is_not_echoed_or_treated_as_zero(self):
        self.life["findings"] = "secret"
        self.backlog["claims"]["items"] = {"secret": "body"}
        result = queue_checks(self.aging, self.backlog)
        self.assertNotIn("secret", json.dumps(result))
        self.assertTrue(all(check["status"] == "unknown" for check in result.values()))
        self.backlog.update(critical="secret", claims={"items": [], "more": False})
        self.assertNotIn("secret", json.dumps(queue_checks({}, self.backlog)))


if __name__ == "__main__":
    unittest.main()
