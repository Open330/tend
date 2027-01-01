#!/usr/bin/env python3
"""Tests for migrate-from-muxa.py (and the installer's Muxa check).

Every end-to-end run points HOME, USERPROFILE, APPDATA and LOCALAPPDATA into a
temporary directory; on Windows the script then leaves processes, scheduled
tasks and rmux alone. Service handling is tested with PowerShell stubbed out.
"""
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).with_name("migrate-from-muxa.py")
INSTALLER = Path(__file__).with_name("install-windows.ps1")
spec = importlib.util.spec_from_file_location("migrate", SCRIPT)
migrate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(migrate)

WINDOWS = os.name == "nt"
TOML = migrate.tomllib is not None


def codex_config(path: Path) -> str:
    """Both installs' hooks, the way `muxa init` then `tend init` leave them."""
    out = 'model = "x"\n\n[projects.\'f:\\workspace\\muxa\']\ntrust_level = "trusted"\n\n'
    for event, flag in (("SessionStart", "session_start"), ("Stop", "stop")):
        for name in ("muxa", "tend"):
            out += (f"[[hooks.{event}]]\n"
                    f'hooks = [{{ type = "command", command = "{name} hook codex --event {flag}" }}]\n\n')
    out += "[hooks.state]\n\n"
    for index, name in enumerate(("muxa", "tend")):
        for flag in ("session_start", "stop"):
            out += f"[hooks.state.'{path}:{flag}:{index}:0']\ntrusted_hash = \"{name}-{flag}\"\n\n"
    return out


def claude_settings() -> dict:
    hook = lambda command: {"hooks": [{"type": "command", "command": command}]}
    return {"hooks": {"Stop": [hook("muxa hook claude --event stop"), hook("tend hook claude --event stop")],
                      "PreToolUse": [hook("muxa hook claude --event pre_tool_use")]},
            "statusLine": {"type": "command", "command": "muxa hook claude-statusline"}}


BLOCKS = ("set -g mouse on\n"
          "# >>> muxa managed (tmux-popup) >>>\nbind-key s run-shell -b \"muxa watch\"\n"
          "# <<< muxa managed (tmux-popup) <<<\n\n"
          "# >>> tend managed (tmux-popup) >>>\nbind-key s run-shell -b \"tend watch\"\n"
          "# <<< tend managed (tmux-popup) <<<\n")


class Transforms(unittest.TestCase):
    def test_duplicate_block_is_dropped(self):
        out = migrate.surgical_rename(BLOCKS)
        self.assertEqual(out.count(">>> tend managed (tmux-popup)"), 1)
        self.assertNotIn("muxa", out)
        self.assertEqual(migrate.surgical_rename(out), out)

    def test_single_block_is_renamed(self):
        block = "# >>> muxa managed (muxad-shellrc) >>>\nmuxa daemon start\n# <<< muxa managed (muxad-shellrc) <<<\n"
        self.assertEqual(migrate.surgical_rename(block), migrate.full_rename(block))

    def test_windows_spellings(self):
        for old, new in ((r"%APPDATA%\muxa\config.toml", r"%APPDATA%\tend\config.toml"),
                         (r"$env:LOCALAPPDATA\muxa", r"$env:LOCALAPPDATA\tend"),
                         ('"C:\\\\Users\\\\a\\\\AppData\\\\Roaming\\\\muxa\\\\x"',
                          '"C:\\\\Users\\\\a\\\\AppData\\\\Roaming\\\\tend\\\\x"'),
                         ("muxa.exe daemon start", "tend.exe daemon start")):
            self.assertEqual(migrate.surgical_rename(old), new)
        for kept in (r"[projects.'f:\workspace\muxa']", r"cd C:\src\muxa\crates"):
            self.assertEqual(migrate.surgical_rename(kept), kept)

    def test_program_paths(self):
        with mock.patch.object(migrate, "WINDOWS", False):
            self.assertEqual(migrate.rename_executable("/opt/bin/muxa hook claude"), "/opt/bin/tend hook claude")
        # No tend.exe next to the old binary: fall back to the one on PATH.
        with mock.patch.object(migrate, "WINDOWS", True):
            self.assertEqual(migrate.rename_executable('"C:\\no such\\muxa.exe" hook codex'),
                             '"tend" hook codex')

    def test_hooks_are_not_duplicated(self):
        hooks = migrate.fix_hooks(claude_settings()["hooks"])
        self.assertEqual([h["command"] for g in hooks["Stop"] for h in g["hooks"]], ["tend hook claude --event stop"])
        self.assertEqual(hooks["PreToolUse"][0]["hooks"][0]["command"], "tend hook claude --event pre_tool_use")

    def test_a_different_matcher_is_not_a_duplicate(self):
        groups = [{"matcher": "Bash", "hooks": [{"command": "muxa hook claude"}]},
                  {"matcher": "Edit", "hooks": [{"command": "tend hook claude"}]}]
        self.assertEqual(len(migrate.fix_hooks({"PreToolUse": groups})["PreToolUse"]), 2)

    @unittest.skipUnless(TOML, "needs a TOML parser")
    def test_codex_duplicates_and_trust_records(self):
        path = Path.cwd() / "config.toml"
        out = migrate.drop_duplicate_codex_hooks(migrate.Migration(False, False), path, codex_config(path))
        data = migrate.tomllib.loads(out)
        self.assertEqual({e: len(v) for e, v in data["hooks"].items() if e != "state"},
                         {"SessionStart": 1, "Stop": 1})
        self.assertEqual({k.rsplit("config.toml:", 1)[1]: v["trusted_hash"] for k, v in data["hooks"]["state"].items()},
                         {"session_start:0:0": "tend-session_start", "stop:0:0": "tend-stop"})


