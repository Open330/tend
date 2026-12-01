#!/usr/bin/env bash
# A real first task, timed, from a fresh profile, with your own provider
# sign-ins from aas. Runs on a Mac or Linux host with tmux, git, curl,
# python3, claude and/or codex, and aas. Never on a machine someone is using:
# it starts its own tendd and tmux servers (isolated, removed at the end).
#
#   scripts/first-run-real/run.sh [--tag vX.Y.Z | --bin DIR]
#       --claude ACCOUNT --codex ACCOUNT [--agents "claude codex"] [--keep] OUT
#
# Accounts are aas names (`aas list`). Pick ones no running agent uses: a
# Codex copy that refreshes its sign-in rotates the token (cleanup.sh copies
# the new one back). Nothing is uploaded; Create PR uses a stand-in gh and
# a bare repository in the fresh home.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TAG=latest BIN= CLAUDE= CODEX= AGENTS="claude codex" KEEP=
while [ $# -gt 1 ]; do
  case "$1" in
    --tag) TAG=$2; shift 2 ;; --bin) BIN=$(cd "$2" && pwd); shift 2 ;;
    --claude) CLAUDE=$2; shift 2 ;; --codex) CODEX=$2; shift 2 ;;
    --agents) AGENTS=$2; shift 2 ;; --keep) KEEP=1; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
OUT=$(mkdir -p "${1:?usage: run.sh [options] OUT}" && cd "$1" && pwd)
"$HERE/prepare.sh" "${CLAUDE:?--claude ACCOUNT}" "${CODEX:?--codex ACCOUNT}"
. "$HERE/env.sh"
[ "$KEEP" ] || trap '"$HERE/cleanup.sh"' EXIT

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
printf '{"install_seconds": %s, "source": "%s", "version": "%s", "accounts": "%s"}\n' \
  "$(python3 -c "print(round($t1-$t0,1))")" "${BIN:-$TAG}" "$(tend --version)" \
  "$(tr '\n' ' ' < "$FRR/accounts")" > "$OUT/install.json"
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
