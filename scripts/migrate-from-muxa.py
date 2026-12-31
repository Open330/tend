#!/usr/bin/env python3
"""Move an existing Muxa install over to Tend.

Tend reads none of Muxa's names: not its directories, environment variables,
tmux options, hook commands, MCP server name, launchd labels, or macOS app
preferences. This script finds what a Muxa install left on this machine and
renames it in place.

It only shows what it would do unless you pass --apply. Every file it edits is
copied first to `<file>.muxa-migrate-<timestamp>` (for a symlinked dotfile,
the file the link points to). Run it once on every host that ran Muxa, after
installing Tend and before starting `tendd`.

    python3 scripts/migrate-from-muxa.py            # show the plan
    python3 scripts/migrate-from-muxa.py --apply    # do it

On Windows it also covers %APPDATA%\\muxa and %LOCALAPPDATA%\\muxa, the
PowerShell profiles, rmux's config, the Claude and Codex homes under
%APPDATA%\\aas\\profiles, the muxad process and Muxa's Task Scheduler tasks:

    py scripts\\migrate-from-muxa.py              # show the plan
    py scripts\\migrate-from-muxa.py --apply      # do it

Standard library only; needs Python 3.8+. TOML files (Tend's config.toml,
Codex's config.toml) are only edited when the result can be checked: Python
3.11+, or an older one with the `tomli` parser (pip carries a copy). Otherwise
they are reported for a manual edit.
"""
from __future__ import annotations

import argparse
import contextlib
import difflib
import json
import os
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

try:  # Python 3.11+
    import tomllib
except ImportError:  # pragma: no cover
    try:  # the same parser, installed or as pip carries it
        import tomli as tomllib
    except ImportError:
        try:
            from pip._vendor import tomli as tomllib
        except ImportError:
            tomllib = None

HOME = Path.home()
MACOS = platform.system() == "Darwin"
WINDOWS = platform.system() == "Windows"
STAMP = time.strftime("%Y%m%d-%H%M%S")
UID = os.getuid() if hasattr(os, "getuid") else None
APPDATA = Path(os.environ.get("APPDATA") or HOME / "AppData/Roaming")
LOCALAPPDATA = Path(os.environ.get("LOCALAPPDATA") or HOME / "AppData/Local")


def account_home() -> Path | None:
    """The signed-in account's profile folder, whatever USERPROFILE says."""
    try:
        import ctypes
        from ctypes import wintypes
        kernel32, advapi32, userenv = (ctypes.WinDLL(n) for n in ("kernel32", "advapi32", "userenv"))
        kernel32.GetCurrentProcess.restype = wintypes.HANDLE
        advapi32.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
        userenv.GetUserProfileDirectoryW.argtypes = [wintypes.HANDLE, wintypes.LPWSTR,
                                                     ctypes.POINTER(wintypes.DWORD)]
        token = wintypes.HANDLE()
        if not advapi32.OpenProcessToken(kernel32.GetCurrentProcess(), 0x0008, ctypes.byref(token)):
            return None
        size = wintypes.DWORD(1024)
        buffer = ctypes.create_unicode_buffer(size.value)
        found = userenv.GetUserProfileDirectoryW(token, buffer, ctypes.byref(size))
        kernel32.CloseHandle(token)
        return Path(buffer.value) if found else None
    except (OSError, AttributeError):
        return None


def redirected_profile() -> bool:
    """Windows: the profile variables point somewhere other than this
    account's own folder (a test or a scratch setup). Processes, scheduled
    tasks, the registry and live rmux servers belong to the real account, so
    they are then left alone. Fails closed when the account is unknown."""
    if not WINDOWS:
        return False
    home = account_home()
    if home is None:
        return True
    root = os.path.normcase(os.path.abspath(home))
    inside = [os.path.normcase(os.path.abspath(p)).startswith(root + os.sep) for p in (APPDATA, LOCALAPPDATA)]
    return os.path.normcase(os.path.abspath(HOME)) != root or not all(inside)

OLD_SERVICE = "dev.muxa.mac.ask-provider"
NEW_SERVICE = "dev.tend.mac.ask-provider"

# --------------------------------------------------------------------------- #
# Text transforms
# --------------------------------------------------------------------------- #

FULL_PAIRS = [("MUXAD", "TENDD"), ("Muxad", "Tendd"), ("muxad", "tendd"),
              ("MUXA", "TEND"), ("Muxa", "Tend"), ("muxa", "tend")]


def full_rename(text: str) -> str:
    """Every spelling of the old name. Only for documents Muxa authored
    entirely (its bootstrap and skill files, its managed blocks), never for
    user values."""
    for old, new in FULL_PAIRS:
        text = text.replace(old, new)
    return text


# Directories this run moves, filled in by move_directories(): every path
# that pointed into one of them is rewritten to the new location, wherever
# XDG put it.
MOVES: list[tuple[str, str]] = []

# Muxa's own directory and socket names at their default locations, for
# paths written on another machine or before an XDG change.
PATH_FRAGMENTS = [
    (re.compile(r"(Application Support/|\.config/|\.local/share/|\.cache/|Caches/)muxa(?=/|\"|'|\s|$)"), r"\1tend"),
    (re.compile(r"\bmuxa(-\d+)?\.sock\b"), r"tend\1.sock"),
    (re.compile(r"/tmp/muxad\.(log|err)\b"), r"/tmp/tendd.\1"),
]
# The same directories as Windows paths spell them: one or (inside a JSON or
# TOML string) two backslashes, or forward slashes.
PATH_FRAGMENTS.append((re.compile(
    r"((?:AppData(?:\\{1,2}|/)(?:Roaming|Local)|%(?:LOCAL)?APPDATA%|\$env:(?:LOCAL)?APPDATA)(?:\\{1,2}|/))"
    r"muxa(?=\\|/|\"|'|\s|$)", re.I), r"\1tend"))
# The CLI and daemon as a bare command word, not part of a path or a name.
COMMAND_WORD = re.compile(r"(?<![\w./\\@-])muxa(d?)((?:\.exe)?)(?![\w.-])")
ENV_NAME = re.compile(r"\bMUXA_([A-Z0-9_]+)")
TMUX_OPTION = re.compile(r"@muxa([_-])")
# MCP tool names in prompt templates, skills and permission rules:
# `muxa_call_peer` is now `tend_call_peer`, `mcp__muxa__muxa_status` is
# `mcp__tend__tend_status`.
MCP_SERVER_PREFIX = re.compile(r"\bmcp__muxa__(muxa_)?")
MCP_TOOL = re.compile(r"(?<![\w./@-])muxa_(?=[a-z])")


def moved_paths(text: str) -> str:
    for src, dst in MOVES:
        variants = [(src, dst)]
        if os.sep == "\\":
            variants += [(src.replace("\\", sep), dst.replace("\\", sep)) for sep in ("/", "\\\\")]
        if src.startswith(str(HOME) + os.sep):
            rel_s = src[len(str(HOME)):].replace(os.sep, "/")
            rel_d = dst[len(str(HOME)):].replace(os.sep, "/")
            variants += [("~" + rel_s, "~" + rel_d), ("$HOME" + rel_s, "$HOME" + rel_d)]
        for s, d in variants:
            text = re.sub(re.escape(s) + r"(?=/|\\|\"|'|\s|$)", lambda _m, d=d: d, text, flags=re.M)
    return text


OLD_PROGRAM = re.compile(r"muxa(d?)((?:\.exe)?)", re.I)


def rename_program_path(path: str) -> str:
    """An MCP `command` or a fleet `tend_path` is the executable itself, spaces
    and all: rename only its file name. A Windows path into a folder that has
    no Tend binary (~\\.cargo\\bin after installing a release) becomes the bare
    name, found on PATH."""
    cut = max(path.rfind("/"), path.rfind("\\")) + 1
    head, base = path[:cut], path[cut:]
    match = OLD_PROGRAM.fullmatch(base)
    if not match:
        return path
    renamed = "tend" + ("d" if match.group(1) else "") + match.group(2)
    if WINDOWS and re.match(r"[A-Za-z]:", head):
        target = head.replace("\\\\", "\\") + renamed
        if not os.path.exists(target if match.group(2) else target + ".exe"):
            return renamed[:len(renamed) - len(match.group(2))]
    return head + renamed


def rename_executable(command: str) -> str:
    """`muxa …`, `/opt/bin/muxa …`, `"C:\\…\\muxa.exe" …` or `…/muxad` as the
    program of a command line: rename the program, keep the arguments."""
    match = re.match(r"\s*(?:\"([^\"]*)\"|'([^']*)'|(\S+))", command)
    if not match:
        return command
    group = next(i for i in (1, 2, 3) if match.group(i) is not None)
    renamed = rename_program_path(match.group(group))
    return command[:match.start(group)] + renamed + command[match.end(group):]


