#!/usr/bin/env bash
# Blocker → `tend go` → the exact pane, on private tmux servers.
#
#   scripts/go-proof/run.sh <tend> <tendd> <out-dir>
#
# Two private tmux servers (`-L`, `-f /dev/null`, never the caller's):
#   decoy  holds panes whose ids collide with the work server's (%1, %2)
#          and one attached client that must never move.
#   work   holds the caller's pane (%0), where `tend go` runs, and two
#          provider-shaped stand-ins (`claude` %1, `codex` %2) that tmux
#          launched as the panes' own commands. Each sends its provider's
#          pinned hook payloads (payloads/) through `tend hook`.
# A private tendd (its own socket, config and data) watches both servers.
#
# Asserts: both asks reach tendd on the work server's exact panes; `tend go`
# run from the decoy server moves no client and names where the agent is;
# from the work server it moves that server's client to the longest-waiting
# pane, and, once that one is answered, to the other; the decoy client never
# moves; every pane's id, process, session, window name, title and tend
# ownership options are as they were. Writes report.json and the daemon log to <out-dir>.
set -euo pipefail

TEND_BIN=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
TENDD_BIN=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
OUT=$3
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

unset TMUX TMUX_PANE TEND_TMUX_SOCKET
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/tend-go-proof.XXXXXX")
# The servers live in a tmux directory of this run's own. A tend with its
# own HOME and data watches only its own TMUX_TMPDIR, never the user's
# /tmp/tmux-<uid>. Short: a socket path has to fit in sun_path.
TMUX_TMPDIR=$(mktemp -d /tmp/tgp.XXXXXX)
export TMUX_TMPDIR
DECOY="tend-go-proof-decoy-$$"
WORK="tend-go-proof-work-$$"
TENDD_PID=
CLIENT_PIDS=()

tm() { # <server> <tmux args...>
  local server=$1
  shift
  tmux -L "$server" -f /dev/null "$@"
}

cleanup() {
  set +e
  [ -n "$TENDD_PID" ] && kill "$TENDD_PID" 2>/dev/null
  for pid in "${CLIENT_PIDS[@]}" $(jobs -p); do kill "$pid" 2>/dev/null; done
  # Only the two servers this run named; never a bare kill-server.
  tm "$DECOY" kill-server 2>/dev/null
  tm "$WORK" kill-server 2>/dev/null
  [ -f "$ROOT/tendd.log" ] && cp "$ROOT/tendd.log" "$OUT/tendd.log"
  rm -rf "$ROOT" "$TMUX_TMPDIR"
}
trap cleanup EXIT INT TERM HUP

fail() {
  printf 'go-proof: FAIL: %s\n' "$*" >&2
  exit 1
}
note() { printf 'go-proof: %s\n' "$*"; }
now_ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }

# --- a private tend --------------------------------------------------------
export HOME="$ROOT/home"
export XDG_CONFIG_HOME="$ROOT/config" XDG_DATA_HOME="$ROOT/data" XDG_STATE_HOME="$ROOT/state"
export TEND_SOCKET="$ROOT/tend.sock" TEND_CONFIG="$ROOT/config.toml"
export TEND_HOSTS=tmux TEND_HOST=tmux
mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$ROOT/bin"
cat > "$TEND_CONFIG" <<'TOML'
[discovery]
enabled = false

[reconciler]
codex_rollout_enabled = false

[collaboration]
enabled = true
wake = 'never'
scope = 'host'
TOML
# The stand-ins carry their provider's name; tmux runs them by that name.
ln -s "$HERE/fixture" "$ROOT/bin/claude"
ln -s "$HERE/fixture" "$ROOT/bin/codex"
export TEND_GO_PROOF_PAYLOADS="$HERE/payloads" TEND_GO_PROOF_TEND="$TEND_BIN"

# --- the servers -----------------------------------------------------------
# Panes that ignore their input: an EOF typed into a `cat` pane would close it.
HOLD='exec tail -f /dev/null'
tm "$DECOY" new-session -d -s decoy -n main -x 120 -y 30 "$HOLD"
tm "$DECOY" split-window -t decoy "$HOLD"
tm "$DECOY" new-window -d -t decoy -n other "$HOLD"
tm "$WORK" new-session -d -s work -n shell -x 120 -y 30 "$HOLD"
CALLER=$(tm "$WORK" display -p -t work '#{pane_id}')

