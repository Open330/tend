#!/usr/bin/env bash
# The first-run gate (C3-A): a clean Mac without tmux, the built Tend.app,
# a stand-in Claude. Timed from launch to Accept:
#
#   open Tend → type the task and pick the folder → the Start box shows
#   "Install tmux" → one press installs it with Homebrew → the box asks for
#   the Claude sign-in, then the folder trust (the gate does what the person
#   would: writes what `claude` writes) → the draft is still there → Start →
#   the result lands on Home → Accept → the task is Done.
#
# Fails past 10 minutes to Accept, or on any missing step. Create PR is
# checked after the clock (`tend work pr` with a stand-in `gh`), and every
# setup detour is recorded.
#
#   scripts/first-run-gate/run.sh APP OUT_DIR
#
# CI only (.github/workflows/macos-app.yml): it uninstalls tmux, writes
# into the runner's home, and drives the real mouse and keyboard.
set -uo pipefail

if [ "${CI:-}" != "true" ] || [ "${GITHUB_ACTIONS:-}" != "true" ] \
   || [ "${RUNNER_ENVIRONMENT:-}" != "github-hosted" ] || [ ! -d "${RUNNER_TEMP:-}" ] \
   || [ "$(uname)" != Darwin ]; then
  echo "first-run gate: runs on a GitHub-hosted macOS runner only (it takes over the screen and changes the user's setup)" >&2
  exit 2
fi

APP="$(cd "${1:?usage: run.sh APP OUT_DIR}" && pwd)"
mkdir -p "${2:?usage: run.sh APP OUT_DIR}/steps"
OUT="$(cd "$2" && pwd)"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
TEND="$APP/Contents/Helpers/tend"
LIMIT=${GATE_LIMIT_SECONDS:-600}
DRAFT="Write a greeting in greeting.txt"
GATE="$RUNNER_TEMP/first-run-gate"
PROJECT="$GATE/greeting"
AX="$GATE/ax"
rm -rf "$GATE"; mkdir -p "$GATE/bin"

T0=
log() { printf '[%s] %s\n' "$(date +%T)" "$*" | tee -a "$OUT/gate.log" >&2; }
elapsed() { python3 -c "import time;print(round(time.time()-$T0,1))"; }
STEP=0
shot() { STEP=$((STEP + 1)); screencapture -x "$OUT/steps/$(printf '%02d' $STEP)-$1.png" 2>/dev/null; return 0; }
fail() {
  log "FAIL: $*"
  shot failed
  [ -n "${PID:-}" ] && "$AX" tree "$PID" > "$OUT/steps/failed.ax.txt" 2>&1
  if [ -x "$TEND" ]; then
    "$TEND" work list --json > "$OUT/work-list.json" 2>&1
    "$TEND" work list --stage done --json > "$OUT/work-done.json" 2>&1
    "$TEND" review list --all --json > "$OUT/reviews.json" 2>&1
  fi
  printf '{"passed":false,"reason":%s}\n' "$(python3 -c 'import json,sys;print(json.dumps(sys.argv[1]))' "$*")" > "$OUT/result.json"
  exit 1
}
# A setup step the person had to take on the way, with when it happened.
detour() { echo "$(elapsed) $*" >> "$OUT/detours.txt"; log "detour: $*"; }

[ -x "$TEND" ] || fail "the app carries no tend at $TEND"
swiftc -O "$REPO/scripts/demo-video/ax.swift" -o "$AX" || fail "ax helper did not build"
"$AX" trusted || log "accessibility may not be granted to this runner's shell"

# --- A clean profile --------------------------------------------------------
# tmux ABSENT is the point: the runner image may carry it.
if command -v tmux >/dev/null 2>&1; then
  log "removing the runner's tmux ($(command -v tmux))"
  brew uninstall --ignore-dependencies --force tmux >/dev/null 2>&1 || true
  hash -r
