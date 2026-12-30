"""Run the evidence command with an isolated home and failing local tools."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


COMMAND = Path(__file__).resolve().with_name("reliability-evidence.py")


@unittest.skipUnless(os.name == "posix", "uses executable shell fixtures")
class ReliabilityFlow(unittest.TestCase):
    def test_failed_probes_never_pass_or_disclose_command_output(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            snapshot = home / "missing.json"
            tools = home / "bin"
            tools.mkdir()
            for name in ("tend", "tendd"):
                tool = tools / name
                tool.write_text(
                    '#!/bin/sh\n'
                    'echo "$*" >> "$HOME/probes"\n'
                    'echo private-stdout-sentinel\n'
                    'echo private-stderr-sentinel >&2\n'
                    'exit 7\n', encoding="utf-8")
                tool.chmod(0o700)

            # No inherited socket, config, credentials or PATH entries.
            run = subprocess.run(
                [sys.executable, str(COMMAND), "--json", "--snapshot", str(snapshot),
                 "--expect-host", "absent"],
                cwd=home, env={"HOME": str(home), "PATH": str(tools)},
                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=20)
            self.assertNotIn("private-stdout-sentinel", run.stdout + run.stderr)
            self.assertNotIn("private-stderr-sentinel", run.stdout + run.stderr)
            self.assertIn(run.returncode, (1, 3), run.stderr)
            report = json.loads(run.stdout)
            self.assertEqual(report["status"], {1: "problem", 3: "unknown"}[run.returncode])
            checks = report["checks"]
            for name in ("cli", "daemon", "monitor", "traffic", "lifecycle", "recovery"):
                self.assertIn(checks[name]["status"], ("unknown", "problem"), name)
            self.assertEqual(checks["build"]["status"], "unknown")
            self.assertFalse(snapshot.exists(), "the observer must not refresh the monitor")
            probes = (home / "probes").read_text(encoding="utf-8")
            for command in ("--version", "daemon status", "health", "review aging", "review backlog"):
                self.assertIn(command, probes)


if __name__ == "__main__":
    unittest.main()
