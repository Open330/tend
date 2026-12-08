#!/usr/bin/env bash
# One run against the supplied revision's binaries. Hosted Linux CI only.
set -euo pipefail

[[ ${RUNNER_ENVIRONMENT:-} == github-hosted && ${GITHUB_ACTIONS:-} == true && $(uname) == Linux ]] || {
  echo "First task timing runs on GitHub-hosted Linux." >&2
  exit 2
}
[[ $# == 4 ]] || { echo "usage: $0 BIN_DIR REVISION VARIANT OUTPUT" >&2; exit 2; }
fixture_scripts=$(cd "$(dirname "$0")" && pwd)
sandbox=$(cd "$fixture_scripts/../.." && pwd)/scripts/tend-sandbox.sh
bin_dir=$(cd "$1" && pwd)
revision=$2
variant=$3
output=$4

unset TMUX TMUX_PANE RMUX RMUX_PANE
root=$(mktemp -d /tmp/tend-timing.XXXXXXXX)
name=timing-${root##*.}
name=${name,,}
export TIMING_ROOT=$root TIMING_TEND=$bin_dir/tend
export PATH="$fixture_scripts:$bin_dir:$PATH"
# Use a fresh config and state, including all provider state, every sample.
export HOME="$root/home" XDG_CONFIG_HOME="$root/config" XDG_STATE_HOME="$root/state" XDG_CACHE_HOME="$root/cache"
export CLAUDE_CONFIG_DIR="$root/claude"
mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$CLAUDE_CONFIG_DIR" "$root/project"
git -C "$root/project" init -q
git -C "$root/project" -c user.name=Fixture -c user.email=fixture@example.invalid commit -q --allow-empty -m Fixture
sandbox_args=(--name "$name" --tend "$bin_dir/tend" --tendd "$bin_dir/tendd")
cleanup() {
  local status=$?
  trap - EXIT
  if (( status != 0 )); then
    if [[ -n ${TEND_SANDBOX_LOG:-} && -f $TEND_SANDBOX_LOG ]]; then
      tail -60 "$TEND_SANDBOX_LOG" | sed "s/${token:-never-a-token}/<token>/g" >&2
    fi
  fi
  "$sandbox" down "${sandbox_args[@]}" >/dev/null 2>&1 || true
  rm -rf -- "$root"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
token=$(openssl rand -hex 24)
cat > "$root/config.toml" <<TOML
[discovery]
enabled = false
[reconciler]
enabled = false
[dashboard]
enabled = true
bind = "127.0.0.1:$port"
token = "$token"
allow_work_start = true
[mcp.guide]
agent = "claude"
[pipeline.solo]
[[pipeline.solo.agent]]
alias = "impl"
program = "claude"
[[route]]
match = '^first-task-fixture$'
pipeline = "solo"
TOML

"$sandbox" up "${sandbox_args[@]}" --config "$root/config.toml" --extra-path "$fixture_scripts"
eval "$("$sandbox" env "${sandbox_args[@]}")"
tmux set-environment -g TIMING_ROOT "$TIMING_ROOT"
tmux set-environment -g TIMING_TEND "$TIMING_TEND"
tmux set-environment -g CLAUDE_CONFIG_DIR "$CLAUDE_CONFIG_DIR"
# The legacy route selects a team; work up uses the daemon's working
# directory. A route that claims the folder would block the new task path.
(cd "$root/project" && "$sandbox" daemon "${sandbox_args[@]}")
# The operator's project picker uses recent folders. Seed only a known
# project, with no prompt or result that could satisfy the timing checks.
tmux new-window -d -t "$TEND_SANDBOX_HOLDER" -n project -c "$root/project" \
  "printf '%s' '{\"session_id\":\"timing-project\",\"cwd\":\"$root/project\"}' | '$TIMING_TEND' hook claude --event session_start; sleep infinity"
for (( attempt=0; attempt<80; attempt++ )); do
  if curl -fsS -H "Authorization: Bearer $token" "http://127.0.0.1:$port/api/fleet" 2>/dev/null | grep -F 'timing-project' >/dev/null; then
    break
  fi
  sleep 0.25
done
(( attempt < 80 )) || { echo "Fixture project did not register" >&2; exit 1; }

TIMING_URL="http://127.0.0.1:$port" TIMING_TOKEN=$token \
  node "$fixture_scripts/walkthrough.mjs" "$revision" "$variant" "$output"
