#!/usr/bin/env bash
# Install tend + tendd into the fresh profile's ~/.local/bin: the release
# archive for this platform (what the README's "More install options"
# describe, sha256 checked), or binaries you built. Needs env.sh sourced.
#   install.sh TAG|latest [BIN_DIR]
set -euo pipefail
TAG=${1:?tag or latest}; BIN=${2:-}
: "${FRR:?source env.sh first}"
if [ -n "$BIN" ]; then
  install -m 0755 "$BIN/tend" "$BIN/tendd" "$HOME/.local/bin/"
  exit 0
fi
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin ;; Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-aarch64) target=aarch64-unknown-linux-gnu ;; Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  *) echo "no release archive for $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac
[ "$TAG" = latest ] && TAG=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/Open330/tend/releases/latest | sed 's#.*/##')
a=tend-$TAG-$target; base=https://github.com/Open330/tend/releases/download/$TAG
cd "$FRR/tmp" && curl -fsSLO "$base/$a.tar.gz" && curl -fsSLO "$base/$a.sha256" \
  && shasum -a 256 -c "$a.sha256" >/dev/null && tar xzf "$a.tar.gz" \
  && install -m 0755 "$a/tend" "$a/tendd" "$HOME/.local/bin/"