def config_toml(text: str) -> str:
    """Tend's config.toml: the fleet key `muxa_path` is now `tend_path` (its
    value renamed by file name), then the surgical rename. Other values,
    such as a cwd under ~/code/muxa, keep their spelling."""
    text = re.sub(r"\bmuxa_path(\s*=\s*)([\"'])(.*?)\2",
                  lambda m: f"tend_path{m.group(1)}{m.group(2)}{rename_program_path(m.group(3))}{m.group(2)}", text)
    # A value that is exactly "muxa" is an identifier the user registered
    # elsewhere (a dashboard OAuth client_id): keep it. Commands inside longer
    # text, like a pipeline prompt's `muxa work done`, are still renamed.
    text = re.sub(r"(=\s*)([\"'])muxa\2", lambda m: f"{m.group(1)}{m.group(2)}\0KEEP\0{m.group(2)}", text)
    return surgical_rename(text).replace("\0KEEP\0", "muxa")


def surgical_rename(text: str) -> str:
    """For files that mix Muxa's entries with the user's own: rename commands,
    env vars, tmux options and Muxa's own paths, but leave other values (a
    repo checked out at ~/code/muxa, a cwd, a URL) alone. Muxa's managed
    blocks are its own text and are renamed in full, or dropped when `tend
    init` already wrote the same block."""
    text = drop_duplicate_blocks(text)
    out, inside = [], False
    for line in text.splitlines(keepends=True):
        if ">>> muxa managed (" in line:
            inside = True
        if inside:
            # Muxa's own text, except the home directory in its absolute
            # paths: a home or parent folder named like "muxa" keeps its name.
            line = moved_paths(line).replace(str(HOME), "\0HOME\0")
            line = full_rename(line).replace("\0HOME\0", str(HOME))
        else:
            line = moved_paths(line)
            for pattern, repl in PATH_FRAGMENTS:
                line = pattern.sub(repl, line)
            line = ENV_NAME.sub(r"TEND_\1", line)
            line = TMUX_OPTION.sub(r"@tend\1", line)
            line = MCP_SERVER_PREFIX.sub(lambda m: "mcp__tend__" + ("tend_" if m.group(1) else ""), line)
            line = MCP_TOOL.sub("tend_", line)
            line = COMMAND_WORD.sub(lambda m: "tend" + ("d" if m.group(1) else "") + m.group(2), line)
            line = line.replace("muxa-collaboration", "tend-collaboration")
        if inside and "<<< tend managed (" in line:
            inside = False
        out.append(line)
    return "".join(out)


MANAGED_BLOCK = re.compile(
    r"^[^\n]*>>> muxa managed \(([^)\n]*)\) >>>[^\n]*\n.*?<<< muxa managed \(\1\) <<<[^\n]*(?:\n|$)(?:\r?\n)?",
    re.M | re.S)


def drop_duplicate_blocks(text: str) -> str:
    """Renaming a Muxa managed block next to Tend's own block of the same
    name would leave two: remove Muxa's instead."""
    return MANAGED_BLOCK.sub(
        lambda m: "" if f">>> tend managed ({full_rename(m.group(1))}) >>>" in text else m.group(0), text)


def bare_command(command: str) -> str:
    """A hook command line with its program reduced to the name, for telling
    whether two entries run the same thing."""
    match = re.match(r"\s*(?:\"([^\"]*)\"|'([^']*)'|(\S+))(.*)", command, re.S)
    if not match:
        return command
    program = next(g for g in match.group(1, 2, 3) if g is not None)
    program = re.sub(r"\.exe$", "", re.split(r"[\\/]", program)[-1], flags=re.I)
    return " ".join([program] + match.group(4).split())


def is_old_command(command: str) -> bool:
    return re.match(r"muxad?(\s|$)", bare_command(command)) is not None


def renamed_command(command: str) -> str:
    return bare_command(surgical_rename(rename_executable(command)))


def matcher_of(group: dict):
    matcher = group.get("matcher")
    return None if matcher in (None, "", "*") else matcher


def tend_commands(groups: list) -> set:
    return {(matcher_of(g), bare_command(h.get("command", "")))
            for g in groups if isinstance(g, dict)
            for h in g.get("hooks") or [] if isinstance(h, dict)}


def drop_duplicate_hooks(hooks):
    """`{event: [{matcher, hooks: [{command}]}]}` where `tend init` already
    added Tend's hook beside Muxa's: remove Muxa's entry, since renaming it
    would run the Tend hook twice."""
    if not isinstance(hooks, dict):
        return hooks
    out = {}
    for event, groups in hooks.items():
        if not isinstance(groups, list):
            out[event] = groups
            continue
        have_already = tend_commands(groups)
        kept = []
        for group in groups:
            if isinstance(group, dict) and isinstance(group.get("hooks"), list):
                entries = [h for h in group["hooks"] if not (
                    isinstance(h, dict) and is_old_command(str(h.get("command", "")))
                    and (matcher_of(group), renamed_command(str(h["command"]))) in have_already)]
                if not entries and group["hooks"]:
                    continue
                if len(entries) != len(group["hooks"]):
                    group = {**group, "hooks": entries}
            kept.append(group)
        out[event] = kept
    return out


def fix_hooks(node):
    return fix_commands(drop_duplicate_hooks(node))


def json_strings(value, fn):
    if isinstance(value, str):
        return fn(value)
    if isinstance(value, list):
        return [json_strings(v, fn) for v in value]
    if isinstance(value, dict):
        return {k: json_strings(v, fn) for k, v in value.items()}
    return value


def fix_commands(node):
    """Hook structures: the `command` of an entry is a command line; any
    other string only has Muxa's paths and names renamed."""
    if isinstance(node, list):
        return [fix_commands(v) for v in node]
    if isinstance(node, dict):
        return {k: (surgical_rename(rename_executable(v)) if k == "command" and isinstance(v, str)
                    else fix_commands(v)) for k, v in node.items()}
    if isinstance(node, str) and ("muxa" in node or "MUXA" in node):
        return surgical_rename(node)
    return node


# --------------------------------------------------------------------------- #
# Safe writes
# --------------------------------------------------------------------------- #

def real(path: Path) -> Path:
    """Edit what a dotfile symlink points to, keeping the link."""
    return Path(os.path.realpath(path)) if path.is_symlink() else path


@contextlib.contextmanager
def owner_lock(path: Path):
    """Claude Code guards `.claude.json` with proper-lockfile: a `<file>.lock`
    directory, stale after 10 s. Take the same lock while editing it, as
    `tend init` does."""
    if path.name != ".claude.json" or not path.parent.is_dir():
        yield
        return
    lock = path.with_name(".claude.json.lock")
    deadline = time.time() + 5
    while True:
        try:
            lock.mkdir()
            break
        except FileExistsError:
            with contextlib.suppress(OSError):
                if time.time() - lock.stat().st_mtime > 10:
                    lock.rmdir()
                    continue
            if time.time() > deadline:
                raise RuntimeError(f"{path} is locked by Claude Code; run the script again")
            time.sleep(0.1)
    try:
        yield
    finally:
        with contextlib.suppress(OSError):
            lock.rmdir()


def atomic_write(path: Path, text: str):
    mode = path.stat().st_mode & 0o7777 if path.exists() else 0o600
    fd, tmp = tempfile.mkstemp(dir=str(path.parent), prefix=f".{path.name}.tend-migrate-")
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as fh:
            fh.write(text)
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    except BaseException:
        with contextlib.suppress(OSError):
            os.unlink(tmp)
        raise


