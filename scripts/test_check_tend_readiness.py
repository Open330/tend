"""Readiness monitor regressions. No tend, daemon, desktop or network required."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "readiness", Path(__file__).with_name("check-tend-readiness.py"))
ready = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ready)

SECRET = "do-not-print"
CONFIG = f"""
socket = "/tmp/{SECRET}.sock"
[dashboard]
enabled = true  # on
token = "{SECRET}"
work_projects = [
  "/home/{SECRET}",
]
[dashboard.push]
enabled = false
[notifier]
enabled = true
backend = 'libnotify'
[agent."x"]
enabled = false
"""


def host(alias, state="online", coverage="complete"):
    missing = state == "missing"
    return {"alias": alias, "missing": missing,
            "snapshot": None if missing else {"local": alias == "local", "state": state},
            "decisions": {"coverage": coverage, "reason": SECRET}}


def traffic(verdict="not_elevated", reason=None, **extra):
    return {"ledger": {"recording": True},
            "current": {"counts": {"calls": 200, "failed": 3}},
            "comparisons": [{"metric": metric, "verdict": verdict, "ratio": 2.5, "reason": reason}
                            for metric in ready.METRICS], **extra}


class ReadinessTests(unittest.TestCase):
    def setUp(self):
        self.answers = {
            "--version": "tend 1.2.3\n",
            "daemon": {"running": True, "version": "1.2.3", "socket": SECRET},
            "fleet": {"your_turn_coverage": "complete", "hosts": [host("local")]},
            "config": {"path": SECRET, "exists": True, "text": CONFIG},
            "health": traffic(),
            "NameHasOwner": "b true\n",
        }
        self.calls = []
        for patcher in (
                patch.object(ready, "run", self.fake_run),
                patch.object(ready, "dashboard_answers", return_value=True),
                patch.object(ready.sys, "platform", "linux"),
                patch.dict(ready.os.environ, DBUS_SESSION_BUS_ADDRESS="unix:path=/fake")):
            patcher.start()
            self.addCleanup(patcher.stop)

    def fake_run(self, args, timeout):
        self.calls.append(args)
        key = {"tend": 1, "busctl": 6, "launchctl": 0}[args[0]]
        answer = self.answers[args[key]]
        if isinstance(answer, Exception):
            raise answer
        return answer if isinstance(answer, str) else json.dumps(answer)

    def check(self, name, *args):
        return ready.scan(1, *args)["checks"][name]

    def main(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = ready.main(list(argv))
        return code, out.getvalue(), err.getvalue()

    def test_healthy_host_passes_with_read_only_commands_and_no_secrets(self):
        for flags in ([], ["--json"]):
            code, out, err = self.main(*flags)
            self.assertEqual(code, 0, out)
            self.assertNotIn(SECRET, out + err)
        # Plain `tend status` starts a stopped daemon, so it must never appear.
        self.assertEqual({tuple(c[1:3]) for c in self.calls if c[0] == "tend"}, {
            ("--version",), ("daemon", "status"), ("fleet", "status"),
            ("config", "show"), ("health", "--json")})

    def test_version_mismatches(self):
        self.answers["daemon"]["version"] = "1.2.2"
        daemon = self.check("daemon")
        self.assertEqual(daemon["status"], "problem")
        self.assertIn("the CLI is 1.2.3", daemon["detail"])
        report = ready.scan(1, (), "1.2.4")["checks"]
        self.assertEqual([report[n]["status"] for n in ("cli", "daemon")], ["problem"] * 2)

    def test_daemon_down_is_a_problem_and_skips_what_needs_it(self):
        self.answers["daemon"] = ready.Unavailable("tend exited with 1", "tendd is not running (x)")
        report = ready.scan(1)
        self.assertEqual(report["status"], "problem")
        self.assertEqual(report["checks"]["daemon"]["detail"], "tendd is not running")
        self.assertEqual(report["checks"]["dashboard"]["status"], "unknown")
        self.assertEqual(report["checks"]["traffic"]["status"], "ok")
        self.assertFalse([c for c in self.calls if c[1] in ("fleet", "config")])

    def test_unresponsive_daemon_is_not_called_stopped(self):
        self.answers["daemon"] = ready.Unavailable("tend did not answer within 1s")
        daemon = self.check("daemon")
        self.assertEqual(daemon["status"], "problem")
        self.assertIn("did not answer", daemon["detail"])

    def test_fleet_states(self):
        cases = [
            (host("a", "missing", "unknown"), ["a"], "problem"),
            (host("a", "offline", "unavailable"), [], "problem"),
            (host("a", coverage="partial"), [], "problem"),
            (host("a", coverage="unknown"), [], "unknown"),
            (host("a", "disabled", "unavailable"), [], "ok"),
            (host("a", "disabled", "unavailable"), ["a"], "problem"),
            (host("a", "connecting", "unavailable"), [], "unknown"),
            (host("a", "connecting", "unavailable"), ["a"], "problem"),
            (host("b"), ["a"], "problem"),  # an expected host the reply omitted
        ]
        for row, expected, status in cases:
            with self.subTest(row=row, expected=expected):
                self.answers["fleet"]["hosts"] = [host("local"), row]
                self.assertEqual(self.check("fleet", expected)["status"], status)
        self.assertIn("--expect-host=a", sum(self.calls, []))

    def test_traffic_anomaly_quiet_and_unavailable_differ(self):
        cases = [
            (traffic("elevated"), "problem"),
            (traffic("insufficient", "under 100 calls in a window"), "ok"),
            (traffic("insufficient", "part of the ledger could not be read"), "unknown"),
            (traffic(comparisons=[]), "unknown"),
            (traffic(current={"counts": None}), "unknown"),
            (traffic(ledger={"recording": False}), "unknown"),
        ]
        for answer, status in cases:
            with self.subTest(status=status, answer=answer):
                self.answers["health"] = answer
                self.assertEqual(self.check("traffic")["status"], status)

    def test_unavailable_or_malformed_data_is_never_ok(self):
        for answer in ("not json " + SECRET, "[]", {}, ready.Unavailable("tend exited with 1", SECRET)):
            for key in ("fleet", "config", "health"):
                with self.subTest(key=key, answer=answer), patch.dict(self.answers, {key: answer}):
                    code, out, err = self.main()
                    self.assertEqual(code, 3, out)
                    self.assertNotIn(SECRET, out + err)

    def test_settings_parse_the_same_without_tomllib(self):
        for parser in {ready.tomllib, None}:
            with self.subTest(parser=parser), patch.object(ready, "tomllib", parser):
                tables = ready.parse_settings(CONFIG)
                self.assertIs(tables["dashboard"]["enabled"], True)
                self.assertEqual(tables["dashboard"]["token"], SECRET)
                self.assertEqual(tables["notifier"], {"enabled": True, "backend": "libnotify"})

    def test_fallback_parser_refuses_what_it_could_misread(self):
        with patch.object(ready, "tomllib", None):
            for text in ('dashboard.enabled = true', 'notifier = { enabled = true }',
                         '["dashboard"]\nenabled = true', 'x = """\n[dashboard]\n"""',
                         '[dashboard]\ntoken = "a\\"b"'):
                with self.subTest(text=text), self.assertRaises(ValueError):
                    ready.parse_settings(text)

    def test_dashboard_and_notifier_off(self):
        self.answers["config"]["text"] = ""
        report = ready.scan(1)["checks"]
        for name in ("dashboard", "notifier"):
            self.assertEqual((report[name]["status"], report[name]["enabled"]), ("problem", False))

    def test_unusable_dashboard(self):
        self.assertEqual(ready.check_dashboard(1, {"enabled": True, "bind": "nope"})["status"],
                         "problem")
        with patch.object(ready, "is_local", return_value=False):
            ready.dashboard_answers.reset_mock()
            settings = {"enabled": True, "bind": "192.0.2.1:7878"}
            self.assertEqual(ready.check_dashboard(1, settings)["status"], "problem")
            ready.dashboard_answers.assert_not_called()
        ready.dashboard_answers.return_value = False
        self.assertIn("no token", ready.check_dashboard(1, {"enabled": True})["detail"])

    def test_wildcard_dashboard_is_probed_on_loopback(self):
        for bind, target in (("0.0.0.0:80", "127.0.0.1"), ("[::]:80", "::1")):
            ready.check_dashboard(1, {"enabled": True, "bind": bind})
            ready.dashboard_answers.assert_called_with(target, 80, 1)

    def test_linux_desktop_bus(self):
        on = {"enabled": True, "backend": "libnotify"}
        self.answers["NameHasOwner"] = "b false\n"
        for names, status in ((f'as 1 "{ready.NOTIFICATIONS}"', "ok"), ("as 0", "problem")):
            self.answers["ListActivatableNames"] = names
            self.assertEqual(ready.check_notifier(1, on)["status"], status)
        self.answers["NameHasOwner"] = ready.Unavailable("busctl is not on PATH")
        self.assertEqual(ready.check_notifier(1, on)["status"], "unknown")
        with tempfile.TemporaryDirectory() as empty, patch.dict(
                ready.os.environ, DBUS_SESSION_BUS_ADDRESS="", XDG_RUNTIME_DIR=empty):
            self.assertEqual(ready.check_notifier(1, on)["status"], "problem")
        self.assertEqual(ready.check_notifier(1, {"enabled": True})["status"], "problem")

    def test_macos_desktop_session(self):
        on = {"enabled": True, "backend": "libnotify"}
        with patch.object(ready.sys, "platform", "darwin"):
            for answer, status in (("", "ok"), (ready.Unavailable("no"), "problem")):
                self.answers["launchctl"] = answer
                self.assertEqual(ready.check_notifier(1, on)["status"], status)

    def test_save_replaces_the_summary_whole(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "summary.json"
            out.write_text("stale")
            self.assertEqual(self.main("--json", "--save", str(out))[0], 0)
            self.assertEqual(json.loads(out.read_text())["status"], "ok")
            self.assertEqual(list(out.parent.iterdir()), [out])
            with patch.object(ready.os, "replace", side_effect=OSError(28, "full")):
                self.assertEqual(self.main("--save", str(out))[0], 2)
            self.assertEqual(json.loads(out.read_text())["status"], "ok")
            self.assertEqual(list(out.parent.iterdir()), [out])

    def test_watch_prints_one_json_line_per_scan_until_interrupted(self):
        with patch.object(ready.time, "sleep", side_effect=[None, KeyboardInterrupt]) as sleep:
            code, out, _ = self.main("--watch", "30", "--json")
        self.assertEqual(code, 0)
        self.assertEqual([json.loads(line)["status"] for line in out.splitlines()], ["ok"] * 2)
        sleep.assert_called_with(30)

    def test_arguments(self):
        for argv in (["--watch", "0"], ["--watch", "nan"], ["--expect-host", "-x"],
                     ["--expect-version", "latest"]):
            with self.subTest(argv=argv), self.assertRaises(SystemExit) as stopped:
                self.main(*argv)
            self.assertEqual(stopped.exception.code, 2)
        self.assertEqual(self.main("--expect-version", "v1.2.3")[0], 0)
        out = io.StringIO()
        with contextlib.redirect_stdout(out), self.assertRaises(SystemExit):
            ready.main(["--help"])
        self.assertIn("exit codes:", out.getvalue())


class RunTests(unittest.TestCase):
    def test_timeout_also_kills_children_holding_the_pipes(self):
        child = "import subprocess, sys; subprocess.run([sys.executable, '-c', 'import time; time.sleep(20)'])"
        started = time.monotonic()
        with self.assertRaises(ready.Unavailable):
            ready.run([sys.executable, "-c", child], 0.5)
        self.assertLess(time.monotonic() - started, 10)

    def test_failure_message_omits_stderr(self):
        script = f"import sys; sys.exit({SECRET!r})"
        with self.assertRaises(ready.Unavailable) as caught:
            ready.run([sys.executable, "-c", script], 10)
        self.assertNotIn(SECRET, str(caught.exception))
        self.assertIn(SECRET, caught.exception.stderr)

    def test_missing_command(self):
        with self.assertRaisesRegex(ready.Unavailable, "not on PATH"):
            ready.run(["tend-readiness-no-such-command"], 1)


if __name__ == "__main__":
    unittest.main()