class EndToEnd(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.home = Path(root.name).resolve() / "home"
        self.roaming = self.home / "AppData/Roaming"
        self.local = self.home / "AppData/Local"
        self.home.mkdir()

    def write(self, path: Path, text: str) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="") as fh:
            fh.write(text)
        return path

    def run_script(self, *args):
        env = {k: v for k, v in os.environ.items()
               if not k.upper().startswith(("MUXA", "TEND", "XDG_", "CODEX", "CLAUDE"))}
        env.update(HOME=str(self.home), USERPROFILE=str(self.home), APPDATA=str(self.roaming),
                   LOCALAPPDATA=str(self.local), PYTHONIOENCODING="utf-8")
        if not WINDOWS:
            args = ("--only-files",) + args
        done = subprocess.run([sys.executable, str(SCRIPT), *args], env=env, capture_output=True,
                              encoding="utf-8", timeout=120)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def test_apply_keeps_one_of_each_and_line_endings(self):
        settings = self.write(self.home / ".claude/settings.json", json.dumps(claude_settings()))
        rmux = self.write(self.home / ".rmux.conf", BLOCKS.replace("\n", "\r\n"))
        self.run_script()
        self.assertIn("muxa", settings.read_text(encoding="utf-8"))  # plan only
        self.run_script("--apply")
        self.assertNotIn("muxa", settings.read_text(encoding="utf-8"))
        raw = rmux.read_bytes()
        self.assertNotIn(b"muxa", raw)
        self.assertEqual(raw.count(b"\n"), raw.count(b"\r\n"))
        self.assertIn("Nothing from Muxa", self.run_script())

    @unittest.skipUnless(WINDOWS, "Windows locations")
    def test_windows_locations(self):
        self.write(self.roaming / "muxa/state.json", "{}")
        self.write(self.local / "muxa/muxad.log", "log")
        aas = self.write(self.roaming / "aas/profiles/a/settings.json", json.dumps(claude_settings()))
        profile = self.write(self.home / "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
                             "# >>> muxa managed (muxad-shellrc) >>>\r\nmuxa daemon start\r\n"
                             "# <<< muxa managed (muxad-shellrc) <<<\r\n")
        self.write(self.home / ".cargo/bin/muxa.exe", "")
        out = self.run_script("--apply")
        self.assertIn("left alone", out)  # no real processes or tasks
        self.assertNotIn("scheduled task m", out)
        self.assertTrue((self.roaming / "tend/state.json").is_file())
        self.assertTrue((self.local / "tend/muxad.log").is_file())
        self.assertNotIn("muxa", aas.read_text(encoding="utf-8"))
        self.assertIn("tend daemon start", profile.read_text(encoding="utf-8"))
        self.assertIn("muxa.exe", out)

    @unittest.skipUnless(WINDOWS, "Windows locations")
    def test_tend_data_is_never_overwritten(self):
        old = self.write(self.roaming / "muxa/state.json", "old")
        new = self.write(self.roaming / "tend/state.json", "new")
        self.write(self.roaming / "muxa/extra.json", "{}")
        out = self.run_script("--apply")
        self.assertEqual((old.read_text(), new.read_text()), ("old", "new"))
        self.assertFalse((self.roaming / "tend/extra.json").exists())
        self.assertIn("Only in muxa: extra.json", out)


