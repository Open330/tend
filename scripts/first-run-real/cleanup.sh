#!/usr/bin/env bash
# Remove one scratch root and exactly what it started:
#   cleanup.sh FRR
# Each tmux server by its own socket, tendd by the pid holding its socket,
# and any leftover only when its environment shows HOME is this root's home.
# The provider credentials it was given are never written.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FRR=$(cd "${1:?usage: cleanup.sh FRR}" 2>/dev/null && pwd -P) || { echo "no scratch root at $1"; exit 0; }
case "$FRR" in /private/tmp/frr.*|/tmp/frr.*) ;; *) echo "refusing: $FRR is not a scratch root" >&2; exit 1 ;; esac
[ -s "$FRR/.frr-owner" ] || { echo "refusing: $FRR has no owner marker" >&2; exit 1; }
export FRR
. "$HERE/env.sh"
owned() { ps eww -o command= -p "$1" 2>/dev/null | grep -q " HOME=$FRR/home "; }
tendd_pid=$(lsof -t "$FRR/run/tend.sock" 2>/dev/null | head -1)
for sock in "$FRR"/t/tmux-*/* "$FRR/term.sock"; do
  [ -S "$sock" ] && tmux -S "$sock" kill-server 2>/dev/null
done
[ -n "$tendd_pid" ] && owned "$tendd_pid" && kill "$tendd_pid" 2>/dev/null
sleep 1
for pid in $(pgrep -f "$FRR/" 2>/dev/null); do
  owned "$pid" && kill "$pid" 2>/dev/null
done
sleep 1
for pid in $(pgrep -f "$FRR/" 2>/dev/null); do
  owned "$pid" && kill -9 "$pid" 2>/dev/null
done
if [ -s "$HOME/.codex/auth.json" ] && [ "$(shasum -a 256 "$HOME/.codex/auth.json" | cut -d' ' -f1)" != "$(cat "$FRR/codex-auth.sha")" ]; then
  echo "note: Codex refreshed its sign-in during the run; the auth.json you gave may need signing in again" >&2
fi
rm -rf "$FRR"
echo "removed $FRR"
