#!/usr/bin/env bash
# Build the fresh profile: a new scratch root, guard shims, provider CLIs,
# provider sign-in, scratch repos. Prints the root (export it as FRR).
#   prepare.sh CLAUDE_TOKEN_FILE CODEX_AUTH_FILE
# Use dedicated test accounts: a Claude long-lived token (`claude
# setup-token`) and a Codex auth.json, each signed in only for this. The
# files are read, never written.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CLAUDE_TOKEN_FILE=${1:?claude token file}; CODEX_AUTH=${2:?codex auth.json}
[ -s "$CLAUDE_TOKEN_FILE" ] || { echo "no Claude token in $CLAUDE_TOKEN_FILE" >&2; exit 1; }
[ -s "$CODEX_AUTH" ] || { echo "no Codex auth.json at $CODEX_AUTH" >&2; exit 1; }
claude_bin=$(readlink -f "$(command -v claude)")
codex_bin=$(readlink -f "$(command -v codex)")
tmux_bin=$(command -v tmux); git_bin=$(command -v git)
node_bin=$(command -v node || true)

# A new, unique root, short enough for tmux's socket path.
FRR=$(cd "$(mktemp -d /tmp/frr.XXXXXX)" && pwd -P)
export FRR
. "$HERE/env.sh"
token=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
printf '%s\n' "$token" > "$FRR/.frr-owner"
mkdir -p "$HOME/.local/bin" "$FRR/bin" "$FRR/run" "$FRR/t" "$FRR/tmp" "$FRR/log" "$XDG_CONFIG_HOME"
chmod 700 "$FRR" "$FRR/run" "$FRR/t"
ln -s "$claude_bin" "$FRR/bin/claude"
ln -s "$codex_bin" "$FRR/bin/codex"
ln -s "$tmux_bin" "$FRR/bin/tmux"
ln -s "$git_bin" "$FRR/bin/git"
[ -n "$node_bin" ] && ln -s "$node_bin" "$FRR/bin/node"   # codex can be a node script
for c in launchctl brew open osascript aas; do
  cat > "$FRR/bin/$c" <<SH
#!/bin/sh
echo "\$(date +%T) refused: $c \$*" >> "$FRR/log/guard.log"
exit 1
SH
  chmod +x "$FRR/bin/$c"
done
install -m 0755 "$HERE/gh" "$FRR/bin/gh"

umask 077
printf 'export CLAUDE_CODE_OAUTH_TOKEN=%q\n' "$(tr -d '\n' < "$CLAUDE_TOKEN_FILE")" > "$FRR/claude-token.env"
mkdir -p "$HOME/.codex"
cp "$CODEX_AUTH" "$HOME/.codex/auth.json"
shasum -a 256 "$CODEX_AUTH" | cut -d' ' -f1 > "$FRR/codex-auth.sha"
umask 022

# A project with a remote we control (bare repo); GitHub on paper for gh.
git init -q --bare "$HOME/remote.git"
for p in greet-claude greet-codex; do
  git init -q -b main "$HOME/$p"
  git -C "$HOME/$p" -c user.name=Newcomer -c user.email=new@example.invalid commit -q --allow-empty -m Start
  git -C "$HOME/$p" config user.name Newcomer; git -C "$HOME/$p" config user.email new@example.invalid
  git -C "$HOME/$p" remote add origin "https://github.com/first-run/$p.git"
  git -C "$HOME/$p" remote set-url --push origin "$HOME/remote.git"
  git -C "$HOME/$p" push -q origin "main:$p-main"
done
echo "$FRR"
