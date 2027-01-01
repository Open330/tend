"""CLI evidence composition. No live probes or writes."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "evidence", Path(__file__).with_name("reliability-evidence.py"))
cli = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cli)
SECRET = "sensitive-alias"


def row(status="ok"):
    return {"status": status, "detail": "fixed detail"}


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.helper = {"schema": 1, "status": "ok", "checks": {
            name: {"status": "ok", "detail": SECRET} for name in cli.LIVE}}
        self.bad = None
        for name in ("monitor", "traffic", "build"):
            self.start(patch.object(cli, name, return_value=row()))
        self.start(patch.object(cli, "queue_checks", return_value={"lifecycle": row(), "recovery": row()}))
        self.start(patch.object(cli.subprocess, "run", side_effect=self.fake))

    def start(self, mock):
        mock.start()
        self.addCleanup(mock.stop)

    def fake(self, command, **kw):
        self.calls.append(command)
        self.assertEqual(kw["stderr"], subprocess.DEVNULL)
        self.assertEqual(kw["stdin"], subprocess.DEVNULL)
        if self.bad in command:
            raise subprocess.TimeoutExpired(command, 2, stderr=SECRET)
        if "--critical" in command:
            section = {"items": [], "more": False}
            return subprocess.CompletedProcess(command, 0, json.dumps(
                {"critical": True, "claims": section, "queued": section}))
        if command[0] == "tend":
            return subprocess.CompletedProcess(command, 0, json.dumps({"private": SECRET}))
        return subprocess.CompletedProcess(
            command, cli.CODES[self.helper["status"]], json.dumps(self.helper))

    def run_cli(self, *args):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            code = cli.main(list(args))
        self.assertNotIn(SECRET, output.getvalue())
        return code, output.getvalue()

    def test_checks_once_without_writing_or_leaking(self):
        code, output = self.run_cli("--expect-host", SECRET, "--expect-host", SECRET,
                                    "--json", "--snapshot", "old.json", "--max-age", "432")
        self.assertEqual(code, 0)
        cli.monitor.assert_called_once_with(Path("old.json"), 432, [SECRET])
        self.assertEqual(self.calls[0].count("--expect-host=" + SECRET), 1)
        self.assertNotIn("--save", self.calls[0])
        self.assertEqual([c[1:-1] for c in self.calls[1:]], [
            ["review", "aging"], ["review", "backlog", "--older-than", "7d", "--limit", "100", "--plan"],
            ["review", "backlog", "--critical"],
            ["health", "--since", "1h", "--compare", "1h"], ["daemon", "status"]])
        self.assertEqual(len(json.loads(output)["checks"]), 11)

    def test_held_queue_is_checked_even_without_claims(self):
        report = {"critical": True, "claims": {"items": [], "more": False},
                  "queued": {"items": [{"id": SECRET}], "more": False}}
        result = cli.critical_recoveries(report)
        self.assertEqual(result["status"], "problem")
        self.assertNotIn(SECRET, json.dumps(result))
        report["queued"] = {"items": [], "more": True}
        self.assertEqual(cli.critical_recoveries(report)["status"], "unknown")

    def test_unknown_aging_keeps_recovery_and_live_problems_come_first(self):
        self.bad = "aging"
        self.helper["status"] = "problem"
        checks = self.helper["checks"]
        checks["fleet"].update(status="problem", hosts=[
            {"alias": SECRET, "state": "missing"}, {"coverage": "partial"}])
        checks["notifier"].update(status="problem", enabled=False)
        code, output = self.run_cli()
        self.assertEqual(code, 1)
        self.assertIn("1 missing, 1 partial", output)
        self.assertIn("off in config", output)
        self.assertLess(output.index("fleet"), output.index("lifecycle"))
        self.assertLess(output.index("lifecycle"), output.index("recovery"))
        self.assertIn("OK", next(line for line in output.splitlines() if "recovery" in line))

    def test_unavailable_live_or_saved_evidence_never_passes(self):
        self.helper["status"] = "unknown"
        self.helper["checks"]["cli"]["status"] = "unknown"
        cli.monitor.side_effect = OSError(SECRET)
        code, output = self.run_cli("--json")
        self.assertEqual(code, 3)
        checks = json.loads(output)["checks"]
        self.assertEqual(checks["monitor"]["status"], "unknown")
        self.assertEqual(checks["cli"]["status"], "unknown")
        self.assertEqual(checks["daemon"]["status"], "ok")

    def test_bad_arguments_do_not_probe(self):
        for args in (["--timeout", "0"], ["--max-age", "-1"], ["--expect-host", "../bad"]):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                cli.main(args)
            self.assertEqual(error.exception.code, 2)
        self.assertFalse(self.calls)


if __name__ == "__main__":
    unittest.main()
