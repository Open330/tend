#!/usr/bin/env bash
# The measured Mac first run (C6-D): a timed XCUITest of Tend.app on a clean
# hosted macOS runner, from Start to Clean up.
#
#   Start task → "What you'll see next" → Start → the agent's tab shows the
#   provider's first-run dialogs (a stand-in Claude draws the captured real
#   ones: theme, security notes, folder trust) → the person answers each in
#   the pane → the result on Home → Accept → Create PR… → Commit Them →
#   Create PR (stand-in gh) → Clean up.
#
# Phase times, clicks and key presses go to OUT/timings.json and the job
# summary; screenshots to OUT/shots. Sign-in is not part of this clock: it
# needs a person's approval in a browser, and is timed on its own
# (scripts/first-run-real/signin.sh). tmux is installed before the clock
# (the first-run gate times that one-press install).
#
#   scripts/mac-first-run/run.sh APP OUT_DIR
#
# CI (.github/workflows/macos-app.yml, release.yml) or a test VM only, never a
# person's Mac: it writes into the runner's home, installs a stand-in `claude`,
# and drives the real mouse and keyboard.
set -uo pipefail

# A test VM counts too, when asked for by name: virtual hardware only, so the
# switch cannot turn this loose on a Mac someone uses.
hosted_runner() { [ "${CI:-}" = true ] && [ "${GITHUB_ACTIONS:-}" = true ] && [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]; }
test_vm() { [ "${MAC_FIRST_RUN_TEST_VM:-}" = 1 ] && [ "$(sysctl -n kern.hv_vmm_present 2>/dev/null)" = 1 ]; }
if [ "$(uname)" != Darwin ] || [ ! -d "${RUNNER_TEMP:-}" ] || ! { hosted_runner || test_vm; }; then
  echo "mac first run: runs on a GitHub-hosted macOS runner, or a throwaway macOS VM with MAC_FIRST_RUN_TEST_VM=1 and RUNNER_TEMP set (it takes over the screen and changes the user's setup)" >&2
  exit 2
fi

APP="$(cd "${1:?usage: run.sh APP OUT_DIR}" && pwd)"
mkdir -p "${2:?usage: run.sh APP OUT_DIR}"
OUT="$(cd "$2" && pwd)"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
TEND="$APP/Contents/Helpers/tend"
LIMIT=${MAC_FIRST_RUN_LIMIT_SECONDS:-600}
ROOT="$RUNNER_TEMP/mac-first-run"
PROJECT="$ROOT/greeting"
EVENTS="$ROOT/agent-events.log"
rm -rf "$ROOT"; mkdir -p "$ROOT/bin" "$OUT/shots"
: > "$EVENTS"

log() { printf '[%s] %s\n' "$(date +%T)" "$*" | tee -a "$OUT/run.log" >&2; }
fail() {
  log "FAIL: $*"
  printf '{"passed":false,"reason":%s}\n' "$(python3 -c 'import json,sys;print(json.dumps(sys.argv[1]))' "$*")" > "$OUT/result.json"
  exit 1
}

[ -x "$TEND" ] || fail "the app carries no tend at $TEND"

# --- A clean profile ----------------------------------------------------------
# Tend.app reads the account's home (Foundation ignores $HOME), so the clean
# HOME is the fresh runner's own: refuse one anything has written to.
for leftover in "$HOME/.claude.json" "$HOME/.claude" "$HOME/Library/Application Support/tend" \
                "$HOME/.config/tend" "$HOME/.local/share/tend"; do
  [ -e "$leftover" ] && fail "not a clean profile: $leftover exists"
done
pgrep -x tendd >/dev/null && fail "a tendd is already running"
defaults delete dev.tend.mac >/dev/null 2>&1 || true

# tmux before the clock: the first-run gate times its one-press install.
if ! command -v tmux >/dev/null 2>&1; then
  HOMEBREW_NO_AUTO_UPDATE=1 brew install tmux >/dev/null 2>&1 || fail "could not install tmux"
fi