start_tendd() {
  "$TENDD_BIN" --config "$TEND_CONFIG" >"$ROOT/tendd.log" 2>&1 &
  TENDD_PID=$!
  for _ in $(seq 1 100); do
    [ -S "$TEND_SOCKET" ] && return 0
    kill -0 "$TENDD_PID" 2>/dev/null || fail "tendd exited: $(cat "$ROOT/tendd.log")"
    sleep 0.1
  done
  fail "tendd did not create its socket"
}
start_tendd

# A real terminal on each server: the client `go` must (and must not) move.
attach() { # <server> <session>
  # A CI runner has no TERM; tmux will not attach without one.
  local cmd="stty cols 120 rows 30; TERM=xterm-256color exec tmux -L $1 -f /dev/null attach -t $2"
  local log="$OUT/client-$2.log"
  # Its stdin never ends: `script` would type an EOF into the pane.
  if [ "$(uname)" = Darwin ]; then
    sleep 100000 | script -q /dev/null sh -c "$cmd" >"$log" 2>&1 &
  else
    sleep 100000 | script -qfec "$cmd" /dev/null >"$log" 2>&1 &
  fi
  CLIENT_PIDS+=($!)
}
attach "$DECOY" decoy
attach "$WORK" work
for _ in $(seq 1 100); do
  [ "$(tm "$DECOY" list-clients | wc -l)" -ge 1 ] && [ "$(tm "$WORK" list-clients | wc -l)" -ge 1 ] && break
  sleep 0.1
done
[ "$(tm "$WORK" list-clients | wc -l | tr -d ' ')" = 1 ] || fail "the work server has no single attached client: $(tr -cd '[:print:]\n' < "$OUT/client-work.log" | tail -5)"
[ "$(tm "$DECOY" list-clients | wc -l | tr -d ' ')" = 1 ] || fail "the decoy server has no single attached client"

# --- the stand-ins launch themselves ---------------------------------------
T0=$(now_ms)
tm "$WORK" new-window -d -t work -n claude-task "$ROOT/bin/claude"
CLAUDE_PANE=$(tm "$WORK" display -p -t work:claude-task '#{pane_id}')
# The second ask comes later, so "longest waiting" has one answer.
sleep 1.5
tm "$WORK" new-window -d -t work -n codex-task "$ROOT/bin/codex"
CODEX_PANE=$(tm "$WORK" display -p -t work:codex-task '#{pane_id}')
tm "$DECOY" list-panes -a -F '#{pane_id}' | grep -qx "$CLAUDE_PANE" \
  || fail "the decoy server has no pane $CLAUDE_PANE; the collision this proves is missing"
WORK_SOCKET=$(tm "$WORK" display -p '#{socket_path}')
TMUX_ENV="$WORK_SOCKET,$(tm "$WORK" display -p -t "$CALLER" '#{pid},#{session_id}' | tr -d '$')"

CLAUDE_SESSION=5d2f8a61-3c1e-4b7a-9e04-7a1c2b9d8e30
CODEX_SESSION=019ad7c4-2b91-7e30-a5c8-4f0e9b1d6a27

# Rows as tendd has them: "<session> <state> <pane> <socket basename>".
rows() {
  "$TEND_BIN" status --json | python3 -c '
import json, os, sys
want = set(sys.argv[1:])
def walk(node):
    if isinstance(node, dict):
        if node.get("agent_session_id") in want:
            sock = node.get("tmux_socket") or ""
            print(node["agent_session_id"], node.get("state"), node.get("pane"), os.path.basename(sock))
        for value in node.values():
            walk(value)
    elif isinstance(node, list):
        for value in node:
            walk(value)
walk(json.load(sys.stdin))
' "$CLAUDE_SESSION" "$CODEX_SESSION" | sort -u
}

wait_rows() { # <expected rows, sorted>
  local want=$1 got=
  for _ in $(seq 1 100); do
    got=$(rows || true)
    [ "$got" = "$want" ] && return 0
    sleep 0.1
  done
  fail "tendd rows: want [$want] got [$got]"
}

WAITING=$(printf '%s\n' \
  "$CODEX_SESSION waiting_input $CODEX_PANE $WORK" \
  "$CLAUDE_SESSION waiting_choice $CLAUDE_PANE $WORK" | sort)
wait_rows "$WAITING"
T_ASKS=$(now_ms)
note "both asks reached tendd on $WORK: claude $CLAUDE_PANE, codex $CODEX_PANE"

