#!/usr/bin/env bash
# Build the fresh profile: dirs, guard shims, provider CLIs, scratch repo.
#   prepare.sh CLAUDE_ACCOUNT CODEX_ACCOUNT   (aas account names)
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CLAUDE_ACCT=${1:?claude aas account}; CODEX_ACCT=${2:?codex aas account}
REAL_PATH=$PATH
claude_bin=$(readlink -f "$(command -v claude)")
codex_bin=$(readlink -f "$(command -v codex)")
tmux_bin=$(command -v tmux); git_bin=$(command -v git)
# Provider sign-in comes from the owner's aas profiles (no new accounts).
claude_token=$(bash -c "eval \"\$(aas export '$CLAUDE_ACCT')\"; printf %s \"\$CLAUDE_CODE_OAUTH_TOKEN\"")
codex_home=$(bash -c "eval \"\$(aas export '$CODEX_ACCT')\"; printf %s \"\$CODEX_HOME\"")
[ -n "$claude_token" ] || { echo "no Claude token for $CLAUDE_ACCT" >&2; exit 1; }
[ -s "$codex_home/auth.json" ] || { echo "no Codex auth for $CODEX_ACCT" >&2; exit 1; }

. "$HERE/env.sh"
[ -e "$FRR" ] && { echo "$FRR exists; run cleanup.sh first" >&2; exit 1; }
mkdir -p "$HOME/.local/bin" "$FRR/bin" "$FRR/run" "$FRR/t" "$FRR/tmp" "$FRR/log" "$XDG_CONFIG_HOME"
chmod 700 "$FRR/run" "$FRR/t"
ln -s "$claude_bin" "$FRR/bin/claude"
ln -s "$codex_bin" "$FRR/bin/codex"
ln -s "$tmux_bin" "$FRR/bin/tmux"
ln -s "$git_bin" "$FRR/bin/git"
for c in launchctl brew open osascript aas; do
  cat > "$FRR/bin/$c" <<SH
#!/bin/sh
echo "\$(date +%T) refused: $c \$*" >> "$FRR/log/guard.log"
exit 1
SH
  chmod +x "$FRR/bin/$c"
done
install -m 0755 "$HERE/gh" "$FRR/bin/gh"

# Signed in: Claude through its token env (what `claude setup-token` gives),
# Codex through its own auth.json (copied back afterwards if it rotated).
umask 077
printf 'export CLAUDE_CODE_OAUTH_TOKEN=%q\n' "$claude_token" > "$FRR/claude-token.env"
mkdir -p "$HOME/.codex"
cp "$codex_home/auth.json" "$HOME/.codex/auth.json"
printf '%s\n' "$codex_home" > "$FRR/codex-source"
shasum -a 256 "$HOME/.codex/auth.json" | cut -d' ' -f1 > "$FRR/codex-auth.sha"
printf 'claude=%s\ncodex=%s\n' "$CLAUDE_ACCT" "$CODEX_ACCT" > "$FRR/accounts"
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
echo "prepared $FRR"