fi
command -v tmux >/dev/null 2>&1 && fail "tmux is still installed at $(command -v tmux)"
command -v brew >/dev/null 2>&1 || fail "no Homebrew on this runner: the one-press tmux fix needs it"
for leftover in "$HOME/.claude.json" "$HOME/.claude" "$HOME/Library/Application Support/tend" "$HOME/.config/tend"; do
  [ -e "$leftover" ] && fail "not a clean profile: $leftover exists"
done
defaults delete dev.tend.mac >/dev/null 2>&1 || true
# Nothing may pop over the box: notifications stay off (no permission prompt).
for key in tend.notifications.attention tend.notifications.finished tend.notifications.usage tend.notifications.sound; do
  defaults write dev.tend.mac "$key" -bool false
done
defaults write dev.tend.mac NSQuitAlwaysKeepsWindows -bool false

# --- The stand-in provider and the scratch project ---------------------------
sed "s#@TEND@#$TEND#" "$HERE/claude" > "$GATE/claude"
chmod +x "$GATE/claude"
sudo mkdir -p /usr/local/bin
sudo install -m 0755 "$GATE/claude" /usr/local/bin/claude || fail "could not install the stand-in claude"
install -m 0755 "$HERE/gh" "$GATE/bin/gh"

git init -q --bare "$GATE/remote.git"
git init -q -b main "$PROJECT"
git -C "$PROJECT" -c user.name=Gate -c user.email=gate@example.invalid commit -q --allow-empty -m "Start"
# GitHub on paper (Create PR reads owner/repo from it); pushes go to a local
# bare repository.
git -C "$PROJECT" remote add origin https://github.com/tend-gate/greeting.git
git -C "$PROJECT" remote set-url --push origin "$GATE/remote.git"
git -C "$PROJECT" push -q origin main || fail "could not seed the scratch remote"
git -C "$PROJECT" fetch -q "$GATE/remote.git" main:refs/remotes/origin/main || true

# --- Tend --------------------------------------------------------------------
# What a person's Homebrew does without the auto-update wait.
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1
T0=$(python3 -c 'import time;print(time.time())')
"$APP/Contents/MacOS/Tend" > "$OUT/app.log" 2>&1 &
PID=$!
cleanup() {
  kill "$PID" 2>/dev/null || true
  # tendd and the tmux server the app started, on this runner only.
  pkill -x tendd 2>/dev/null || true
  command -v tmux >/dev/null 2>&1 && env -u TMUX tmux -L default kill-server 2>/dev/null || true
}
trap cleanup EXIT

centre() { local f; f=$("$AX" find "$PID" "$@") || return 1; set -- $f; echo "$(( $1 + $3 / 2 )) $(( $2 + $4 / 2 ))"; }
# Click where it is on screen; a button scrolled out of view is pressed
# through accessibility instead.
click() { local c; c=$(centre "$@") || return 1; set -- $c; cliclick "c:$1,$2"; sleep 0.4; }
press() { "$AX" press "$PID" "$@" || click "$@"; sleep 0.4; }
seen() { "$AX" find "$PID" "$@" >/dev/null 2>&1; }
# wait_for SECONDS TEXT [ROLE]
wait_for() { local limit=$1; shift; local i; for ((i = 0; i < limit * 2; i++)); do seen "$@" && return 0; sleep 0.5; done; return 1; }
wait_gone() { local limit=$1; shift; local i; for ((i = 0; i < limit * 2; i++)); do seen "$@" || return 0; sleep 0.5; done; return 1; }

wait_for 90 "tend.startTask.open" || fail "Home never showed Start task"
read -r screen_w screen_h < <(system_profiler SPDisplaysDataType 2>/dev/null \
  | sed -n "s/.*Resolution: \([0-9]*\) x \([0-9]*\).*/\1 \2/p" | head -1)
"$AX" raise "$PID" 0 30 "${screen_w:-1024}" "$(( ${screen_h:-768} - 110 ))" || true
osascript -e "tell application \"System Events\" to set frontmost of (first process whose unix id is $PID) to true" >/dev/null 2>&1 || true
log "Home is up at $(elapsed)s"
shot home
for _ in $(seq 1 60); do "$AX" enabled "$PID" "tend.startTask.open" && break; sleep 0.5; done
press "tend.startTask.open" || fail "opening Start task"
wait_for 10 "tend.startTask.draft" || fail "the task composer did not open"

