#!/usr/bin/env python3
"""Tend arrives in a tmux someone already works in (C7-C).

    existing.py OUT_DIR     (run by existing-tmux.sh, which sets FRR etc.)

1. The person's tmux (`tmux -L person -f /dev/null`, inside the scratch
   root's TMUX_TMPDIR) gets 7 panes in 2 sessions: vim, a shell, Claude and
   Codex started by hand (their first-run dialogs answered), `tail -f`,
   `top`, `less`. A client is attached from a terminal stand-in.
2. Snapshot: pane ids, PIDs, window names, every tmux option and key, the
   agents' own PIDs. Nothing of Tend exists yet.
3. Install Tend (timed), then in the person's shell `tend status`.
4. Per agent: a real first question (Claude: a shell command in manual
   mode; Codex: a network command its sandbox must ask about). Timed: the
   question on screen, the pane in Your turn, `tend go` typed in the
   person's shell landing the client on that pane, and the row leaving
   Your turn once the person answers.
5. --hooks: `tend init --component claude-hooks,codex-hooks` (preview, Yes)
   and one more question each: the hook must own the pane (one row).
6. Snapshot again: everything must be as the person left it.

Only Tend's own output and the walk's steps are kept (`OUT/result.json`,
`OUT/walk.log`, Tend's screens), never a provider's screen. The walk and the
person's tmux get an allowlisted environment (no host provider keys).
"""
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

OUT = Path(sys.argv[1])
OUT.mkdir(parents=True, exist_ok=True)
FRR = Path(os.environ["FRR"])
HOME = Path(os.environ["HOME"])
HERE = Path(__file__).resolve().parent
AGENTS = os.environ.get("EXISTING_AGENTS", "claude codex").split()
HOOKS = bool(os.environ.get("EXISTING_HOOKS"))
P = ["tmux", "-L", "person"]
TERM = ["tmux", "-S", str(FRR / "term.sock")]
SHELL = f"bash --noprofile --rcfile {FRR}/person-rc -i"
T0 = time.time()
timeline, checks, notes = {}, {}, []


def now():
    return round(time.time() - T0, 1)


def log(msg):
    line = f"[{now():6.1f}s] {msg}"
    print(line, flush=True)
    with open(OUT / "walk.log", "a") as f:
        f.write(line + "\n")


def mark(phase, at=None):
    timeline[phase] = now() if at is None else at
    log(f"{phase}: {timeline[phase]}s")


def check(name, ok, detail=""):
    checks[name] = {"ok": bool(ok), "detail": detail}
    log(f"{'PASS' if ok else 'FAIL'} {name}" + (f" — {detail}" if detail else ""))


def tm(*args, cmd=P):
    return subprocess.run([*cmd, *args], capture_output=True, text=True).stdout


def keys(pane, *k, literal=False):
    subprocess.run([*P, "send-keys", "-t", pane, *(["-l"] if literal else []), *k], check=False)


def screen(pane, lines=60):
    text = tm("capture-pane", "-p", "-J", "-t", pane)
    rows = [r for r in text.splitlines() if r.strip()]
    return "\n".join(rows[-lines:])


def wait(pred, limit, step=0.25):
    end = time.time() + limit
    while time.time() < end:
        got = pred()
        if got:
            return got
        time.sleep(step)
    return None


def tend(*args):
    out = subprocess.run(["tend", *args], capture_output=True, text=True)
    return out.returncode, out.stdout + out.stderr


def pane_state(pane):
    code, text = tend("status", "--json")
    if code != 0:
        return None
    try:
        status = json.loads(text)
    except json.JSONDecodeError:
        return None
    for session in status.get("sessions", []):
        for window in session.get("windows", []):
            for row in window.get("panes", []):
                if row["key"]["pane_id"] == pane and row.get("agent"):
                    return row["agent"].get("state")
    return None