class Migration:
    def __init__(self, apply: bool, verbose: bool):
        self.apply = apply
        self.verbose = verbose
        self.done = 0
        self.notes: list[str] = []
        self.daemon_left_running = False

    def step(self, what: str):
        self.done += 1
        print(("  ✓ " if self.apply else "  • ") + what)

    def note(self, what: str):
        self.notes.append(what)

    def edit(self, path: Path, transform, validate=None):
        """Read, transform and write one text file safely: the symlink
        target, Claude Code's lock, a check that nobody wrote it meanwhile,
        a backup, and an atomic replace that keeps the file mode."""
        target = real(path)
        if not target.is_file():
            return
        try:
            with owner_lock(target):
                old = read_text(target)
                new = transform(old)
                if new == old:
                    return False
                noted = len(self.notes)
                if validate and not validate(new):
                    if len(self.notes) > noted:
                        pass  # the validator already explained why
                    elif tomllib is None:
                        self.note(f"{path} needs renaming, but editing TOML safely needs Python 3.11+ (or tomli). "
                                  f"Run the script with python3.11 (or newer), or edit it by hand.")
                    else:
                        self.note(f"{path}: the renamed file would not parse, so it was left unchanged. Edit it by hand.")
                    return
                self.step(f"rewrite {path}" + (f" (→ {target})" if target != path else ""))
                if self.verbose:
                    for line in difflib.unified_diff(old.splitlines(), new.splitlines(), lineterm="", n=0):
                        if line[:1] in "-+" and line[:3] not in ("---", "+++") and line[1:].strip():
                            print(f"      {line[0]} {line[1:].strip()[:110]}")
                if not self.apply:
                    return True
                if read_text(target) != old:
                    self.note(f"{path} changed while migrating; run the script again.")
                    return False
                shutil.copy2(target, target.with_name(f"{target.name}.muxa-migrate-{STAMP}"))
                atomic_write(target, new)
                return True
        except UnicodeDecodeError:
            if WINDOWS and b"m\0u\0x\0a\0" in target.read_bytes():
                self.note(f"{path} is UTF-16 and mentions muxa; edit it by hand.")
            return
        except PermissionError:
            return
        except RuntimeError as err:
            self.note(str(err))

    def edit_json(self, path: Path, transform):
        def text_transform(text: str) -> str:
            bom = "\ufeff" if text.startswith("\ufeff") else ""
            newline = "\r\n" if "\r\n" in text else "\n"
            text_in, text = text, text[len(bom):]
            try:
                data = json.loads(text)
            except json.JSONDecodeError:
                self.note(f"{path} is not valid JSON; check it by hand for muxa entries.")
                return text_in
            new = transform(json.loads(text))
            if new == data:
                return text_in
            return bom + (json.dumps(new, indent=2, ensure_ascii=False) + "\n").replace("\n", newline)
        self.edit(path, text_transform)

    def move(self, src: Path, dst: Path):
        if not src.exists() and not src.is_symlink():
            return
        if dst.exists() and (not dst.is_dir() or any(dst.iterdir())):
            only = sorted(p.name for p in src.iterdir() if not (dst / p.name).exists()) if src.is_dir() else []
            self.note(f"{dst} already exists, so {src} was left in place. Merge them by hand."
                      + (f" Only in {src.name}: {', '.join(only)}." if only and WINDOWS else ""))
            return
        if WINDOWS and self.apply and self.daemon_left_running:
            self.note(f"{src} was not moved because muxad is still running. Stop it and run the script again.")
            return
        MOVES.append((str(src), str(dst)))
        self.step(f"move {src} → {dst}")
        if self.apply:
            if dst.exists():
                dst.rmdir()
            dst.parent.mkdir(parents=True, exist_ok=True)
            if WINDOWS:
                # A rename fails whole when a file is open; shutil.move would
                # copy and then delete half of the directory.
                try:
                    os.rename(src, dst)
                except OSError as err:
                    MOVES.pop()
                    self.done -= 1
                    self.note(f"could not move {src} (is a Muxa program still running?): {err}")
            else:
                shutil.move(str(src), str(dst))

    def run(self, cmd: list[str], label: str) -> bool:
        """Run one service command; a failure is reported, never shown as done."""
        self.step(label)
        if not self.apply:
            return True
        done = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
                              errors="replace")
        if done.returncode != 0:
            why = (done.stderr.strip().splitlines() or ["exit status %d" % done.returncode])[-1]
            self.note(f"{label} failed: {why[:160]}")
            return False
        return True

    def remove(self, path: Path, label: str):
        self.step(label)
        if self.apply:
            shutil.copy2(path, path.with_name(f"{path.name}.muxa-migrate-{STAMP}"))
            path.unlink()


def read_text(path: Path) -> str:
    """With its line endings as they are, so a rewrite keeps them."""
    with open(path, encoding="utf-8", newline="") as fh:
        return fh.read()


# --------------------------------------------------------------------------- #
# Windows: processes, Task Scheduler, profile folders
# --------------------------------------------------------------------------- #

def powershell(script: str, env: dict | None = None) -> subprocess.CompletedProcess:
    """Windows PowerShell without a profile. PSModulePath is dropped: one
    inherited from PowerShell 7 hides 5.1's ScheduledTasks module."""
    environ = {k: v for k, v in os.environ.items() if k.upper() != "PSMODULEPATH"}
    environ.update(env or {})
    script = "$ErrorActionPreference='Stop';[Console]::OutputEncoding=[Text.Encoding]::UTF8;" + script
    try:
        return subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
                              capture_output=True, encoding="utf-8", errors="replace", timeout=90, env=environ)
    except (OSError, subprocess.TimeoutExpired) as err:
        return subprocess.CompletedProcess([], 1, "", str(err))


def powershell_json(script: str) -> list | None:
    done = powershell(script)
    if done.returncode != 0:
        return None
    if not done.stdout.strip():
        return []
    try:
        data = json.loads(done.stdout)
    except json.JSONDecodeError:
        return None
    return data if isinstance(data, list) else [data]


# Only this account's processes: another user's muxad is not ours.
PROCESS_QUERY = (
    "$me=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value;"
    "Get-CimInstance Win32_Process -Filter \"Name='muxad.exe' OR Name='muxa.exe'\" | "
    "Where-Object { (Invoke-CimMethod -InputObject $_ -MethodName GetOwnerSid).Sid -eq $me } | "
    "Select-Object ProcessId,Name,ExecutablePath,CommandLine | ConvertTo-Json -Compress")

TASK_QUERY = (
    "$me=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value;"
    "Get-ScheduledTask | ForEach-Object { $run=($_.Actions | ForEach-Object { \"$($_.Execute) $($_.Arguments)\" }) "
    "-join '; '; if ($_.TaskName -match 'muxa' -or $run -match 'muxad?\\.exe') { [pscustomobject]@{ "
    "Name=$_.TaskName; Path=$_.TaskPath; Run=$run; "
    "Mine=($_.TaskName -eq \"muxa-daemon-$me\" -or $_.TaskName -eq 'muxa-restore') } } } | ConvertTo-Json -Compress")


def muxa_processes(m: Migration) -> list:
    found = powershell_json(PROCESS_QUERY)
    if found is None:
        m.note("Could not list processes; make sure muxad is stopped before applying.")
        m.daemon_left_running = True
        return []
    return found


def stop_windows_services(m: Migration):
    """Stop muxad and remove Muxa's own logon tasks (each exported first)."""
    processes = muxa_processes(m)
    for proc in processes:
        if proc["Name"].lower() != "muxad.exe":
            continue
        pid = int(proc["ProcessId"])
        m.step(f"stop the running muxad (pid {pid}, {proc.get('ExecutablePath')})")
        if not m.apply:
            continue
        socket = re.search(r'"?--socket"?\s+(?:"([^"]+)"|([^\s"]+))', proc.get("CommandLine") or "")
        cli = Path(proc.get("ExecutablePath") or "").with_name("muxa.exe")
        if socket and cli.is_file():
            with contextlib.suppress(OSError, subprocess.TimeoutExpired):
                subprocess.run([str(cli), "daemon", "stop", "--socket", socket.group(1) or socket.group(2)],
                               capture_output=True, timeout=30)
        stopped = powershell(f"Start-Sleep -Seconds 1; $p=Get-Process -Id {pid} -ErrorAction SilentlyContinue; "
                             f"if ($p -and $p.ProcessName -eq 'muxad') {{ Stop-Process -Id {pid} -Force; "
                             f"$p.WaitForExit(5000) | Out-Null; if (-not $p.HasExited) {{ exit 1 }} }}")
        if stopped.returncode != 0:
            m.daemon_left_running = True
            m.note(f"muxad (pid {pid}) is still running; stop it before starting tendd.")
    others = [str(p["ProcessId"]) for p in processes if p["Name"].lower() == "muxa.exe"]
    if others:
        m.note(f"muxa.exe is still running (pid {', '.join(others)}): agents' `muxa mcp` servers or open popups. "
               f"Restart those agents after migrating.")

    tasks = powershell_json(TASK_QUERY)
    if tasks is None:
        m.note("Could not list scheduled tasks; look for muxa entries in Task Scheduler.")
        return
    for task in tasks:
        if not task.get("Mine") or not re.search(r"muxad?(\.exe)?\b", task.get("Run") or "", re.I):
            m.note(f"scheduled task {task['Path']}{task['Name']} mentions muxa ({task.get('Run')}). "
                   f"It was left as is; point it at tend or delete it.")
            continue
        backup = LOCALAPPDATA / f"{task['Name']}.xml.muxa-migrate-{STAMP}"
        label = f"unregister the logon task {task['Name']} (saved to {backup})"
        m.step(label)
        if m.apply:
            done = powershell("Export-ScheduledTask -TaskName $env:MIG_TASK -TaskPath $env:MIG_PATH | "
                              "Set-Content -LiteralPath $env:MIG_BACKUP -Encoding Unicode; "
                              "Unregister-ScheduledTask -TaskName $env:MIG_TASK -TaskPath $env:MIG_PATH -Confirm:$false",
                              {"MIG_TASK": task["Name"], "MIG_PATH": task["Path"], "MIG_BACKUP": str(backup)})
            if done.returncode != 0:
                m.note(f"{label} failed: {(done.stderr.strip().splitlines() or ['?'])[0][:160]}")
                continue
        m.note("For Tend's restore at logon run: tend init --component restore-at-login"
               if task["Name"] == "muxa-restore" else
               "For Tend's daemon at logon run install-tend.ps1 (docs/WINDOWS.md).")


