#!/usr/bin/env bash
# A real first task, timed, from a fresh profile, with real providers.
# Runs on a Mac or Linux host with tmux, git, curl, python3 and claude
# and/or codex. Never on a machine someone is using:
# it starts its own tendd and tmux servers (isolated, removed at the end).
#
#   scripts/first-run-real/run.sh [--tag vX.Y.Z | --bin DIR]
#       --claude-token-file FILE --codex-auth FILE [--agents "claude codex"] [--keep] OUT
#
# Sign in with dedicated test accounts with a spend cap, not your own: a
# Claude long-lived token (`claude setup-token`) and a Codex auth.json. They
# are read, never written (a Codex refresh is reported at cleanup). Nothing
# is uploaded; Create PR uses a stand-in gh and a bare repository.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TAG=latest BIN= CLAUDE= CODEX= AGENTS="claude codex" KEEP=
while [ $# -gt 1 ]; do
  case "$1" in
    --tag) TAG=$2; shift 2 ;; --bin) BIN=$(cd "$2" && pwd); shift 2 ;;
    --claude-token-file) CLAUDE=$2; shift 2 ;; --codex-auth) CODEX=$2; shift 2 ;;
    --agents) AGENTS=$2; shift 2 ;; --keep) KEEP=1; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
OUT=$(mkdir -p "${1:?usage: run.sh [options] OUT}" && cd "$1" && pwd)
FRR=$("$HERE/prepare.sh" "${CLAUDE:?--claude-token-file FILE}" "${CODEX:?--codex-auth FILE}" | tail -1)
export FRR
. "$HERE/env.sh"
echo "scratch root: $FRR"
if [ "$KEEP" ]; then echo "kept: remove with $HERE/cleanup.sh $FRR"; else trap '"$HERE/cleanup.sh" "$FRR"' EXIT; fi

# Install, timed: the release archive for this platform (what the README's
# "More install options" describe), or binaries you built.
t0=$(python3 -c 'import time;print(time.time())')
if [ -n "$BIN" ]; then
  install -m 0755 "$BIN/tend" "$BIN/tendd" "$HOME/.local/bin/"
else
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=aarch64-apple-darwin ;; Darwin-x86_64) target=x86_64-apple-darwin ;;
    Linux-aarch64) target=aarch64-unknown-linux-gnu ;; Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  esac
  [ "$TAG" = latest ] && TAG=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/Open330/tend/releases/latest | sed 's#.*/##')
  a=tend-$TAG-$target; base=https://github.com/Open330/tend/releases/download/$TAG
  (cd "$FRR/tmp" && curl -fsSLO "$base/$a.tar.gz" && curl -fsSLO "$base/$a.sha256" \
    && shasum -a 256 -c "$a.sha256" >/dev/null && tar xzf "$a.tar.gz" \
    && install -m 0755 "$a/tend" "$a/tendd" "$HOME/.local/bin/")
fi
t1=$(python3 -c 'import time;print(time.time())')
printf '{"install_seconds": %s, "source": "%s", "version": "%s"}\n' \
  "$(python3 -c "print(round($t1-$t0,1))")" "${BIN:-$TAG}" "$(tend --version)" > "$OUT/install.json"
cat "$OUT/install.json"

# The person's terminal: a tmux server Tend cannot see (outside its
# TMUX_TMPDIR), running a plain shell with TMUX unset.
cat > "$FRR/term-rc" <<RC
. "$HERE/env.sh"
. "\$FRR/claude-token.env"
unset TMUX TMUX_PANE
PS1='newcomer\$ '
RC
tmux -S "$FRR/term.sock" -f /dev/null new-session -d -s term -x 160 -y 48 \
  "bash --noprofile --rcfile $FRR/term-rc -i"
status=0
for agent in $AGENTS; do
  python3 "$HERE/walk.py" "$agent" "$OUT/$agent" || status=1
done
cp "$FRR/log/"*.log "$OUT/" 2>/dev/null || true
exit $status