# The task and the folder, typed as a person would.
click "tend.startTask.draft" || fail "the task field"
cliclick -w 20 "t:$DRAFT"
click "tend.startTask.folder" || fail "the folder field"
cliclick kd:cmd t:a ku:cmd
cliclick -w 10 "t:$PROJECT"
cliclick kp:tab
shot typed

# 1. No tmux: the box says so before Start, with the one-press fix.
wait_for 60 "Install tmux" AXButton || fail "no Install tmux blocker on a Mac without tmux"
"$AX" enabled "$PID" "tend.startTask.start" && fail "Start is enabled without tmux"
seen "Run a plain agent from Explore" || fail "the blocker does not point at Explore for a plain agent"
shot no-tmux
detour "Install tmux (one press, brew install tmux)"
press "Install tmux" AXButton || fail "pressing Install tmux"
# The button reads "Installing tmux…" while brew runs, then the box moves on.
sleep 2
for _ in $(seq 1 600); do
  seen "Installing tmux" || seen "Install tmux" AXButton || break
  sleep 0.5
done
seen "Install tmux" AXButton && fail "the Install tmux blocker stayed (see the box for brew's output)"
seen "Installing tmux" && fail "brew install tmux did not finish in 5 minutes"
command -v tmux >/dev/null 2>&1 || [ -x /opt/homebrew/bin/tmux ] || [ -x /usr/local/bin/tmux ] \
  || fail "the box moved on but tmux is not installed"
log "tmux installed at $(elapsed)s"
shot tmux-installed

# 2. Claude never ran here: sign in. The person runs `claude` and signs in;
# the gate writes what that leaves behind.
wait_for 30 "Sign in to Claude" || fail "no sign-in blocker for a Claude that never ran"
shot sign-in
detour "Sign in to Claude (claude, then the browser sign-in)"
python3 - "$HOME/.claude.json" <<'PY'
import json, sys
json.dump({"oauthAccount": {"emailAddress": "gate@example.invalid"}, "projects": {}}, open(sys.argv[1], "w"))
PY
# 3. The folder is not trusted yet; the person answers yes in Claude.
wait_for 30 "Allow Claude in this folder" || fail "no trust blocker for an untrusted folder"
shot trust
detour "Trust the folder (yes in Claude's first prompt)"
python3 - "$HOME/.claude.json" "$PROJECT" <<'PY'
import json, sys
path, project = sys.argv[1], sys.argv[2]
state = json.load(open(path))
state["projects"][project] = {"hasTrustDialogAccepted": True}
json.dump(state, open(path, "w"))
PY
wait_gone 30 "Allow Claude in this folder" || fail "the trust blocker stayed after trusting"

# Back to the same task: the draft survived every fix.
seen "$DRAFT" AXTextArea || fail "the draft was lost on the way"
log "back to the draft at $(elapsed)s"

# A worktree gives the task its own branch, which Create PR needs.
if ! "$AX" press "$PID" "Use a separate worktree" AXButton; then
  # Older builds named both segments after the group: the second is it.
  f=$("$AX" find "$PID" "Where to edit" AXButton) || fail "the worktree choice"
  set -- $f; cliclick "c:$(( $1 + $3 + $3 / 2 + 2 )),$(( $2 + $4 / 2 ))"
fi
sleep 1
"$AX" tree "$PID" > "$OUT/steps/ready.ax.txt" 2>&1
seen "Its own branch" || seen "worktree" AXStaticText || log "the worktree choice may not have taken"
for _ in $(seq 1 60); do "$AX" enabled "$PID" "tend.startTask.start" && break; sleep 0.5; done
"$AX" enabled "$PID" "tend.startTask.start" || fail "Start never became available"
shot ready
press "tend.startTask.start" || fail "pressing Start"
log "Start pressed at $(elapsed)s"