# Signed in already: what `claude` leaves after its browser sign-in (timed
# separately). The folder is NOT trusted: the agent's own dialog asks.
python3 - "$HOME/.claude.json" <<'PY'
import json, sys
json.dump({"oauthAccount": {"emailAddress": "first-run@example.invalid"}, "projects": {}}, open(sys.argv[1], "w"))
PY

# --- Stand-ins and the scratch project ------------------------------------------
sed -e "s#@TEND@#$TEND#" -e "s#@DIALOGS@#$HERE/dialogs#" -e "s#@EVENTS@#$EVENTS#" \
  "$HERE/claude" > "$ROOT/claude"
sudo mkdir -p /usr/local/bin
sudo install -m 0755 "$ROOT/claude" /usr/local/bin/claude || fail "could not install the stand-in claude"
# gh: tendd runs whichever `gh` its PATH finds first, and the runner ships a
# real (signed-out) one; stand in for every gh on the usual paths and put
# the real ones back when the run ends.
cat > "$ROOT/bin/gh" <<SH
#!/bin/sh
GATE_GH_LOG="$ROOT/gh.log" exec "$REPO/scripts/first-run-gate/gh" "\$@"
SH
chmod +x "$ROOT/bin/gh"
GH_DIRS="/usr/local/bin /opt/homebrew/bin"
for dir in $GH_DIRS; do
  [ -d "$dir" ] || continue
  if [ -e "$dir/gh" ] && [ ! -e "$dir/gh.mac-first-run" ]; then
    sudo mv "$dir/gh" "$dir/gh.mac-first-run" || fail "could not set $dir/gh aside"
  fi
  sudo install -m 0755 "$ROOT/bin/gh" "$dir/gh" || fail "could not install the stand-in gh in $dir"
done

git init -q --bare "$ROOT/remote.git"
git init -q -b main "$PROJECT"
git -C "$PROJECT" -c user.name=First-run -c user.email=first-run@example.invalid commit -q --allow-empty -m "Start"
git -C "$PROJECT" remote add origin https://github.com/tend-gate/greeting.git
git -C "$PROJECT" remote set-url --push origin "$ROOT/remote.git"
git -C "$PROJECT" push -q origin main || fail "could not seed the scratch remote"
git -C "$PROJECT" fetch -q "$ROOT/remote.git" main:refs/remotes/origin/main || true
# Commit Them commits as the person: a person has a git identity.
git config --global user.name >/dev/null || git config --global user.name "First-run"
git config --global user.email >/dev/null || git config --global user.email "first-run@example.invalid"

# --- The UI test --------------------------------------------------------------
# XCUITest drives the app without asking for automation permission.
sudo automationmodetool enable-automationmode-without-authentication >/dev/null 2>&1 \
  || log "automationmodetool failed; the test may stop at a permission prompt"