def documents_dir() -> Path:
    """Where PowerShell keeps profiles; OneDrive often redirects Documents."""
    if WINDOWS and not redirected_profile():
        import winreg
        with contextlib.suppress(OSError):
            key = r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders"
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as handle:
                return Path(os.path.expandvars(winreg.QueryValueEx(handle, "Personal")[0]))
    return HOME / "Documents"


def powershell_profiles() -> list[Path]:
    return [documents_dir() / shell / name for shell in ("PowerShell", "WindowsPowerShell")
            for name in ("profile.ps1", "Microsoft.PowerShell_profile.ps1", "Microsoft.VSCode_profile.ps1")]


def aas_homes(marker: tuple) -> list[Path]:
    """aas keeps one agent home per account."""
    root = APPDATA / "aas/profiles"
    if not (WINDOWS and root.is_dir()):
        return []
    return [p for p in sorted(root.iterdir()) if any((p / name).is_file() for name in marker)]


def report_windows_leftovers(m: Migration):
    bin_dir = HOME / ".cargo/bin"
    old = sorted(p.name for p in bin_dir.glob("muxa*.exe*")) if bin_dir.is_dir() else []
    if old:
        m.note(f"{bin_dir} still holds {', '.join(old)}. Once Tend works: cargo uninstall muxa-cli muxad, "
               f"then delete what is left.")
    for name in ("muxa", "muxad"):
        path = shutil.which(name)
        if path and Path(path).parent != bin_dir:
            m.note(f"{path} is still on PATH. Remove it once Tend works.")
    if not shutil.which("tend"):
        m.note("`tend` is not on PATH yet. Install it with install-tend.ps1 (docs/WINDOWS.md).")