# 4. The result on Home, then Accept. Start opens the agent's tab once its
# pane shows; the person goes back to Home and accepts there.
wait_for 60 "Its terminal" || log "the agent's tab did not open"
done_task() {
  "$TEND" work list --stage done --json 2>/dev/null | python3 -c '
import json, sys
def walk(value):
    if isinstance(value, dict):
        if value.get("workspace_id") and value.get("work_id"):
            yield value["workspace_id"] + "/" + value["work_id"]
        for child in value.values():
            yield from walk(child)
    elif isinstance(value, list):
        for child in value:
            yield from walk(child)
print(next(walk(json.load(sys.stdin)), ""))' 2>/dev/null
}
done_task=""
for attempt in 1 2 3 4 5; do
  press "Home" AXButton || click "Home" || log "could not go back to Home"
  wait_for 120 "Accept result" AXButton || { done_task=$(done_task); [ -n "$done_task" ] && break; fail "the result never showed on Home"; }
  [ "$attempt" = 1 ] && shot result
  sleep 1
  # Through accessibility: a click by coordinates can land on the card's
  # other buttons (Later) when the board moves under it.
  "$AX" press "$PID" "Accept result" AXButton || click "Accept result" AXButton || fail "pressing Accept result"
  for _ in $(seq 1 45); do done_task=$(done_task); [ -n "$done_task" ] && break; sleep 1; done
  [ -n "$done_task" ] && break
  log "Accept did not take (attempt $attempt)"
done
[ -n "$done_task" ] || fail "Accept did not mark the task Done"
ACCEPTED=$(elapsed)
log "accepted at ${ACCEPTED}s: $done_task is Done"
shot accepted
python3 -c "import sys; sys.exit(0 if float('$ACCEPTED') <= $LIMIT else 1)" \
  || fail "launch to Accept took ${ACCEPTED}s (limit ${LIMIT}s)"

# --- Create PR, after the clock ------------------------------------------------
export GATE_GH_LOG="$GATE/gh.log"
pr_ok=false
plan=$(PATH="$GATE/bin:$PATH" "$TEND" work pr "$done_task" --dry-run --json 2>"$GATE/pr.err")
token=$(printf '%s' "$plan" | python3 -c 'import json,sys; p=json.load(sys.stdin); print(p.get("token","") if p.get("enabled") else "")' 2>/dev/null)
if [ -n "$token" ] && PATH="$GATE/bin:$PATH" "$TEND" work pr "$done_task" --expect "$token" --json > "$GATE/pr.json" 2>>"$GATE/pr.err" \
   && grep -q "pr create" "$GATE_GH_LOG" \
   && [ -n "$(git -C "$GATE/remote.git" for-each-ref refs/heads | grep -v refs/heads/main)" ]; then
  pr_ok=true
fi
$pr_ok || { log "plan: $plan"; cat "$GATE/pr.err" >&2; fail "Create PR did not push the task's branch and open a PR"; }

detours=$(wc -l < "$OUT/detours.txt" | tr -d ' ')
python3 - "$OUT/result.json" "$ACCEPTED" "$LIMIT" "$done_task" "$OUT/detours.txt" <<'PY'
import json, sys
out, accepted, limit, task, detours = sys.argv[1:]
lines = [line.split(" ", 1) for line in open(detours).read().splitlines() if line]
json.dump({
    "passed": True,
    "launch_to_accept_seconds": float(accepted),
    "limit_seconds": int(limit),
    "task": task,
    "create_pr": True,
    "detours": [{"at_seconds": float(at), "step": step} for at, step in lines],
}, open(out, "w"), indent=2)
PY
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    echo "## First-run gate"
    echo
    echo "Clean macOS runner, tmux absent, stand-in Claude. Launch → Accept: **${ACCEPTED}s** (limit ${LIMIT}s). Create PR: ok."
    echo
    echo "| At (s) | Setup detour |"
    echo "| ---: | --- |"
    sed 's/^\([^ ]*\) \(.*\)$/| \1 | \2 |/' "$OUT/detours.txt"
  } >> "$GITHUB_STEP_SUMMARY"
fi
log "passed: Accept at ${ACCEPTED}s, ${detours} detours, Create PR ok"
