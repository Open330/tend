"""Exercise the actual foreground watcher in a disposable home without Tend."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


WATCH = Path(__file__).resolve().with_name("readiness-watch.py")


@unittest.skipUnless(os.name == "posix", "requires flock")
class WatchTests(unittest.TestCase):
    def test_lock_freshness_and_shutdown(self):
        with tempfile.TemporaryDirectory() as directory:
            snapshot = Path(directory) / ".local/state/tend-readiness/watch.json"
            env = dict(os.environ, HOME=directory, PATH=directory)
            command = [sys.executable, str(WATCH)]

            def run(*args):
                return subprocess.run(command + list(args), env=env,
                                      capture_output=True, timeout=5)

            def status():
                result = run("--status")
                return result.returncode, json.loads(result.stdout)

            self.assertFalse(status()[1]["running"])
            self.assertFalse(snapshot.parent.exists())
            process = subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL)
            try:
                deadline = time.monotonic() + 5
                while not snapshot.exists() and time.monotonic() < deadline:
                    self.assertIsNone(process.poll())
                    time.sleep(0.05)
                self.assertTrue(snapshot.exists())
                self.assertEqual(status()[0], 0)
                self.assertEqual(run().returncode, 1)
                self.assertFalse(snapshot.with_name("latest.json").exists())
                data = json.loads(snapshot.read_bytes())
                data["checked_at"] = "2000-01-01T00:00:00Z"
                snapshot.write_text(json.dumps(data))
                code, report = status()
                self.assertEqual(code, 1)
                self.assertTrue(report["running"])
                self.assertIn("stale", report["detail"])
            finally:
                process.kill()
                process.wait(timeout=5)
            self.assertFalse(status()[1]["running"])