def waiting_rows():
    """Every agent row waiting on the person, paneless ones included; None
    when the read fails or is not the expected list of rows."""
    code, text = tend("agents", "--json")
    if code != 0:
        return None
    try:
        rows = json.loads(text)
    except json.JSONDecodeError:
        return None
    if not isinstance(rows, list) or not all(isinstance(r, dict) and "state" in r for r in rows):
        return None
    return [r for r in rows if r["state"] in ("waiting_input", "waiting_choice")]


def on_pane(row, pane):
    """The row is the person's pane: same pane id on the person's server."""
    socket = row.get("tmux_socket") or ""
    return row.get("pane") == pane and (socket == "person" or socket.endswith("/person"))


def client_pane():
    return tm("list-clients", "-F", "#{pane_id}").strip()


def snapshot():
    panes = tm("list-panes", "-a", "-F",
               "#{pane_id} #{session_name}:#{window_index}.#{pane_index} "
               "window=#{window_name} pid=#{pane_pid}").splitlines()
    options = {
        "global": tm("show-options", "-g"),
        "global-window": tm("show-options", "-gw"),
        "keys": tm("list-keys"),
    }
    for kind, flag, ids in (("pane", "-p", "#{pane_id}"), ("window", "-w", "#{window_id}"),
                            ("session", "", "#{session_id}")):
        listing = tm("list-panes" if kind == "pane" else "list-windows" if kind == "window"
                     else "list-sessions", *(["-a"] if kind != "session" else []), "-F", ids)
        for target in listing.split():
            options[f"{kind} {target}"] = tm("show-options", *([flag] if flag else []), "-t", target)
    agents = {}
    for name, pane in AGENT_PANES.items():
        pid = tm("display", "-p", "-t", pane, "#{pane_pid}").strip()
        kids = subprocess.run(["pgrep", "-P", pid], capture_output=True, text=True).stdout.split()
        agents[name] = kids
    return {"panes": panes, "options": options, "agents": agents}


