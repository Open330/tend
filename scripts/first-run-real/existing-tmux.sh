#!/usr/bin/env bash
# Tend arrives in a tmux someone already works in (C7-C): their panes
# (shells, an editor, logs, real Claude and Codex they started by hand) are
# there first, with no Tend configuration. Then Tend is installed and the
# person runs `tend status`; each provider is made to ask a real first
# question; `tend go` must land on that exact pane; and the panes' names,
# PIDs and tmux options must be exactly as the person left them.
#
#   scripts/first-run-real/existing-tmux.sh [--tag vX.Y.Z | --bin DIR]
#       --claude-token-file FILE --codex-auth FILE
#       [--agents "claude codex"] [--hooks] [--keep] OUT
#
# --hooks adds the next step a person takes: `tend init --component
# claude-hooks,codex-hooks` (preview, Yes), then one more question each.
#
# Same rules as run.sh: dedicated test accounts, a host nobody is using, a
# new scratch root (own HOME, XDG dirs, tendd socket, tmux servers), guard
# shims for launchctl/brew/open/osascript/aas, nothing uploaded, and the
# root removed at the end (--keep leaves it; then cleanup.sh ROOT).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TAG=latest BIN= CLAUDE= CODEX= AGENTS="claude codex" KEEP= HOOKS=
while [ $# -gt 1 ]; do
  case "$1" in
    --tag) TAG=$2; shift 2 ;; --bin) BIN=$(cd "$2" && pwd); shift 2 ;;
    --claude-token-file) CLAUDE=$2; shift 2 ;; --codex-auth) CODEX=$2; shift 2 ;;
    --agents) AGENTS=$2; shift 2 ;; --keep) KEEP=1; shift ;; --hooks) HOOKS=1; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
OUT=$(mkdir -p "${1:?usage: existing-tmux.sh [options] OUT}" && cd "$1" && pwd)
FRR=$("$HERE/prepare.sh" "${CLAUDE:?--claude-token-file FILE}" "${CODEX:?--codex-auth FILE}" | tail -1)
export FRR
. "$HERE/env.sh"
echo "scratch root: $FRR"
if [ "$KEEP" ]; then echo "kept: remove with $HERE/cleanup.sh $FRR"; else trap '"$HERE/cleanup.sh" "$FRR"' EXIT; fi

# The person's own shells run inside their tmux, so unlike the newcomer's
# plain terminal they keep TMUX/TMUX_PANE (an agent started from one
# inherits them, as it would on any machine).
cat > "$FRR/person-rc" <<RC
export FRR=$FRR
_tmux=\$TMUX _pane=\$TMUX_PANE
. "$HERE/env.sh"
. "\$FRR/claude-token.env"
export TMUX=\$_tmux TMUX_PANE=\$_pane; unset _tmux _pane
PS1='person\$ '
RC
status=0
# The walk (and every tend it runs) sees only an allowlisted environment.
env -i HOME="$HOME" PATH="$PATH" LANG="$LANG" TERM="$TERM" TMPDIR="$TMPDIR" \
  TMUX_TMPDIR="$TMUX_TMPDIR" XDG_CONFIG_HOME="$XDG_CONFIG_HOME" \
  XDG_DATA_HOME="$XDG_DATA_HOME" XDG_STATE_HOME="$XDG_STATE_HOME" \
  XDG_CACHE_HOME="$XDG_CACHE_HOME" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" FRR="$FRR" \
  EXISTING_AGENTS="$AGENTS" EXISTING_HOOKS="$HOOKS" EXISTING_TAG="$TAG" EXISTING_BIN="$BIN" \
  python3 "$HERE/existing.py" "$OUT" || status=1
cp "$FRR/log/"*.log "$OUT/" 2>/dev/null || true
exit $status