# --- what must not change --------------------------------------------------
inventory() { # every pane on both servers, and tend's marks on each
  local server
  for server in "$DECOY" "$WORK"; do
    tm "$server" list-panes -a -F "$server #{pane_id} #{pane_pid} #{session_id} #{session_name} #{window_id} #{window_name} #{pane_title}"
    for pane in $(tm "$server" list-panes -a -F '#{pane_id}'); do
      tm "$server" show-options -p -t "$pane" | sed "s/^/$server $pane option /"
    done
  done
}
client_at() { # <server>: "<client> <session> <window> <pane>"
  tm "$1" list-clients -F '#{client_name} #{session_id} #{window_id} #{pane_id}'
}
BEFORE=$(inventory)
DECOY_CLIENT=$(client_at "$DECOY")
CLAUDE_PID=$(tm "$WORK" display -p -t "$CLAUDE_PANE" '#{pane_pid}')
CODEX_PID=$(tm "$WORK" display -p -t "$CODEX_PANE" '#{pane_pid}')

go() {
  env TMUX="$TMUX_ENV" TMUX_PANE="$CALLER" "$TEND_BIN" go
}
expect_client_on() { # <pane> <what>
  local at
  at=$(client_at "$WORK")
  [ "$(echo "$at" | awk '{print $4}')" = "$1" ] || fail "$2: the work client is at [$at], not $1"
  [ "$(client_at "$DECOY")" = "$DECOY_CLIENT" ] || fail "$2: the decoy client moved: [$(client_at "$DECOY")], was [$DECOY_CLIENT]"
}

expect_client_on "$CALLER" "before go"

# From a terminal on the other server: a client cannot cross servers, and
# the work server's own client is not the caller's to move. `go` says where
# the agent is and moves no one.
DECOY_CALLER=$(tm "$DECOY" display -p -t decoy:main '#{pane_id}')
DECOY_TMUX="$(tm "$DECOY" display -p '#{socket_path}'),$(tm "$DECOY" display -p -t "$DECOY_CALLER" '#{pid},#{session_id}' | tr -d '$')"
HANDOFF=$(env TMUX="$DECOY_TMUX" TMUX_PANE="$DECOY_CALLER" "$TEND_BIN" go)
expect_client_on "$CALLER" "go from the decoy server"
case "$HANDOFF" in
  *"attach -t"*) note "go from the decoy server handed off: $HANDOFF" ;;
  *) fail "go from the decoy server printed no handoff: [$HANDOFF]" ;;
esac

go
T_GO1=$(now_ms)
expect_client_on "$CLAUDE_PANE" "first go"
note "go → $CLAUDE_PANE (claude, longest waiting) on $WORK; the decoy client stayed"

# The person answers in the pane; the stand-in reports it like the provider.
tm "$WORK" send-keys -t "$CLAUDE_PANE" y Enter
wait_rows "$(printf '%s\n' \
  "$CODEX_SESSION waiting_input $CODEX_PANE $WORK" \
  "$CLAUDE_SESSION working $CLAUDE_PANE $WORK" | sort)"
go
T_GO2=$(now_ms)
expect_client_on "$CODEX_PANE" "second go"
note "go → $CODEX_PANE (codex) after the claude ask was answered"

AFTER=$(inventory)
if [ "$BEFORE" != "$AFTER" ]; then
  diff <(echo "$BEFORE") <(echo "$AFTER") >&2 || true
  fail "a pane's id, process, name, title or tend option changed"
fi
kill -0 "$CLAUDE_PID" 2>/dev/null || fail "the claude stand-in ($CLAUDE_PID) is gone"
kill -0 "$CODEX_PID" 2>/dev/null || fail "the codex stand-in ($CODEX_PID) is gone"
note "pane names, processes and ownership unchanged on both servers"

python3 - "$OUT/report.json" <<PY
import json, sys
json.dump({
    "result": "pass",
    "work_server": "$WORK",
    "decoy_server": "$DECOY",
    "claude_pane": "$CLAUDE_PANE",
    "codex_pane": "$CODEX_PANE",
    "ms": {
        "asks_seen": $T_ASKS - $T0,
        "first_go": $T_GO1 - $T_ASKS,
        "second_go": $T_GO2 - $T_GO1,
    },
    "inventory": """$AFTER""".splitlines(),
}, open(sys.argv[1], "w"), indent=2)
PY
note "pass ($OUT/report.json)"