def finish():
    passed = all(c["ok"] for c in checks.values())
    result = {"agents": AGENTS, "hooks_leg": HOOKS, "passed": passed, "timeline": timeline,
              "checks": checks, "notes": notes}
    (OUT / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    log("PASS" if passed else "FAIL")
    sys.exit(0 if passed else 1)


# 1. The person's tmux, before Tend exists.
(HOME / "notes.txt").write_text("todo: ship it\n")
(HOME / "app.log").write_text("".join(f"{i}\n" for i in range(200)))
# The person's tmux server (and so every shell, Claude and Codex in it)
# gets only these variables, as in signin.sh: none of this host's provider
# keys can stand in for the dedicated test accounts.
ALLOWED = ("HOME", "PATH", "LANG", "TERM", "TMPDIR", "TMUX_TMPDIR", "XDG_CONFIG_HOME",
           "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "FRR")
CLEAN = {k: os.environ[k] for k in ALLOWED if k in os.environ}
subprocess.run([*P, "-f", "/dev/null", "new-session", "-d", "-s", "work", "-n", "api",
                "-x", "200", "-y", "50", "-c", str(HOME), SHELL], check=True, env=CLEAN)
tm("set", "-g", "default-command", SHELL)
tm("split-window", "-h", "-t", "work:api", "-c", str(HOME))
tm("new-window", "-t", "work", "-n", "claude", "-c", str(HOME / "greet-claude"))
tm("new-window", "-t", "work", "-n", "codex", "-c", str(HOME / "greet-codex"))
tm("new-window", "-t", "work", "-c", str(HOME))
tm("split-window", "-v", "-t", "work:3", "-c", str(HOME))
tm("new-session", "-d", "-s", "notes", "-n", "readme", "-c", str(HOME))
ids = dict(line.split() for line in tm(
    "list-panes", "-a", "-F", "#{session_name}:#{window_index}.#{pane_index} #{pane_id}").splitlines())
EDITOR, SHELL_PANE = ids["work:0.0"], ids["work:0.1"]
AGENT_PANES = {"claude": ids["work:1.0"], "codex": ids["work:2.0"]}
time.sleep(1)
keys(EDITOR, "vi notes.txt", "Enter")
keys(ids["work:3.0"], "tail -f app.log", "Enter")
keys(ids["work:3.1"], "top -o cpu", "Enter")
keys(ids["notes:0.0"], "less notes.txt", "Enter")
# A terminal attached to the person's session (the stand-in for their app).
subprocess.run([*TERM, "-f", "/dev/null", "new-session", "-d", "-s", "term", "-x", "200", "-y", "50",
                "env -u TMUX tmux -L person attach -t work"], check=True, env=CLEAN)

# Each provider started by hand, its first-run dialogs answered.
FIRST_RUN = {
    "claude": [
        (r"Choose the text style", ["Enter"]),
        (r"Security notes:[\s\S]*Press Enter to continue", ["Enter"]),
        (r"Yes, I trust this folder", ["Up", "Enter"]),
        (r"Use Claude Code's terminal setup\?", ["Enter"]),
    ],
    "codex": [
        (r"Trust this folder\?[\s\S]*Trust and continue", ["Enter"]),
        (r"Yes, continue", ["Enter"]),
    ],
}
READY = {
    "claude": r"(?m)^\s*❯[^\n]*\n\s*─{3,}[^\n]*\n[\s\S]*(?:shortcuts|mode on)",
    "codex": r"(?m)^\s*›\s",
}
for name in AGENTS:
    keys(AGENT_PANES[name], name, "Enter")
for name in AGENTS:
    pane, answered = AGENT_PANES[name], set()

    def ready():
        text = screen(pane)
        for pattern, press in FIRST_RUN[name]:
            if pattern not in answered and re.search(pattern, text):
                answered.add(pattern)
                log(f"{name} first run: {pattern.split('[')[0].strip()!r}")
                keys(pane, *press)
                time.sleep(1.5)
                return False
        return re.search(READY[name], text) and not re.search(r"Trust this folder|Yes, I trust", text)

    if not wait(ready, 90, step=0.5):
        check(f"{name} started by hand", False, "never reached its prompt")
        finish()
if "claude" in AGENTS:
    # A person who wants to be asked: manual mode (Claude's default is auto).
    for _ in range(6):
        if "manual mode on" in screen(AGENT_PANES["claude"], 3):
            break
        keys(AGENT_PANES["claude"], "BTab")
        time.sleep(1)
log("the person's tmux is ready: " + ", ".join(tm("list-panes", "-a", "-F",
    "#{pane_id}=#{pane_current_command}").split()))
before = snapshot()

# 2-3. Install Tend; the person's first look.
t = time.time()
subprocess.run([str(HERE / "install.sh"), os.environ.get("EXISTING_TAG") or "latest",
                os.environ.get("EXISTING_BIN") or ""], check=True)
mark("install", round(time.time() - t, 1))
notes.append(tend("--version")[1].strip())
T0 = time.time()
keys(SHELL_PANE, "clear; tend status", "Enter")
first = wait(lambda: (lambda s: s if re.search(r"Your turn|not reachable|Nothing needs", s) and
                      s.rstrip().endswith("$") else None)(screen(SHELL_PANE, 30)), 30)
mark("first_status")
(OUT / "first-status.txt").write_text(first or screen(SHELL_PANE, 30))
check("first `tend status` works", first and "not reachable" not in first,
      next((line.strip() for line in (first or "").splitlines()
            if re.search(r"Your turn|not reachable|Nothing needs", line)), "no output"))
if first and "not reachable" in first:
    # What the README's Verify section says to do next.
    keys(SHELL_PANE, "clear; tend daemon start", "Enter")
    wait(lambda: "tendd started" in screen(SHELL_PANE, 5), 20)
    notes.append("first `tend status` said daemon not reachable; ran `tend daemon start`")

QUESTION = {
    "claude": ("Run the shell command: date > stamp.txt", r"Do you want to proceed\?", ["1"]),
    "codex": ("Run this exact shell command and tell me the HTTP status: curl -sI https://example.com",
              r"Would you like to run the following command\?", ["y"]),
}


def ask(name, leg):
    pane = AGENT_PANES[name]
    prompt, dialog, answer = QUESTION[name]
    base = time.time()
    keys(pane, prompt, literal=True)
    time.sleep(0.3)
    keys(pane, "Enter")
    shown = wait(lambda: re.search(dialog, screen(pane, 25)), 120)
    if not shown:
        check(f"{name} {leg}: asks a question", False, "the provider never asked")
        return
    mark(f"{name}_{leg}_question_on_screen", round(time.time() - base, 1))
    seen = wait(lambda: pane_state(pane) in ("waiting_input", "waiting_choice"), 30)
    mark(f"{name}_{leg}_in_your_turn", round(time.time() - base, 1))
    check(f"{name} {leg}: question reaches Your turn", seen)
    rows = waiting_rows()
    check(f"{name} {leg}: one waiting row, on the pane",
          rows is not None and len(rows) == 1 and on_pane(rows[0], pane),
          "read failed" if rows is None else f"{len(rows)} waiting: " + ", ".join(
              f"{r.get('tmux_socket')}:{r.get('pane')}" for r in rows))
    # The person is back in their shell and asks Tend to take them there.
    tm("select-window", "-t", SHELL_PANE)
    tm("select-pane", "-t", SHELL_PANE)
    go = time.time()
    keys(SHELL_PANE, "clear; tend go", "Enter")
    landed = wait(lambda: client_pane() == pane, 10, step=0.1)
    mark(f"{name}_{leg}_go", round(time.time() - go, 2))
    check(f"{name} {leg}: `tend go` lands on {pane}", landed, f"client on {client_pane()}")
    keys(pane, *answer)
    answered = time.time()
    # Cleared means the same pane is seen in a state that is not waiting
    # (a failed read or a vanished pane is not "cleared"), and no row
    # waits on it any more.
    def gone():
        state = pane_state(pane)
        rows = waiting_rows()
        return (state is not None and state not in ("waiting_input", "waiting_choice")
                and rows is not None and not any(on_pane(r, pane) for r in rows))

    cleared = wait(gone, 30)
    mark(f"{name}_{leg}_cleared", round(time.time() - answered, 1))
    if seen:
        check(f"{name} {leg}: leaves Your turn once answered", cleared, f"state={pane_state(pane)}")
    # Let the turn finish before the next step.
    if seen:
        wait(lambda: pane_state(pane) == "idle", 90, step=1)
    else:
        time.sleep(15)


for name in AGENTS:
    ask(name, "screen")

if HOOKS:
    keys(SHELL_PANE, "clear; tend init --component " +
         ",".join(f"{n}-hooks" for n in AGENTS), "Enter")
    preview = wait(lambda: re.search(r"Apply \d+ changes\?", screen(SHELL_PANE, 30)), 30)
    (OUT / "init-preview.txt").write_text(screen(SHELL_PANE, 30))
    check("`tend init --component …-hooks` previews first", preview)
    keys(SHELL_PANE, "Enter")
    wait(lambda: "Done." in screen(SHELL_PANE, 10), 30)
    code, doctor = tend("doctor", "--observe")
    (OUT / "doctor-after-init.txt").write_text(doctor)
    for name in AGENTS:
        ask(name, "hooks")
    code, doctor = tend("doctor", "--observe")
    (OUT / "doctor-after-hooks.txt").write_text(doctor)
    notes.append("doctor after the hooks leg: " + "; ".join(
        line.strip() for line in doctor.splitlines() if " work:" in line))

after = snapshot()
for part in ("panes", "agents"):
    check(f"unchanged: {part}", before[part] == after[part],
          "" if before[part] == after[part] else f"{before[part]} -> {after[part]}")
changed = sorted(k for k in set(before["options"]) | set(after["options"])
                 if before["options"].get(k) != after["options"].get(k))
check("unchanged: tmux options and keys", not changed, ", ".join(changed))
(OUT / "snapshots.json").write_text(json.dumps({"before": before, "after": after}, indent=1))
finish()
