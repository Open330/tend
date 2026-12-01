#!/usr/bin/env python3
"""Drive one newcomer task with a real provider in the fresh profile.

    walk.py AGENT OUT_DIR [--checkout]

Types into the terminal stand-in (a tmux server outside Tend's own
TMUX_TMPDIR) the way a person would: `tend new --worktree "Write a greeting
in greeting.txt" --agent AGENT`, answers each setup or first-run dialog
(every one is a detour, logged with its time), then accepts the result,
creates the PR (stand-in gh) and cleans up. Times every phase.
"""
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

AGENT = sys.argv[1]
OUT = Path(sys.argv[2])
CHECKOUT = "--checkout" in sys.argv
OUT.mkdir(parents=True, exist_ok=True)
FRR = Path(os.environ["FRR"])
HOME = Path(os.environ["HOME"])
TERM = str(FRR / "term.sock")
PROMPT = "Write a greeting in greeting.txt"
LIMIT = int(os.environ.get("WALK_LIMIT_SECONDS", "600"))
T0 = time.time()
timeline, detours = {}, []


def now():
    return round(time.time() - T0, 1)


def log(msg):
    line = f"[{now():6.1f}s] {msg}"
    print(line, flush=True)
    with open(OUT / "walk.log", "a") as f:
        f.write(line + "\n")


def mark(phase):
    if phase not in timeline:
        timeline[phase] = now()
        log(f"phase {phase}")


def detour(what):
    detours.append({"at": now(), "what": what})
    log(f"detour: {what}")


def keys(*k):
    subprocess.run(["tmux", "-S", TERM, "send-keys", "-t", "term", *k], check=False)


def screen():
    out = subprocess.run(["tmux", "-S", TERM, "capture-pane", "-p", "-t", "term"],
                         capture_output=True, text=True).stdout
    return out


def tend(*args):
    out = subprocess.run(["tend", *args], capture_output=True, text=True)
    return out.returncode, out.stdout + out.stderr


def tend_json(*args):
    code, text = tend(*args, "--json")
    try:
        return json.loads(text) if code == 0 else None
    except json.JSONDecodeError:
        return None


def finish(passed, reason=""):
    (OUT / "screen-last.txt").write_text(screen())
    result = {"agent": AGENT, "passed": passed, "reason": reason,
              "timeline": timeline, "detours": detours}
    (OUT / "result.json").write_text(json.dumps(result, indent=2))
    log(("PASS" if passed else "FAIL") + (f": {reason}" if reason else ""))
    sys.exit(0 if passed else 1)


project = HOME / f"greet-{AGENT}"
keys("clear", "Enter")
keys(f"cd {project} && tend new {'' if CHECKOUT else '--worktree '}\"{PROMPT}\" --agent {AGENT}", "Enter")
mark("typed")

# Each dialog: (pattern on screen, keys a person presses, what it is).
DIALOGS = [
    (r"Apply \d+ changes\?", ["Enter"], "Tend sets up the agent's hooks (preview, Yes)"),
    (r"Choose the text style", ["Enter"], "Claude first run: theme"),
    (r"Security notes:[\s\S]*Press Enter to continue", ["Enter"], "Claude first run: security notes"),
    (r"Yes, I trust this folder", ["Down", "Enter"], "Claude: trust this folder"),
    (r"Use Claude Code's terminal setup\?", ["Enter"], "Claude first run: terminal setup"),
    (r"Trust this folder\?[\s\S]*Trust and continue", ["Enter"], "Codex: trust this folder"),
    (r"Hooks need review[\s\S]*Trust all and continue", ["Down", "Enter"], "Codex: trust Tend's hooks"),
]
answered = set()
task, workspace, attached = None, None, False
deadline = T0 + LIMIT
while time.time() < deadline:
    text = screen()
    for pattern, press, what in DIALOGS:
        if what not in answered and re.search(pattern, text):
            answered.add(what)
            detour(what)
            keys(*press)
            time.sleep(1.5)
            break
    if "Opening it now" in text and not attached:
        attached = True
        detour("Tend opened the waiting agent's pane in this terminal")
    if task is None:
        m = re.search(r"(?:Started|Already running) task (?:\S+/)?(\S+)", text)
        if m:
            task = m.group(1)
    if workspace is None:
        # The terminal may already show the agent's pane (Tend opened it
        # for a first-run dialog): find the task in Tend instead.
        for row in (tend_json("work", "list") or {}).get("works", []) or []:
            if task in (None, row.get("work")) and f"greet-{AGENT}" in (row.get("cwd") or ""):
                task, workspace = row.get("work"), row.get("workspace")
                mark("started")
    if task:
        status = tend_json("status") or {}
        for session in status.get("sessions", []):
            for window in session.get("windows", []):
                for pane in window.get("panes", []):
                    agent = pane.get("agent") or {}
                    if (agent.get("last_prompt") and PROMPT in agent["last_prompt"]
                            and f"greet-{AGENT}" in (agent.get("cwd") or "")):
                        mark("first_prompt")
        page = tend_json("review", "list") or {}
        items = page.get("items", page) if isinstance(page, dict) else page
        mine = [i for i in items or [] if (i.get("target") or {}).get("work") == task]
        if mine:
            mark("first_result")
            break
    time.sleep(1)
else:
    if task is None:
        finish(False, "no task started")
    finish(False, "no result reached Your turn" + ("" if "first_prompt" in timeline else " (the prompt never reached the agent)"))

if attached:
    keys("C-b", "d")
    time.sleep(1)
item = mine[-1]
log(f"result: {item.get('summary', '')[:120]!r}")
code, text = tend("review", "accept", item["id"])
log(text.strip())
if code != 0 or "done" not in text:
    finish(False, "Accept did not close the task")
mark("accepted")
target = f"{workspace}/{task}"
code, text = tend("work", "pr", target, "--dry-run")
fix = re.search(r"`(git -C .+? commit -m )\"…\"`", text) or re.search(r"Commit the changes first", text)
if fix:
    # What the refusal says to do; an older build names no command.
    detour("Create PR: commit the agent's uncommitted changes first")
    tree = next((r.get("cwd") for r in (tend_json("work", "list") or {}).get("works", [])
                 if r.get("work") == task), None) or str(project)
    subprocess.run(f"git -C '{tree}' add -A && git -C '{tree}' commit -qm 'Add a greeting'",
                   shell=True, check=False)
    code, text = tend("work", "pr", target, "--dry-run")
token = re.search(r"--expect (\S+)", text)
if token:
    code, text = tend("work", "pr", target, "--expect", token.group(1))
    log(text.strip()[-300:])
    mark("pr_created" if code == 0 else "pr_failed")
else:
    log(text.strip()[-300:])
    detour("Create PR not offered: " + text.strip().splitlines()[-1][:160])
code, text = tend("work", "cleanup", target, "--dry-run")
token = re.search(r"--expect (\S+)", text)
if token:
    code, text = tend("work", "cleanup", target, "--expect", token.group(1))
    log(text.strip()[-200:])
    mark("cleaned_up" if code == 0 else "cleanup_failed")
finish("pr_created" in timeline or CHECKOUT, "" if "pr_created" in timeline else "no PR")