def systemd_user_available() -> bool:
    """A systemd user manager we can talk to. Over ssh XDG_RUNTIME_DIR is often
    unset; containers have no systemd at all."""
    if not have("systemctl"):
        return False
    runtime = Path(f"/run/user/{UID}")
    if not os.environ.get("XDG_RUNTIME_DIR") and runtime.is_dir():
        os.environ["XDG_RUNTIME_DIR"] = str(runtime)
    return subprocess.run(["systemctl", "--user", "show-environment"],
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0


def capture(cmd: list[str]) -> str:
    try:
        return subprocess.run(cmd, capture_output=True, encoding="utf-8" if WINDOWS else None,
                              errors="replace", text=True, timeout=20).stdout or ""
    except (OSError, subprocess.TimeoutExpired):
        return ""


def have(cmd: str) -> bool:
    return shutil.which(cmd) is not None


def xdg(var: str, default: Path) -> Path:
    value = os.environ.get(var)
    return Path(value) if value and os.path.isabs(value) else default


def valid_toml(text: str) -> bool:
    """TOML edits are written only when they can be checked (Python 3.11+)."""
    if tomllib is None:
        return False
    try:
        tomllib.loads(text)
        return True
    except tomllib.TOMLDecodeError:
        return False


# --------------------------------------------------------------------------- #
# Steps
# --------------------------------------------------------------------------- #

def stop_services(m: Migration):
    print("\nServices")
    if WINDOWS:
        stop_windows_services(m)
        return
    if MACOS:
        agents = HOME / "Library/LaunchAgents"
        loaded = capture(["launchctl", "list"])
        for label in ("dev.open330.muxad", "dev.open330.muxa-restore"):
            if label in loaded:
                m.run(["launchctl", "bootout", f"gui/{UID}/{label}"], f"stop launchd job {label}")

    if systemd_user_available():
        for unit in ("muxad.service", "muxa-restore.service"):
            if unit in capture(["systemctl", "--user", "list-unit-files", unit]):
                m.run(["systemctl", "--user", "disable", "--now", unit], f"disable systemd unit {unit}")

    # `brew services list` lists every formula with a service block; only
    # one whose status is not "none"/"stopped" actually runs as a service.
    brew_status = re.search(r"^muxa\s+(\S+)", capture(["brew", "services", "list"]) if have("brew") else "", re.M)
    if brew_status and brew_status.group(1) not in ("none", "stopped"):
        m.run(["brew", "services", "stop", "muxa"], "stop brew service muxa")
        NEW_SERVICES.append(("brew", Path("tend"), "tend"))
    # Only this user's daemon: on a shared host another account's muxad is not ours.
    if capture(["pgrep", "-u", str(UID), "-x", "muxad"]).strip():
        m.run(["pkill", "-u", str(UID), "-x", "muxad"], "stop the running muxad")
        if m.apply:
            time.sleep(1)
            if capture(["pgrep", "-u", str(UID), "-x", "muxad"]).strip():
                m.note("muxad is still running; stop it before starting tendd, or it keeps writing Muxa's directories.")


# Services moved to their Tend names, started once everything else is done.
NEW_SERVICES: list[tuple[str, Path, str]] = []


def convert_services(m: Migration):
    """After the directories moved (so MOVES is known): rewrite the stopped
    Muxa jobs under their Tend names."""
    if MACOS:
        agents = HOME / "Library/LaunchAgents"
        for label in ("dev.open330.muxad", "dev.open330.muxa-restore"):
            plist = agents / f"{label}.plist"
            if plist.exists():
                move_launchd_job(m, plist, agents / f"{full_rename(label)}.plist")
    roots = [xdg("XDG_CONFIG_HOME", HOME / ".config") / "systemd/user",
             xdg("XDG_DATA_HOME", HOME / ".local/share") / "systemd/user"]
    for unit in ("muxad.service", "muxa-restore.service"):
        new_unit = full_rename(unit)
        for root in roots:
            if (root / unit).is_file():
                move_systemd_unit(m, root / unit, root / new_unit)
        for root in roots:
            if (root / f"{unit}.d").is_dir():
                program = move_systemd_dropins(m, root / f"{unit}.d", root / f"{new_unit}.d")
                if program:  # a drop-in ExecStart= overrides the unit's for the start check
                    for i, (kind, path, _) in enumerate(NEW_SERVICES):
                        if kind == "systemd" and path.name == new_unit:
                            NEW_SERVICES[i] = (kind, path, program)


def move_launchd_job(m: Migration, old: Path, new: Path):
    """Keep the job's environment (a hand-tuned PATH, say) and settings;
    rename its label, program and log paths."""
    if new.exists():
        m.note(f"{new} already exists, so {old} was left in place. Remove it once tend works.")
        return
    job = plistlib.loads(old.read_bytes())
    job["Label"] = full_rename(job.get("Label", ""))
    args = job.get("ProgramArguments") or []
    if args:
        job["ProgramArguments"] = [rename_program_path(args[0])] + [surgical_rename(a) for a in args[1:]]
    if "Program" in job:
        job["Program"] = rename_program_path(job["Program"])
    if isinstance(job.get("EnvironmentVariables"), dict):
        job["EnvironmentVariables"] = {ENV_NAME.sub(r"TEND_\1", k): surgical_rename(v) if isinstance(v, str) else v
                                       for k, v in job["EnvironmentVariables"].items()}
    for key in ("StandardOutPath", "StandardErrorPath", "WorkingDirectory"):
        if isinstance(job.get(key), str):
            job[key] = surgical_rename(job[key])
    program = (job.get("ProgramArguments") or [job.get("Program", "")])[0]
    m.step(f"move launchd job {old.name} → {new.name} (runs {program})")
    if m.apply:
        new.write_bytes(plistlib.dumps(job))
        os.chmod(new, old.stat().st_mode & 0o7777)
        old.rename(old.with_name(f"{old.name}.muxa-migrate-{STAMP}"))
    NEW_SERVICES.append(("launchd", new, program))


def systemd_text(text: str) -> tuple[str, str]:
    """Rename a unit file or drop-in: Exec lines get the executable renamed by
    file name (keeping systemd quoting), everything else the surgical
    rename (MUXA_* variables, moved paths). Returns the text and the first
    executable."""
    lines, program = [], ""
    for line in text.splitlines(keepends=True):
        exec_line = re.match(r"(\s*Exec\w*=[-@:+!]*)(?:\"([^\"]*)\"|'([^']*)'|(\S+))(.*)", line, re.S)
        if exec_line:
            raw = next(g for g in exec_line.group(2, 3, 4) if g is not None)
            quote = '"' if exec_line.group(2) is not None else "'" if exec_line.group(3) is not None else ""
            renamed = rename_program_path(raw)
            line = exec_line.group(1) + quote + renamed + quote + surgical_rename(exec_line.group(5))
            program = program or renamed
        else:
            line = surgical_rename(line)
        lines.append(line)
    return "".join(lines), program


def move_systemd_unit(m: Migration, old: Path, new: Path):
    if new.exists():
        m.note(f"{new} already exists, so {old} was left in place. Remove it once tend works.")
        return
    text, program = systemd_text(old.read_text(encoding="utf-8"))
    m.step(f"move systemd unit {old.name} → {new.name}")
    if m.apply:
        atomic_write(new, text)
        old.rename(old.with_name(f"{old.name}.muxa-migrate-{STAMP}"))
    NEW_SERVICES.append(("systemd", new, program.replace("%h", str(HOME))))


def move_systemd_dropins(m: Migration, old: Path, new: Path):
    """`<unit>.d/` overrides (an Environment= line, say) can live in any user
    unit root, with or without the unit file beside them. Returns the
    ExecStart a drop-in sets, if any."""
    if new.exists():
        m.note(f"{new} already exists, so {old} was left in place. Merge them by hand.")
        return ""
    confs = sorted(old.glob("*.conf"))
    m.step(f"move systemd drop-ins {old} → {new.name}/ ({len(confs)} files)")
    program = ""
    for conf in confs:
        _, conf_program = systemd_text(conf.read_text(encoding="utf-8"))
        program = conf_program or program
    if m.apply:
        new.mkdir()
        for conf in confs:
            atomic_write(new / conf.name, systemd_text(conf.read_text(encoding="utf-8"))[0])
        old.rename(old.with_name(f"{old.name}.muxa-migrate-{STAMP}"))
    return program.replace("%h", str(HOME))


def start_services(m: Migration):
    """Start the moved services once the data is in place, if Tend is
    installed where they expect it."""
    if not NEW_SERVICES:
        return
    print("\nStart Tend services")
    reloaded = False
    for kind, path, program in NEW_SERVICES:
        if program and "/" in program and not os.path.exists(os.path.expanduser(program)):
            m.note(f"{path.name} runs {program}, which is not installed yet. Install Tend, then start it "
                   + (f"with: launchctl bootstrap gui/{UID} '{path}'" if kind == "launchd"
                      else f"with: systemctl --user enable --now {path.name}"))
            continue
        if kind == "brew":
            if "tend" in capture(["brew", "list", "--formula"]).split():
                m.run(["brew", "services", "start", "tend"], "start brew service tend")
            else:
                m.note("Muxa ran as a brew service. Install Tend and start it: "
                       "brew install open330/tap/tend && brew services start tend")
            continue
        if kind == "launchd":
            m.run(["launchctl", "bootstrap", f"gui/{UID}", str(path)], f"start launchd job {path.stem}")
        elif not systemd_user_available():
            m.note(f"{path.name} was moved, but there is no systemd user manager here (a container, or no login "
                   f"session). Start the daemon with: tend daemon start")
        else:
            if not reloaded:
                m.run(["systemctl", "--user", "daemon-reload"], "reload systemd user units")
                reloaded = True
            m.run(["systemctl", "--user", "enable", "--now", path.name], f"enable and start {path.name}")


def move_directories(m: Migration) -> list[Path]:
    print("\nDirectories")
    if WINDOWS:
        # Tend reads config and data from %APPDATA% and keeps its socket and
        # app state under %LOCALAPPDATA%; XDG overrides win, as in tend.
        roots = [xdg("XDG_CONFIG_HOME", APPDATA), xdg("XDG_DATA_HOME", APPDATA), LOCALAPPDATA]
        pairs = [(root / "muxa", root / "tend") for root in dict.fromkeys(roots)]
    elif MACOS:
        support = HOME / "Library/Application Support"
        data, cfg = xdg("XDG_DATA_HOME", support), xdg("XDG_CONFIG_HOME", support)
        pairs = [(data / "muxa", data / "tend"), (HOME / "Library/Caches/muxa", HOME / "Library/Caches/tend")]
        if cfg != data:
            pairs.append((cfg / "muxa", cfg / "tend"))
    else:
        pairs = [(xdg(v, d) / "muxa", xdg(v, d) / "tend") for v, d in (
            ("XDG_DATA_HOME", HOME / ".local/share"),
            ("XDG_CONFIG_HOME", HOME / ".config"),
            ("XDG_CACHE_HOME", HOME / ".cache"))]
    for src, dst in pairs:
        m.move(src, dst)
    return [dst for _, dst in pairs]


def rewrite_own_files(m: Migration, dirs: list[Path]):
    print("\nTend's own files")
    for base in dirs:
        # When only planning, nothing has moved yet: read the source.
        look = base if base.exists() else base.with_name("muxa")
        if not look.exists():
            continue
        bundle = look / "agent-integration"
        old_skill = bundle / "skills/muxa-collaboration"
        if old_skill.exists():
            m.step(f"rename {old_skill.name} → tend-collaboration in {bundle}")
            if m.apply:
                old_skill.rename(bundle / "skills/tend-collaboration")
        # config.toml and agent definitions hold user values (cwd, commands,
        # fleet destinations): rename only Muxa's own entries in them.
        m.edit(look / "config.toml", config_toml, validate=valid_toml)
        for path in sorted((look / "agents").glob("*.toml")) if (look / "agents").exists() else []:
            m.edit(path, surgical_rename, validate=valid_toml)
        m.edit_json(bundle / "manifest.json", fix_manifest)
        # The bootstrap and skill documents are Muxa's text throughout.
        m.edit(bundle / "bootstrap.md", full_rename)
        skills = bundle / "skills"
        for path in sorted(skills.rglob("*.md")) if skills.exists() else []:
            m.edit(path, full_rename)


def codex_homes(extra: list[str]) -> list[Path]:
    homes = [Path(os.environ.get("CODEX_HOME") or HOME / ".codex")] + [Path(p).expanduser() for p in extra]
    if WINDOWS:
        homes += [HOME / ".codex"] + aas_homes(("config.toml", "hooks.json", "AGENTS.md"))
    seen, out = set(), []
    for h in homes:
        if h.exists() and h.resolve() not in seen:
            seen.add(h.resolve())
            out.append(h)
    return out


def fix_mcp_entry(entry):
    if not isinstance(entry, dict):
        return entry
    out = {k: (surgical_rename(rename_program_path(v)) if k == "command" and isinstance(v, str)
               else json_strings(v, surgical_rename)) for k, v in entry.items()}
    if isinstance(out.get("env"), dict):
        out["env"] = {ENV_NAME.sub(r"TEND_\1", k): v for k, v in out["env"].items()}
    return out


def fix_manifest(manifest):
    """The integration manifest is what `tend init` compares against: an asset
    record holds the generated document itself (renamed in full, like the
    file), an MCP record holds server entries whose env keys are variable
    names (MUXA_MCP_BINARY_REVISION must become TEND_…, or init sees the
    registration as changed); paths and link targets get the usual rename."""
    for record in manifest.get("records", []) if isinstance(manifest, dict) else []:
        if not isinstance(record, dict):
            continue
        kind = record.get("kind")
        for key, value in list(record.items()):
            if key in ("kind", "component", "host"):
                continue
            if kind == "asset" and key in ("installed", "previous") and isinstance(value, str):
                record[key] = full_rename(value)
            elif kind == "mcp" and key in ("installed", "previous", "before_apply"):
                record[key] = fix_mcp_entry(value)
            else:
                record[key] = json_strings(value, surgical_rename)
    return manifest


def claude_homes(extra: list[str]) -> list[Path]:
    homes = [HOME / ".claude"]
    if os.environ.get("CLAUDE_CONFIG_DIR"):
        homes.append(Path(os.environ["CLAUDE_CONFIG_DIR"]))
    homes += [Path(p).expanduser() for p in extra]
    homes += aas_homes(("settings.json", ".claude.json", "CLAUDE.md"))
    seen, out = set(), []
    for h in homes:
        if h.exists() and h.resolve() not in seen:
            seen.add(h.resolve())
            out.append(h)
    return out


def fix_mcp_servers(m: Migration, where: Path, servers):
    if not isinstance(servers, dict) or "muxa" not in servers:
        return servers
    if "tend" in servers:
        m.note(f"{where} already has an MCP server named tend; its muxa entry was left in place. Remove it once tend works.")
        return servers
    entry = servers.pop("muxa")
    if isinstance(entry, dict):
        entry = {k: (surgical_rename(rename_program_path(v)) if k == "command" and isinstance(v, str)
                     else json_strings(v, surgical_rename)) for k, v in entry.items()}
        if isinstance(entry.get("env"), dict):
            entry["env"] = {ENV_NAME.sub(r"TEND_\1", k): v for k, v in entry["env"].items()}
    servers["tend"] = entry
    return servers


MCP_HEADER = r"\[\s*mcp_servers\s*\.\s*(?:{name}|\"{name}\"|'{name}')\s*(\]|\.)"


def migrate_codex_toml(m: Migration, path: Path):
    def transform(text: str) -> str:
        original = text
        text = drop_duplicate_codex_hooks(m, path, text)
        if text is None:
            return original
        if any(is_old_command(c) for c in re.findall(r"\bcommand\s*=\s*[\"'](muxa[^\"'\n]*)", text)):
            m.note(f"{path}: Codex asks once to trust the renamed hooks; approve them.")
        has_tend = re.search(r"(?m)^\s*" + MCP_HEADER.format(name="tend"), text) is not None
        if tomllib is not None:
            with contextlib.suppress(tomllib.TOMLDecodeError):
                has_tend = "tend" in (tomllib.loads(text).get("mcp_servers") or {})
        if not has_tend:  # dotted keys: mcp_servers.muxa.command = …
            text = re.sub(r"\bmcp_servers\s*\.\s*(?:muxa|\"muxa\"|'muxa')\s*\.", "mcp_servers.tend.", text)
        out, kept_old = [], False
        for chunk in re.split(r"(?m)^(?=\s*\[)", text):
            header = chunk.lstrip().split("\n", 1)[0]
            in_mcp = re.match(r"\[\s*mcp_servers\b", header) is not None
            if re.match(MCP_HEADER.format(name="muxa"), header):
                if has_tend:
                    kept_old = True
                    out.append(chunk)  # both exist: leave the old server for the user
                    continue
                chunk = re.sub(MCP_HEADER.format(name="muxa"), r"[mcp_servers.tend\1", chunk, count=1)
            # An MCP server's command is an executable path; a hook's is a command line.
            # An MCP server's command is an executable path; a hook's is a
            # command line. Inline (`mcp_servers = { muxa = { … } }`) and
            # dotted (`mcp_servers.muxa.command = …`) spellings count as MCP.
            lines = []
            for line in chunk.splitlines(keepends=True):
                if has_tend and re.search(r"\bmcp_servers\s*\.\s*(?:muxa|\"muxa\"|'muxa')\s*\.", line):
                    kept_old = True
                    lines.append(line.replace("muxa", "\0MUXA\0"))  # left as is (restored below)
                    continue
                rename = rename_program_path if in_mcp or re.search(r"\bmcp_servers\b", line) else rename_executable
                lines.append(re.sub(r"(\bcommand\s*=\s*)([\"'])(.*?)\2",
                                    lambda mm, f=rename: mm.group(1) + mm.group(2) + f(mm.group(3)) + mm.group(2), line))
            out.append(surgical_rename("".join(lines)).replace("\0MUXA\0", "muxa"))
        if kept_old:
            m.note(f"{path} already has [mcp_servers.tend]; [mcp_servers.muxa] was left in place. Remove it once tend works.")
        return "".join(out)
    def valid(text: str) -> bool:
        """Parses, and no migrated MCP server still runs a Muxa binary."""
        if not valid_toml(text):
            return False
        servers = tomllib.loads(text).get("mcp_servers") or {}
        stale = [name for name, entry in servers.items() if name != "muxa" and isinstance(entry, dict)
                 and OLD_PROGRAM.fullmatch(re.split(r"[\\/]", str(entry.get("command", "")))[-1])]
        if stale:
            m.note(f"{path}: MCP server {', '.join(stale)} would still run a Muxa binary; left unchanged. Edit it by hand.")
            return False
        return True
    m.edit(path, transform, validate=valid)


STATE_HEADER = re.compile(r"^(\s*\[\s*hooks\s*\.\s*state\s*\.\s*)([\"'])(.*):([a-z_]+):(\d+):(\d+)\2(\s*\].*)",
                          re.S)


def group_commands(group) -> list[str]:
    entries = group.get("hooks") if isinstance(group, dict) else None
    return [str(h.get("command", "")) for h in entries or [] if isinstance(h, dict)]


def drop_duplicate_codex_hooks(m: Migration, path: Path, text: str) -> str:
    """Codex's `[[hooks.<Event>]]` groups that run Muxa where a Tend group
    already runs the same event: cut them out, and move the trust records
    (`[hooks.state.'<file>:<event>:<group>:<hook>']`) of the groups after
    them, so Codex still trusts Tend's hooks."""
    if tomllib is None:
        return text
    try:
        hooks = tomllib.loads(text.lstrip("\ufeff")).get("hooks")
    except tomllib.TOMLDecodeError:
        return text
    if not isinstance(hooks, dict):
        return text
    removed: dict[str, list[int]] = {}
    for event, groups in hooks.items():
        if event == "state" or not isinstance(groups, list):
            continue
        have_already = tend_commands(groups)
        for index, group in enumerate(groups):
            commands = group_commands(group)
            doubled = [c for c in commands
                       if is_old_command(c) and (matcher_of(group), renamed_command(c)) in have_already]
            if doubled and len(doubled) == len(commands):
                removed.setdefault(event, []).append(index)
            elif doubled:
                m.note(f"{path}: a {event} hook group runs both a duplicated Muxa hook and another command; "
                       f"remove the Muxa line by hand so the Tend hook does not run twice.")
    if not removed:
        return text
    snake = {re.sub(r"(?<!^)(?=[A-Z])", "_", event).lower(): gone for event, gone in removed.items()}
    own = os.path.normcase(os.path.abspath(path))
    out, seen, dropping = [], {}, None
    for chunk in re.split(r"(?m)^(?=[ \t]*\[)", text):
        header = chunk.split("\n", 1)[0]
        group = re.match(r"\s*\[\[\s*hooks\s*\.\s*[\"']?(\w+)[\"']?\s*\]\]", header)
        if group:
            event = group.group(1)
            index = seen[event] = seen.get(event, -1) + 1
            dropping = event if index in removed.get(event, []) else None
        elif not (dropping and re.match(r"\s*\[\[?\s*hooks\s*\.\s*[\"']?" + dropping + r"[\"']?\s*\.", header)):
            dropping = None
        if dropping:
            continue
        state = STATE_HEADER.match(chunk)
        if state and state.group(4) in snake:
            key = state.group(3).replace("\\\\", "\\") if state.group(2) == '"' else state.group(3)
            if os.path.normcase(os.path.abspath(key)) == own:
                index = int(state.group(5))
                if index in snake[state.group(4)]:
                    continue
                shifted = index - sum(1 for i in snake[state.group(4)] if i < index)
                chunk = (f"{state.group(1)}{state.group(2)}{state.group(3)}:{state.group(4)}:{shifted}:"
                         f"{state.group(6)}{state.group(2)}{state.group(7)}")
        out.append(chunk)
    result = "".join(out)
    expected = {event: [g for i, g in enumerate(groups) if i not in removed.get(event, [])]
                for event, groups in hooks.items() if event != "state"}
    try:
        got = tomllib.loads(result.lstrip("\ufeff")).get("hooks") or {}
    except tomllib.TOMLDecodeError:
        got = None
    if got is None or any(got.get(event, []) != groups for event, groups in expected.items()):
        m.note(f"{path}: could not remove the duplicated Muxa hooks safely; left unchanged. Edit it by hand.")
        return None
    return result


def migrate_agents(m: Migration, extra_claude: list[str], extra_codex: list[str]):
    print("\nAgent integrations")
    homes = claude_homes(extra_claude)
    for home in homes:
        def fix_settings(d):
            if "hooks" in d:
                d["hooks"] = fix_hooks(d["hooks"])
            if "statusLine" in d:
                d["statusLine"] = fix_commands(d["statusLine"])
            return d
        m.edit_json(home / "settings.json", fix_settings)
        if WINDOWS:
            m.edit_json(home / "settings.local.json", fix_settings)
        m.edit(home / "CLAUDE.md", surgical_rename)
        migrate_skill_link(m, home / "skills")
    for claude_json in dict.fromkeys([HOME / ".claude.json", *[h / ".claude.json" for h in homes]]):
        def fix(d, where=claude_json):
            if "mcpServers" in d:
                d["mcpServers"] = fix_mcp_servers(m, where, d["mcpServers"])
            for proj in (d.get("projects") or {}).values():
                if isinstance(proj, dict) and "mcpServers" in proj:
                    proj["mcpServers"] = fix_mcp_servers(m, where, proj["mcpServers"])
            return d
        m.edit_json(claude_json, fix)

    for codex in codex_homes(extra_codex):
        migrate_codex_toml(m, codex / "config.toml")
        m.edit_json(codex / "hooks.json",
                    lambda d: {**d, **({"hooks": fix_hooks(d["hooks"])} if "hooks" in d else {})})
        for name in ("AGENTS.md", "AGENTS.override.md"):
            m.edit(codex / name, surgical_rename)
    migrate_skill_link(m, HOME / ".agents/skills")

    m.edit_json(HOME / ".gemini/settings.json",
                lambda d: {**d, **({"hooks": fix_hooks(d["hooks"])} if "hooks" in d else {})})

    def fix_agy(d):
        if isinstance(d, dict) and "muxa" in d:
            if "tend" in d:
                m.note(f"{HOME / '.gemini/config/hooks.json'} already has tend hooks; its muxa hooks were left in place.")
            else:
                d["tend"] = fix_commands(d.pop("muxa"))
        return d
    m.edit_json(HOME / ".gemini/config/hooks.json", fix_agy)

    plugins = (HOME / "Library/Application Support" if MACOS else xdg("XDG_CONFIG_HOME", HOME / ".config")) / "opencode/plugins"
    old_plugin, new_plugin = plugins / "muxa.ts", plugins / "tend.ts"
    if old_plugin.exists():
        if new_plugin.exists():
            m.note(f"{new_plugin} already exists, so {old_plugin} was left in place. Delete it once tend works.")
        else:
            m.step(f"move {old_plugin} → {new_plugin.name}")
            if m.apply:
                atomic_write(new_plugin, full_rename(old_plugin.read_text(encoding="utf-8")))
                old_plugin.rename(old_plugin.with_name(f"muxa.ts.muxa-migrate-{STAMP}"))


def migrate_skill_link(m: Migration, skills_dir: Path):
    old = skills_dir / "muxa-collaboration"
    if not old.is_symlink():
        if old.exists():
            m.note(f"{old} is a real directory, not Muxa's symlink; left in place.")
        return
    new = skills_dir / "tend-collaboration"
    if new.exists() or new.is_symlink():
        m.note(f"{new} already exists; remove the old {old} link once tend works.")
        return
    target = surgical_rename(os.readlink(old)).replace("muxa-collaboration", "tend-collaboration")
    m.step(f"relink {new} → {target}")
    if m.apply:
        try:
            new.symlink_to(target, target_is_directory=True)
        except OSError as err:
            m.note(f"could not create the link {new} ({err}); run tend init to install the skill.")
            return
        old.unlink()


def migrate_shell_and_tmux(m: Migration):
    print("\nShell and tmux configuration")
    for rc in (HOME / ".zshrc", HOME / ".zprofile", HOME / ".zshenv", HOME / ".bashrc", HOME / ".bash_profile",
               HOME / ".profile", HOME / ".config/fish/config.fish"):
        m.edit(rc, surgical_rename)
    if WINDOWS:
        for profile in powershell_profiles():
            m.edit(profile, surgical_rename)
        if m.edit(APPDATA / "rmux/rmux.conf", surgical_rename):
            EDITED_MUX_CONFS.append(APPDATA / "rmux/rmux.conf")
    for conf in (HOME / ".tmux.conf", xdg("XDG_CONFIG_HOME", HOME / ".config") / "tmux/tmux.conf", HOME / ".rmux.conf"):
        if m.edit(conf, surgical_rename):
            EDITED_MUX_CONFS.append(conf)


EDITED_MUX_CONFS: list[Path] = []


def mux_servers() -> list[list[str]]:
    """Command prefixes for every multiplexer server to migrate: the default
    tmux and rmux servers and tmux on an explicitly configured socket."""
    servers = [[mux] for mux in ("tmux", "rmux") if have(mux)]
    if have("tmux"):
        for var in ("MUXA_TMUX_SOCKET", "TEND_TMUX_SOCKET"):
            prefix = ["tmux", "-S", os.environ[var]] if os.environ.get(var) else None
            if prefix and prefix not in servers:
                servers.append(prefix)
    return servers


def reload_mux_configs(m: Migration):
    """A running tmux/rmux server keeps the old key bindings (prefix+s runs
    `muxa watch`) until it re-reads its config, as `tend init` makes it do."""
    for prefix in mux_servers():
        if not capture(prefix + ["list-sessions", "-F", "#{session_id}"]).strip():
            continue
        for conf in EDITED_MUX_CONFS:
            if conf.name in (".rmux.conf", "rmux.conf") and prefix[0] != "rmux":
                continue
            m.run(prefix + ["source-file", str(conf)], f"{' '.join(prefix)}: reload {conf}")


# Global multiplexer variables whose values are paths or backend names.
SAFE_GLOBAL_ENV = {"MUXA_SOCKET", "MUXA_CONFIG", "MUXA_HOST", "MUXA_HOSTS", "MUXA_TMUX_SOCKET"}


def migrate_live_tmux(m: Migration):
    """Copy @muxa_* user options on live sessions/windows/panes to @tend_*,
    so running Work keeps its identity, then unset the old ones."""
    print("\nLive tmux and rmux options")
    servers = mux_servers()
    for tmux in servers:
        sessions = capture(tmux + ["list-sessions", "-F", "#{session_id}"]).split()
        if not sessions:
            continue
        windows = capture(tmux + ["list-windows", "-a", "-F", "#{window_id}"]).split()
        panes = capture(tmux + ["list-panes", "-a", "-F", "#{pane_id}"]).split()
        targets = [([], t) for t in sessions] + [(["-w"], t) for t in windows] + [(["-p"], t) for t in panes]
        found = []
        for scope, target in targets:
            for line in capture(tmux + ["show-options"] + scope + ["-t", target]).splitlines():
                name = line.split(" ", 1)[0]
                if name.startswith(("@muxa_", "@muxa-")):
                    found.append((scope, target, name))
        if found:
            m.step(f"{' '.join(tmux)}: rename {len(found)} @muxa_* options to @tend_*")
            if m.apply:
                for scope, target, name in found:
                    value = capture(tmux + ["show-options"] + scope + ["-qv", "-t", target, name]).rstrip("\n")
                    new_name = TMUX_OPTION.sub(r"@tend\1", name)
                    subprocess.run(tmux + ["set-option"] + scope + ["-t", target, new_name, value], capture_output=True)
                    subprocess.run(tmux + ["set-option"] + scope + ["-u", "-t", target, name], capture_output=True)
        # MUXA_SOCKET, MUXA_HOST(S)… in the server's global environment are
        # inherited by every agent it starts: move them all.
        # Only variables known to hold no secret are moved (their values go on
        # a command line and into this output); any other MUXA_* (a dashboard
        # token, say) is reported by name for you to move.
        for name, value in re.findall(r"^(MUXA_[A-Z0-9_]+)=(.*)$", capture(tmux + ["show-environment", "-g"]), re.M):
            new_name = ENV_NAME.sub(r"TEND_\1", name)
            if name not in SAFE_GLOBAL_ENV:
                m.note(f"{' '.join(tmux)}: {name} in the global environment was left as is (it may hold a secret). "
                       f"Set {new_name} yourself and unset {name}.")
                continue
            new_value = surgical_rename(value)
            m.step(f"{' '.join(tmux)}: {new_name}={new_value} in the global environment")
            if m.apply:
                subprocess.run(tmux + ["set-environment", "-g", new_name, new_value], capture_output=True)
                subprocess.run(tmux + ["set-environment", "-gu", name], capture_output=True)


def migrate_macos_app(m: Migration, keychain: str | None):
    if not MACOS:
        return
    print("\nmacOS app")
    raw = subprocess.run(["defaults", "export", "dev.muxa.mac", "-"], capture_output=True)
    if raw.returncode == 0 and raw.stdout:
        old = plistlib.loads(raw.stdout)
        current = subprocess.run(["defaults", "export", "dev.tend.mac", "-"], capture_output=True)
        merged = plistlib.loads(current.stdout) if current.returncode == 0 and current.stdout else {}
        added = 0
        for key, value in old.items():
            new_key = re.sub(r"^Muxa", "Tend", re.sub(r"^muxa\.", "tend.", key))
            if new_key not in merged:
                merged[new_key] = value
                added += 1
        if added:
            m.step(f"copy {added} preferences from dev.muxa.mac to dev.tend.mac")
            if m.apply:
                with tempfile.NamedTemporaryFile(suffix=".plist", delete=False) as fh:
                    fh.write(plistlib.dumps(merged))
                subprocess.run(["defaults", "import", "dev.tend.mac", fh.name], check=True)
                os.unlink(fh.name)
    migrate_keychain(m, keychain)
    for app in (Path("/Applications/Muxa.app"), HOME / "Applications/Muxa.app"):
        if app.exists():
            m.note(f"{app} is still installed. Quit it and move it to the Trash once Tend.app works.")


def keychain_accounts(service: str, keychain: str | None) -> set[str]:
    dump = capture(["security", "dump-keychain"] + ([keychain] if keychain else []))
    accounts, item = set(), {}
    for line in dump.splitlines() + ["keychain: end"]:
        if line.startswith("keychain:"):
            if item.get("svce") == service and item.get("acct"):
                accounts.add(item["acct"])
            item = {}
        found = re.search(r'"(acct|svce)"<blob>="([^"]*)"', line)
        if found:
            item[found.group(1)] = found.group(2)
    return accounts


def security_quote(value: str) -> str:
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def migrate_keychain(m: Migration, keychain: str | None):
    """Ask provider API keys move from dev.muxa.mac.ask-provider to
    dev.tend.mac.ask-provider. A key already saved under Tend wins. The
    secret goes to `security -i` on stdin, never on a command line."""
    kc = [keychain] if keychain else []
    existing = keychain_accounts(NEW_SERVICE, keychain)
    for account in sorted(keychain_accounts(OLD_SERVICE, keychain)):
        if account in existing:
            continue  # Tend already has its own key for this provider
        m.step(f"copy Ask API key {account} to the {NEW_SERVICE} keychain service")
        if not m.apply:
            continue
        secret = subprocess.run(["security", "find-generic-password", "-s", OLD_SERVICE, "-a", account, "-w"] + kc,
                                capture_output=True, text=True)
        if secret.returncode != 0:
            m.note(f"Could not read the {account} key; enter it again in Tend › Settings › Ask.")
            continue
        command = " ".join(["add-generic-password", "-s", security_quote(NEW_SERVICE), "-a", security_quote(account),
                            "-w", security_quote(secret.stdout.rstrip("\n"))] + [security_quote(k) for k in kc]) + "\n"
        added = subprocess.run(["security", "-i"], input=command, capture_output=True, text=True)
        if added.returncode != 0 or account not in keychain_accounts(NEW_SERVICE, keychain):
            m.note(f"Could not save the {account} key under Tend; enter it again in Tend › Settings › Ask.")


def report_custom_jobs(m: Migration):
    """Your own launchd jobs, systemd units and crontab entries are not
    Muxa's to rename, but one that runs muxa (directly or through a script)
    stops working once Muxa is removed: list every one that mentions it."""
    known = {"dev.open330.muxad.plist", "dev.open330.muxa-restore.plist", "muxad.service", "muxa-restore.service",
             "dev.open330.tendd.plist", "dev.open330.tend-restore.plist", "tendd.service", "tend-restore.service"}
    candidates = []
    if MACOS:
        candidates += sorted((HOME / "Library/LaunchAgents").glob("*.plist"))
    for base in (xdg("XDG_CONFIG_HOME", HOME / ".config"), xdg("XDG_DATA_HOME", HOME / ".local/share")):
        candidates += sorted((base / "systemd/user").glob("*.service")) if (base / "systemd/user").exists() else []
    for path in candidates:
        if path.name in known or ".muxa-migrate-" in path.name:
            continue
        with contextlib.suppress(OSError):
            data = path.read_bytes()
            if path.suffix == ".plist":
                with contextlib.suppress(Exception):
                    data = json.dumps(plistlib.loads(data)).encode()
            if b"muxa" in data.lower():
                m.note(f"{path} mentions muxa. It is your own job, so it was left as is; "
                       f"if it runs Muxa, point it at tend.")
    cron = capture(["crontab", "-l"]) if have("crontab") else ""
    for line in cron.splitlines():
        if not line.lstrip().startswith("#") and "muxa" in line.lower():
            m.note(f"a crontab entry mentions muxa: {line.strip()[:100]}")


def report_leftovers(m: Migration):
    env = sorted(k for k in os.environ if k.startswith("MUXA_"))
    if env:
        m.note("This shell still exports " + ", ".join(env) + ". Open a new shell after migrating.")
    if WINDOWS:
        report_windows_leftovers(m)
        return
    for name in ("muxa", "muxad"):
        path = shutil.which(name)
        if path:
            how = ("brew uninstall muxa" if "Cellar" in os.path.realpath(path) or "homebrew" in path
                   else "cargo uninstall muxa-cli muxad, or delete the file")
            m.note(f"{path} is still on PATH. Remove it once Tend works ({how}).")
    if not shutil.which("tend"):
        m.note("`tend` is not on PATH yet. Install it first: brew install open330/tap/tend")


def main() -> int:
    parser = argparse.ArgumentParser(description="Move an existing Muxa install over to Tend.")
    parser.add_argument("--apply", action="store_true", help="make the changes (default: only show them)")
    parser.add_argument("--verbose", "-v", action="store_true", help="show each changed line")
    parser.add_argument("--claude-home", action="append", default=[], metavar="DIR",
                        help="another Claude Code config dir to migrate (repeatable)")
    parser.add_argument("--codex-home", action="append", default=[], metavar="DIR",
                        help="another Codex config dir (CODEX_HOME) to migrate (repeatable)")
    parser.add_argument("--skip-tmux", action="store_true", help="leave live tmux sessions alone")
    parser.add_argument("--only-files", action="store_true",
                        help="only move directories and rewrite files; leave services, live tmux, "
                             "macOS preferences and the keychain alone")
    parser.add_argument("--keychain", metavar="PATH", help=argparse.SUPPRESS)  # tests use a scratch keychain
    parser.add_argument("--only-keychain", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    for stream in (sys.stdout, sys.stderr):  # a cp949 console has no "✓"
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(errors="replace")

    m = Migration(apply=args.apply, verbose=args.verbose)
    print("Migrating Muxa → Tend" + ("" if args.apply else " (plan only; pass --apply to make these changes)"))
    if args.only_keychain:
        migrate_keychain(m, args.keychain)
        print(f"{m.done} keychain changes" + ("" if args.apply else " planned"))
        return 0
    if redirected_profile() and not args.only_files:
        args.only_files = True
        m.note("The profile folders are not this account's own, so processes, scheduled tasks and live "
               "rmux sessions were left alone.")
    if not args.only_files:
        stop_services(m)
    elif WINDOWS and args.apply and not redirected_profile():
        m.daemon_left_running = any(p["Name"].lower() == "muxad.exe" for p in muxa_processes(m))
    dirs = move_directories(m)
    if not args.only_files:
        convert_services(m)
    rewrite_own_files(m, dirs)
    migrate_agents(m, args.claude_home, args.codex_home)
    migrate_shell_and_tmux(m)
    if not (args.skip_tmux or args.only_files):
        migrate_live_tmux(m)
        reload_mux_configs(m)
    if not args.only_files:
        migrate_macos_app(m, args.keychain)
        start_services(m)
    report_custom_jobs(m)
    report_leftovers(m)

    print()
    if m.done == 0:
        print("Nothing from Muxa found on this machine.")
    elif args.apply:
        print(f"Done: {m.done} changes. Backups end in .muxa-migrate-{STAMP}.")
        print("Next: open a new shell and restart your agents so their hooks and MCP server call `tend`.")
        if WINDOWS:
            print("Install or upgrade Tend with install-tend.ps1, which registers tendd at logon.")
        elif not NEW_SERVICES and not args.only_files:
            print("No Muxa service was found to move; run `tend init` to install the tendd service.")
    else:
        print(f"{m.done} changes planned. Run again with --apply to make them.")
    if m.notes:
        print("\nCheck by hand:")
        for note in m.notes:
            print("  - " + note)
    return 0


if __name__ == "__main__":
    sys.exit(main())