(cd "$REPO/apps/tend-macos/FirstRunUITests" && xcodegen generate -q) || fail "xcodegen"
diagnostics() {
  mkdir -p "$OUT/diagnostics"
  "$TEND" work list --json > "$OUT/diagnostics/work-list.json" 2>&1
  "$TEND" work list --stage done --json > "$OUT/diagnostics/work-done.json" 2>&1
  "$TEND" review list --all --json > "$OUT/diagnostics/reviews.json" 2>&1
  # What the task's panel asks before it offers Create PR… / Clean up….
  task=$(python3 -c 'import json,sys
for w in json.load(open(sys.argv[1])):
    print(w["identity"]["workspace_id"] + "/" + w["identity"]["work_id"]); break' \
    "$OUT/diagnostics/work-done.json" 2>/dev/null || true)
  if [ -n "$task" ]; then
    "$TEND" work show "$task" --json > "$OUT/diagnostics/work-show.json" 2>&1
    "$TEND" work pr "$task" --dry-run --json > "$OUT/diagnostics/pr-dry-run.json" 2>&1
    python3 - "$task" > "$OUT/diagnostics/finish-status.json" 2>&1 <<'PY'
import json, os, socket, sys
ws, work = sys.argv[1].split("/", 1)
s = socket.socket(socket.AF_UNIX)
s.connect(f"/tmp/tend-{os.getuid()}.sock")
s.sendall((json.dumps({"protocol": 6, "kind": "task_finish", "request": {
    "action": "status", "identity": {"workspace_id": ws, "work_id": work}}}) + "\n").encode())
print(s.makefile().readline())
PY
  fi
  for sock in /tmp/tmux-"$(id -u)"/* "${TMPDIR:-/tmp}"/tmux-"$(id -u)"/*; do
    [ -S "$sock" ] && env -u TMUX tmux -S "$sock" list-panes -a \
      -F '#{session_name}:#{window_index}.#{pane_index} #{pane_id} pid=#{pane_pid} dead=#{pane_dead} #{pane_current_command} #{pane_start_command}' \
      >> "$OUT/diagnostics/panes.txt" 2>&1
  done
  for f in /tmp/tendd*.log /tmp/tendd*.err "${TMPDIR:-/tmp}"/tendd* "$HOME/Library/Logs/tend"* "$HOME/.local/state/tend"/*.log; do
    [ -f "$f" ] && cp "$f" "$OUT/diagnostics/" 2>/dev/null
  done
  return 0
}
cleanup() {
  diagnostics
  pkill -x Tend 2>/dev/null || true
  pkill -x tendd 2>/dev/null || true
  command -v tmux >/dev/null 2>&1 && env -u TMUX tmux -L default kill-server 2>/dev/null || true
  for dir in $GH_DIRS; do
    [ -e "$dir/gh.mac-first-run" ] && sudo mv -f "$dir/gh.mac-first-run" "$dir/gh" || true
  done
}
trap cleanup EXIT
log "running the UI test against $APP"
env TEST_RUNNER_MAC_FIRST_RUN_APP="$APP" \
    TEST_RUNNER_MAC_FIRST_RUN_PROJECT="$PROJECT" \
    TEST_RUNNER_MAC_FIRST_RUN_EVENTS="$EVENTS" \
  xcodebuild test \
    -project "$REPO/apps/tend-macos/FirstRunUITests/TendFirstRun.xcodeproj" \
    -scheme TendFirstRun \
    -destination 'platform=macOS' \
    -derivedDataPath "$ROOT/DerivedData" \
    -resultBundlePath "$OUT/FirstRun.xcresult" \
  > "$OUT/xcodebuild.log" 2>&1
status=$?
grep -E "MAC-FIRST-RUN|error:|Test Case .*(passed|failed)|\*\* TEST" "$OUT/xcodebuild.log" \
  | grep -v "tree-" | head -80 >&2
xcrun xcresulttool export attachments --path "$OUT/FirstRun.xcresult" --output-path "$OUT/shots" >/dev/null 2>&1 || true
cp "$EVENTS" "$OUT/" 2>/dev/null || true
cp "$ROOT/gh.log" "$OUT/" 2>/dev/null || true

# --- What happened, outside the UI ----------------------------------------------
pr_branch=$(git -C "$ROOT/remote.git" for-each-ref --format='%(refname:short)' refs/heads | grep -vx main | head -1)
committed=false
[ -n "$pr_branch" ] && git -C "$ROOT/remote.git" cat-file -e "$pr_branch:greeting.txt" 2>/dev/null && committed=true
pr_created=false
grep -q "^pr create" "$ROOT/gh.log" 2>/dev/null && pr_created=true
worktrees=$(git -C "$PROJECT" worktree list --porcelain | grep -c '^worktree ')

python3 - "$OUT" "$status" "$LIMIT" "$committed" "$pr_created" "$worktrees" "$EVENTS" <<'PY'
import json, re, sys
from pathlib import Path
out, status, limit, committed, pr_created, worktrees, events = sys.argv[1:]
log = Path(out, "xcodebuild.log").read_text(errors="replace")
phases, notes, failure, total = [], [], None, {}
for line in log.splitlines():
    m = re.search(r"MAC-FIRST-RUN phase (\S+) ([\d.]+) clicks=(\d+) keys=(\d+)", line)
    if m:
        phases.append({"phase": m[1], "at_seconds": float(m[2]), "clicks": int(m[3]), "keys": int(m[4])})
    elif (m := re.search(r"MAC-FIRST-RUN note (.*)", line)):
        notes.append(m[1])
    elif (m := re.search(r"MAC-FIRST-RUN fail (.*)", line)):
        failure = failure or m[1]
    elif (m := re.search(r"MAC-FIRST-RUN total clicks=(\d+) keys=(\d+)", line)):
        total = {"clicks": int(m[1]), "keys": int(m[2])}
at = {p["phase"]: p["at_seconds"] for p in phases}
checks = {
    "pushed the task's branch with greeting.txt committed": committed == "true",
    "gh pr create ran": pr_created == "true",
    "Clean up removed the task's worktree": int(worktrees) == 1,
}
passed = status == "0" and failure is None and all(checks.values()) and "cleaned_up" in at and "questions_filter" in at \
    and at["cleaned_up"] <= float(limit)
if not failure and "cleaned_up" in at and at["cleaned_up"] > float(limit):
    failure = f"launch to Clean up took {at['cleaned_up']}s (limit {limit}s)"
result = {
    "passed": passed,
    "reason": failure or next((k for k, ok in checks.items() if not ok), None) if not passed else None,
    "limit_seconds": int(limit),
    "phases": phases,
    "person": total,
    "checks": checks,
    "notes": notes,
    "not_timed": [
        "Install Tend (DMG copy)",
        "tmux (the first-run gate times its one-press install)",
        "Provider sign-in: needs a person's approval in a browser; timed to that step on its own (scripts/first-run-real/signin.sh)",
    ],
}
Path(out, "timings.json").write_text(json.dumps(result, indent=2) + "\n")
Path(out, "result.json").write_text(json.dumps({"passed": passed, "reason": result["reason"]}) + "\n")
labels = {
    "launched": "Tend launched", "home": "Home ready (Start task)", "typed": "task and folder typed",
    "trust_blocker": "Start box: folder trust → \"Answer it in the agent's tab\"",
    "guide": "\"What you'll see next\" lists the 3 dialogs", "start": "Start pressed",
    "first_dialog_drawn": "agent draws its first dialog", "first_dialog_in_app": "the agent's tab shows it",
    "answered_claude-theme": "answered: theme", "answered_claude-security": "answered: security notes",
    "answered_claude-trust": "answered: trust this folder", "prompt_reached": "task prompt reaches the agent",
    "handoff_start": "the agent's tab takes typing", "returned_after_startup": "back on the task by itself",
    "permission_on_home": "permission question on Home", "typing_on_home": "Type Here: typing on Home",
    "answered_claude-permission": "answered: permission to write",
    "agent_done": "agent filed its result", "stopped_typing": "Stop Typing", "result_on_home": "result on Home", "accept_enabled": "Accept result can be pressed",
    "accepted": "Accept → task Done", "commit_offered": "Create PR… offers Commit Them",
    "committed": "Commit Them", "pr_created": "Create PR (stand-in gh)", "cleaned_up": "Clean up",
    "board": "(check) the board", "questions_filter": "(check) its Questions filter, after the panel over it closed",
}
lines = ["## Measured Mac first run", "",
         ("**PASS**" if passed else f"**FAIL**: {result['reason']}") +
         f" — launch to Clean up: **{at.get('cleaned_up', '—')} s** (limit {limit} s)" +
         (f", {total.get('clicks')} clicks and {total.get('keys')} key presses" if total else ""), "",
         "| At (s) | Phase | Clicks | Keys |", "| ---: | --- | ---: | ---: |"]
lines += [f"| {p['at_seconds']} | {labels.get(p['phase'], p['phase'])} | {p['clicks']} | {p['keys']} |" for p in phases]
if notes:
    lines += ["", "Notes:"] + [f"- {n}" for n in notes]
lines += ["", "Not on this clock: " + "; ".join(result["not_timed"]) + "."]
Path(out, "summary.md").write_text("\n".join(lines) + "\n")
print("\n".join(lines))
sys.exit(0 if passed else 1)
PY
rc=$?
[ -n "${GITHUB_STEP_SUMMARY:-}" ] && cat "$OUT/summary.md" >> "$GITHUB_STEP_SUMMARY"
exit $rc