class WindowsServices(unittest.TestCase):
    PROCESS = [{"ProcessId": 42, "Name": "muxad.exe", "ExecutablePath": "C:\\x\\muxad.exe", "CommandLine": ""}]
    TASKS = [{"Name": "muxa-restore", "Path": "\\", "Run": "C:\\x\\muxa.exe restore --boot", "Mine": True},
             {"Name": "my-backup", "Path": "\\", "Run": "C:\\x\\muxa.exe snapshot", "Mine": False}]

    def stop(self, apply):
        answers = {migrate.PROCESS_QUERY: self.PROCESS, migrate.TASK_QUERY: self.TASKS}
        m = migrate.Migration(apply, False)
        calls = []

        def powershell(script, env=None):
            calls.append((script, env))
            return subprocess.CompletedProcess([], 0, "", "")

        with mock.patch.object(migrate, "powershell_json", answers.get), \
                mock.patch.object(migrate, "powershell", powershell), mock.patch("builtins.print"):
            migrate.stop_windows_services(m)
        return m, calls

    def test_plan_changes_nothing(self):
        m, calls = self.stop(False)
        self.assertEqual((m.done, calls), (2, []))

    def test_apply_stops_muxad_and_removes_only_muxa_own_tasks(self):
        m, calls = self.stop(True)
        self.assertEqual([e["MIG_TASK"] for _, e in calls if e], ["muxa-restore"])
        self.assertIn("Stop-Process -Id 42", calls[0][0])
        self.assertTrue(any("my-backup" in n for n in m.notes))
        self.assertFalse(m.daemon_left_running)


@unittest.skipUnless(WINDOWS and shutil.which("powershell"), "Windows PowerShell")
class Installer(unittest.TestCase):
    def test_finds_a_leftover_muxa(self):
        with tempfile.TemporaryDirectory() as root:
            r = Path(root)
            # Load only the function: running the script would install.
            script = ("$ast=[System.Management.Automation.Language.Parser]::ParseFile($env:SCRIPT,[ref]$null,[ref]$null);"
                      "Invoke-Expression $ast.Find({ param($n) $n -is [System.Management.Automation.Language."
                      "FunctionDefinitionAst] -and $n.Name -eq 'FindMuxa' }, $true).Extent.Text;"
                      "FindMuxa \"$env:ROOT\\r\" \"$env:ROOT\\l\" \"$env:ROOT\\h\" \"$env:ROOT\\d\"")
            env = {k: v for k, v in os.environ.items() if k.upper() != "PSMODULEPATH"}
            env.update(SCRIPT=str(INSTALLER), ROOT=root)
            run = lambda: subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", script],
                                         env=env, capture_output=True, text=True, errors="replace", timeout=90)
            clean = run()
            self.assertEqual((clean.returncode, clean.stdout.strip()), (0, ""), clean.stderr)
            (r / "r/muxa").mkdir(parents=True)
            (r / "d/PowerShell").mkdir(parents=True)
            (r / "d/PowerShell/profile.ps1").write_text("# >>> muxa managed (muxad-shellrc) >>>\n")
            found = run().stdout
            self.assertIn("r\\muxa", found)
            self.assertIn("muxa block in", found)


if __name__ == "__main__":
    unittest.main()
