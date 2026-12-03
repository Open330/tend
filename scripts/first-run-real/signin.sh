#!/usr/bin/env bash
# The real sign-in leg of a first run, timed up to the step that needs a
# person (C6-D). In a fresh, isolated profile (no token, no auth.json), it
# runs what Tend's Start box tells a newcomer to run, in a plain terminal:
#
#   claude        → theme → login method (Claude account) → the sign-in URL
#   codex login   → the sign-in URL (a browser page on this Mac)
#
# Both then wait for a person to approve the sign-in in a browser. The
# script stops there: it records how long the provider took to get there
# and that the rest needs a person. Nothing is signed in, no account is
# created or used, and nothing is approved. `open` is refused, so no
# browser opens.
#
#   scripts/first-run-real/signin.sh [--agents "claude codex"] OUT
#
# Run it on a host nobody is using (it starts its own tmux server in a
# scratch root and removes it at the end).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AGENTS="claude codex"
while [ $# -gt 1 ]; do
  case "$1" in
    --agents) AGENTS=$2; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
OUT=$(mkdir -p "${1:?usage: signin.sh [--agents LIST] OUT}" && cd "$1" && pwd)
# The real CLI, never an account switcher's shim (an `aas` shim would pick
# one of the host's signed-in accounts).
real() {
  local found; found=$(command -v "$1") || { echo "no $1 on PATH" >&2; exit 1; }
  case "$found" in
    */aas/shims/*) found=$(sed -n "s/^ *exec '\([^']*\)'.*/\1/p" "$found" | head -1) ;;
  esac
  readlink -f "$found"
}
claude_bin=$(real claude)
codex_bin=$(real codex)
tmux_bin=$(command -v tmux)
node_bin=$(command -v node || true)

FRR=$(cd "$(mktemp -d /tmp/frr.XXXXXX)" && pwd -P)
export FRR
. "$HERE/env.sh"
od -An -N8 -tx1 /dev/urandom | tr -d ' \n' > "$FRR/.frr-owner"
mkdir -p "$HOME/.local/bin" "$FRR/bin" "$FRR/run" "$FRR/t" "$FRR/tmp" "$FRR/log" "$XDG_CONFIG_HOME"
chmod 700 "$FRR" "$FRR/run" "$FRR/t"
ln -s "$claude_bin" "$FRR/bin/claude"
ln -s "$codex_bin" "$FRR/bin/codex"
ln -s "$tmux_bin" "$FRR/bin/tmux"
[ -n "$node_bin" ] && ln -s "$node_bin" "$FRR/bin/node"   # codex is a node script
for c in launchctl brew open osascript aas xdg-open; do
  printf '#!/bin/sh\necho "$(date +%%T) refused: %s $*" >> "%s/log/guard.log"\nexit 1\n' "$c" "$FRR" > "$FRR/bin/$c"
  chmod +x "$FRR/bin/$c"
done
trap '"$HERE/cleanup.sh" "$FRR" >/dev/null' EXIT
echo "scratch root: $FRR"

cat > "$FRR/term-rc" <<RC
. "$HERE/env.sh"
unset TMUX TMUX_PANE
PS1='newcomer\$ '
RC
status=0
for agent in $AGENTS; do
  sock="$FRR/term-$agent.sock"
  # The server (and so the newcomer's shell) gets only these variables:
  # nothing of this host's environment, provider keys included, gets in.
  env -i HOME="$HOME" PATH="$PATH" LANG="$LANG" TERM="$TERM" TMPDIR="$TMPDIR" \
    TMUX_TMPDIR="$TMUX_TMPDIR" XDG_CONFIG_HOME="$XDG_CONFIG_HOME" \
    XDG_DATA_HOME="$XDG_DATA_HOME" XDG_STATE_HOME="$XDG_STATE_HOME" \
    XDG_CACHE_HOME="$XDG_CACHE_HOME" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" FRR="$FRR" \
    "$tmux_bin" -S "$sock" -f /dev/null new-session -d -s term -x 160 -y 48 \
    "bash --noprofile --rcfile $FRR/term-rc -i"
  python3 - "$agent" "$sock" "$OUT/$agent" "$FRR" <<'PY' || status=1
import json, re, subprocess, sys, time
from pathlib import Path

agent, sock, out, root = sys.argv[1:]
out = Path(out); out.mkdir(parents=True, exist_ok=True)
tmux = ["tmux", "-S", sock]
def keys(*k): subprocess.run(tmux + ["send-keys", "-t", "term", *k], check=True)
def screen(): return subprocess.run(tmux + ["capture-pane", "-p", "-J", "-t", "term"], capture_output=True, text=True).stdout
log = []
def mark(what): log.append({"at_seconds": round(time.time() - t0, 1), "step": what}); print(f"  {log[-1]['at_seconds']:>5}s {what}")

command = "claude" if agent == "claude" else "codex login"
time.sleep(1)
t0 = time.time()
keys(command, "Enter"); mark(f"typed `{command}`")
# (pattern, keys a person presses, what it is). The last one is the
# person's own step: the script stops there.
steps = {
    "claude": [
        (r"Choose the text style", ["Enter"], "theme (Enter)"),
        (r"Select login method", ["Enter"], "login method: Claude account with subscription (Enter)"),
        (r"https://\S*(oauth|authorize)\S*", None, "sign-in URL shown; approving it needs a person in a browser"),
    ],
    "codex": [
        (r"https://auth\.openai\.com/\S+", None, "sign-in URL shown; approving it needs a person in a browser"),
    ],
}[agent]
done, needs_person, deadline = set(), None, t0 + 90
while time.time() < deadline and needs_person is None:
    text = screen()
    for pattern, press, what in steps:
        if what in done or not re.search(pattern, text):
            continue
        done.add(what)
        mark(what)
        if press is None:
            needs_person = log[-1]["at_seconds"]
        else:
            keys(*press)
        break
    time.sleep(0.3)
# Only the matched steps and their times are kept: no screen text, which
# can hold one-time sign-in URLs, codes or other provider output.
keys("C-c")
result = {
    "agent": agent,
    "command": command,
    "steps": log,
    "reached_person_step_seconds": needs_person,
    "needs_a_person": "approve the sign-in in a browser (the provider's own page); not done here",
    "passed": needs_person is not None,
}
(out / "result.json").write_text(json.dumps(result, indent=2) + "\n")
sys.exit(0 if needs_person is not None else 1)
PY
  tmux -S "$sock" kill-server 2>/dev/null || true
done
exit $status
