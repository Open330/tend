#!/usr/bin/env bash
# Remove the fresh profile and everything it started, by socket and path
# only. A Codex sign-in that refreshed during the run goes back to the aas
# profile it came from (the copy's refresh token replaced the original's).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$HERE/env.sh"
[ -d "$FRR" ] || { echo "nothing at $FRR"; exit 0; }
case "$FRR" in /tmp/*|/private/tmp/*) ;; *) echo "refusing to clean $FRR" >&2; exit 1 ;; esac
for sock in "$FRR"/t/tmux-*/* "$FRR/term.sock"; do
  [ -S "$sock" ] && tmux -S "$sock" kill-server 2>/dev/null
done
for pid in $(pgrep -f "$FRR/" 2>/dev/null); do kill "$pid" 2>/dev/null; done
sleep 1
for pid in $(pgrep -f "$FRR/" 2>/dev/null); do kill -9 "$pid" 2>/dev/null; done
if [ -s "$FRR/codex-source" ] && [ -s "$HOME/.codex/auth.json" ]; then
  src=$(cat "$FRR/codex-source")
  now=$(shasum -a 256 "$HOME/.codex/auth.json" | cut -d' ' -f1)
  if [ "$now" != "$(cat "$FRR/codex-auth.sha")" ] && python3 -c 'import json,sys;json.load(open(sys.argv[1]))' "$HOME/.codex/auth.json" 2>/dev/null; then
    cp "$HOME/.codex/auth.json" "$src/auth.json.frr-new" && mv "$src/auth.json.frr-new" "$src/auth.json"
    echo "Codex sign-in refreshed during the run: copied back to its aas profile"
  fi
fi
rm -rf "$FRR"
left=$(pgrep -fl "$FRR/" 2>/dev/null)
[ -n "$left" ] && echo "still running: $left" >&2
echo "removed $FRR"
