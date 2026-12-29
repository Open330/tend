"""Fleet report regressions. No network or running daemon required."""
import contextlib
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "fleet_check", Path(__file__).with_name("check-fleet-versions.py"))
fleet = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(fleet)


class FleetReportTests(unittest.TestCase):
    def test_inventory_outage_replaces_old_success_and_keeps_explicit_hosts(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "summary"
            out.write_text("stale success")
            with patch.object(fleet.sys, "argv", ["check", "--save", str(out), "required"]), \
                    patch.object(fleet, "run", side_effect=["v1.2.3", OSError()]), \
                    patch.object(fleet, "check", side_effect=lambda h, *_: (True, h or "local")), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(fleet.main(), 1)
            self.assertIn("Fleet inventory  CHECK  unverified\nlocal\nrequired\n", out.read_text())
            self.assertEqual(out.stat().st_mode & 0o077, 0)
            self.assertEqual(list(out.parent.iterdir()), [out])

    def test_disabled_host_is_not_contacted(self):
        inventory = ('[{"local":true},{"local":false,"state":"disabled","ssh_target":"off"},'
                     '{"local":false,"state":"offline","ssh_target":"on"}]')
        asked = []
        with patch.object(fleet.sys, "argv", ["check"]), \
                patch.object(fleet, "run", side_effect=["v1.2.3", inventory]), \
                patch.object(fleet, "check", side_effect=lambda h, *_: (asked.append(h) or True, "")), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(fleet.main(), 0)
        self.assertCountEqual(asked, [None, "on"])

    def test_release_outage_or_mismatch_keeps_audit_without_green_status(self):
        for expected in [None, "1.2.4"]:
            outputs = ["tend 1.2.3", "tendd 1.2.3", '{"running":true,"version":"1.2.3"}']
            with patch.object(fleet, "run", side_effect=outputs), \
                    patch.object(fleet, "audit_host", return_value=(True, True, "holds=4")):
                ok, line = fleet.check(None, expected, True)
                self.assertFalse(ok)
                self.assertIn("CHECK", line)
                self.assertIn("holds=4", line)

    def test_disabled_metrics_are_not_counted_as_zero(self):
        error = fleet.subprocess.CalledProcessError(1, "tend", stderr="agent collaboration is disabled")
        with patch.object(fleet, "run", side_effect=error):
            complete, _, line = fleet.audit_host([])
        self.assertFalse(complete)
        self.assertIn("holds=disabled", line)

    def test_hub_counts_exclude_text_and_distinguish_final_from_due(self):
        import json
        import os
        import sqlite3
        import time
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, XDG_DATA_HOME=directory):
            db = Path(directory) / "tend/dashboard-devices/devices.sqlite3"
            db.parent.mkdir(parents=True)
            with sqlite3.connect(db) as con:
                con.execute("create table device_followups (record text)")
                for final, age in [(True, 900000), (False, 901), (False, 10)]:
                    row = dict(state="unknown", updated_at=int(time.time())-age,
                               text="sensitive", expires_at=int(time.time())+300,
                               outcome=dict(tracked=True, final_read=final))
                    con.execute("insert into device_followups values (?)", (json.dumps(row),))
            con.close()
            ok, review, text = fleet.inspect_installation(None, None, True)
            self.assertFalse(ok)
            self.assertTrue(review)
            self.assertNotIn("sensitive", text)
            self.assertEqual(text, "unknown_watching=2 unknown_finished=1 unknown_retryable=1 unknown_overdue=1")

    def test_changed_daemon_is_flagged_even_when_version_does_not_change(self):
        with patch.object(fleet, "run", return_value='{"tend":"same","tendd":"changed"}'):
            ok, _, result = fleet.inspect_installation("host", {"tend":"same","tendd":"expected"}, False)
            self.assertFalse(ok)
            self.assertEqual(result, "build=changed")
