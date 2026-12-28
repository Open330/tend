#!/bin/sh
# Install tend and tendd.
#
#   curl -fsSL https://raw.githubusercontent.com/Open330/tend/main/scripts/install.sh | sh
#
# Downloads the latest release for this computer, checks its published
# SHA-256 and puts `tend` and `tendd` in ~/.local/bin (or where a copy under
# your home folder already is). It needs no Rust and no root, and changes no
# shell, tmux or agent settings. An update also renews the systemd service an
# older `tend init` set up, if that one cannot start tendd.
#
# Arguments go to `tend init`, which is run only when there are any:
#
#   curl -fsSL https://… | sh -s -- --preset standard --yes
#   curl -fsSL https://… | sh -s -- --dry-run
#
# Environment:
#   TEND_VERSION=v0.10.91    a release other than the latest
#   TEND_INSTALL_DIR=DIR     another folder for the two binaries
#   TEND_FROM_SOURCE=1       build with cargo instead (also implied by
#                            TEND_REPO_URL or TEND_REPO_REF)

# POSIX only: `/bin/sh` is dash on Debian and Ubuntu, which has no `pipefail`.
set -eu

say() { printf 'tend-install: %s\n' "$*" >&2; }
fail() { say "$*"; exit 1; }

work_dir=
staged_dir=
cleanup() {
  [ -z "$work_dir" ] || rm -rf "$work_dir"
  [ -z "$staged_dir" ] || rm -f "$staged_dir/.tend.new.$$" "$staged_dir/.tendd.new.$$"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

# Git Bash, MSYS2 and Cygwin have a POSIX shell but tend's Unix build does not
# run there. A native Windows install goes through PowerShell and rmux, or WSL
# runs this script as is.
windows_notice() {
  cat >&2 <<'WINDOWS_NOTICE'
tend-install: this is a Windows shell, which this script does not install into.

For a native install, use PowerShell with rmux as the multiplexer — the steps
are under "Native install (rmux)" in docs/WINDOWS.md. Or install inside WSL2,
where tmux and this script work unchanged:

  wsl --install                 # once, if you have no distribution yet
  wsl                           # then, inside it:
  curl -fsSL https://raw.githubusercontent.com/Open330/tend/main/scripts/install.sh | sh

Windows Terminal attaches to that distribution like any other shell, so
`tend watch` runs in a Windows Terminal tab with nothing bridging in between.

See docs/WINDOWS.md for what works natively and what is left.
WINDOWS_NOTICE
}

need() {
  command -v "$1" >/dev/null 2>&1 && return 0
  say "missing dependency: $1"
  case "$1" in
    cargo) say 'install rustup: https://rustup.rs' ;;
    *) say "install $1 with your package manager" ;;
  esac
  exit 1
}

release_target() {
  case "$(uname -s 2>/dev/null)" in
    Darwin) target_os=apple-darwin ;;
    Linux) target_os=unknown-linux-gnu ;;
    *) return 1 ;;
  esac
  case "$(uname -m 2>/dev/null)" in
    x86_64 | amd64) target_arch=x86_64 ;;
    arm64 | aarch64) target_arch=aarch64 ;;
    *) return 1 ;;
  esac
  printf '%s-%s' "$target_arch" "$target_os"
}

fetch() { # url file; tries a cut-off download again, up to three times
  fetch_try=1
  until fetch_once "$1" "$2"; do
    [ "$fetch_try" -lt 3 ] || return 1
    sleep "$fetch_try"
    fetch_try=$((fetch_try + 1))
  done
}

fetch_once() { # url file
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    fail 'curl or wget is needed'
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    fail 'sha256sum or shasum is needed to check the download'
  fi
}

latest_version() {
  # The page redirects to the tag; unlike the API it has no hourly limit.
  if command -v curl >/dev/null 2>&1; then
    curl -fsSLI --retry 2 -o /dev/null -w '%{url_effective}' "$releases/latest" | sed -n 's|.*/releases/tag/||p'
  else
    fetch https://api.github.com/repos/Open330/tend/releases/latest "$work_dir/latest.json"
    sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$work_dir/latest.json" | head -n 1
  fi
}

# Update the copy the person already runs rather than adding a second one that
# their PATH may hide.
choose_dir() {
  if [ -n "${TEND_INSTALL_DIR:-}" ]; then
    case "$TEND_INSTALL_DIR" in
      /*) install_dir=$TEND_INSTALL_DIR ;;
      *) fail 'TEND_INSTALL_DIR must be an absolute path' ;;
    esac
    return 0
  fi
  install_dir=$HOME/.local/bin
  existing=$(command -v tend 2>/dev/null) || return 0
  case "$existing" in
    "$HOME"/*) install_dir=${existing%/*} ;;
    /*)
      if command -v brew >/dev/null 2>&1 && brew list --formula tend >/dev/null 2>&1; then
        fail 'Homebrew already installed tend. Update it with: brew upgrade tend'
      fi
      fail "tend is already installed at $existing. Update it the way it was installed, or set TEND_INSTALL_DIR."
      ;;
  esac
}

install_release() {
  target=$(release_target) ||
    fail "no release for $(uname -s) $(uname -m). Build it instead: set TEND_FROM_SOURCE=1 (needs Rust)."
  need tar
  releases=https://github.com/Open330/tend/releases
  version=${TEND_VERSION:-$(latest_version)}
  case "$version" in
    v[0-9]*) ;;
    [0-9]*) version=v$version ;;
    *) fail "could not find the latest release; see $releases" ;;
  esac
  name=tend-$version-$target

  say "downloading tend $version ($target)"
  fetch "$releases/download/$version/$name.tar.gz" "$work_dir/$name.tar.gz" ||
    fail "could not download $name.tar.gz; see $releases"
  fetch "$releases/download/$version/$name.sha256" "$work_dir/$name.sha256" ||
    fail "could not download the checksum of $name"
  published=$(sed -n 's/^\([0-9a-fA-F]\{64\}\).*/\1/p' "$work_dir/$name.sha256" | head -n 1)
  actual=$(sha256_of "$work_dir/$name.tar.gz")
  if [ -z "$published" ] || [ "$published" != "$actual" ]; then
    fail "checksum mismatch for $name.tar.gz; nothing was installed"
  fi
  tar -xzf "$work_dir/$name.tar.gz" -C "$work_dir"
  for bin in tend tendd; do
    [ -f "$work_dir/$name/$bin" ] || fail "$name.tar.gz has no $bin; nothing was installed"
  done
  # An older glibc, or musl, cannot run the release.
  { "$work_dir/$name/tend" --version && "$work_dir/$name/tendd" --version; } >/dev/null 2>&1 ||
    fail 'the release does not run on this system. Build it instead: set TEND_FROM_SOURCE=1 (needs Rust).'

  mkdir -p "$install_dir"
  for bin in tend tendd; do
    [ ! -d "$install_dir/$bin" ] || fail "$install_dir/$bin is a folder; nothing was installed"
  done
  staged_dir=$install_dir
  # Copy beside the target, then rename: a running tendd keeps its old file.
  for bin in tend tendd; do
    cp "$work_dir/$name/$bin" "$install_dir/.$bin.new.$$"
    chmod 755 "$install_dir/.$bin.new.$$"
  done
  for bin in tendd tend; do
    mv -f "$install_dir/.$bin.new.$$" "$install_dir/$bin" ||
      fail "could not replace $install_dir/$bin; run this again so tend and tendd match"
  done
  staged_dir=
}

install_from_source() {
  need cargo
  need git
  url=${TEND_REPO_URL:-https://github.com/Open330/tend.git}
  ref=${TEND_REPO_REF:-main}
  say "cloning $url ($ref)"
  git clone --quiet --depth 1 --branch "$ref" "$url" "$work_dir/src" ||
    fail "could not clone $url at $ref"
  say 'building tendd and tend; this takes several minutes'
  cargo install --quiet --path "$work_dir/src/crates/tendd" --locked
  cargo install --quiet --path "$work_dir/src/crates/tend-cli" --locked
  install_dir=${CARGO_HOME:-$HOME/.cargo}/bin
}

# Up to v0.10.94 `tend init` wrote the same service file everywhere, one that
# cannot run this tendd. Set it up again for whoever has it on and never edited
# it; `tend status` tells the others what to do.
is_old_unit() {
  [ -f "$unit" ] && [ "$(cksum <"$unit")" = '2413458414 597' ]
}
renew_service() {
  # tend, too, ignores a relative XDG_DATA_HOME.
  case "${XDG_DATA_HOME:-}" in
    /*) unit=$XDG_DATA_HOME/systemd/user/tendd.service ;;
    *) unit=$HOME/.local/share/systemd/user/tendd.service ;;
  esac
  is_old_unit && systemctl --user is-enabled --quiet tendd.service 2>/dev/null || return 0
  # A release from before the fix has nothing better to write, and without a
  # user manager tend plans nothing.
  "$install_dir/tend" init --component tendd-systemd --dry-run </dev/null 2>&1 |
    grep -q '~ edit .*(tendd-systemd)' || return 0
  say 'the service that starts tendd at login is from an older tend; setting it up again'
  if "$install_dir/tend" init --component tendd-systemd --yes </dev/null >"$work_dir/service.log" 2>&1; then
    say 'tendd now runs from that service, in this version'
    had_tend=
  else
    cat "$work_dir/service.log" >&2 || :
    say "that did not work. Try: $install_dir/tend init --component tendd-systemd"
  fi
}

main() {
  case "$(uname -s 2>/dev/null)" in
    MINGW* | MSYS* | CYGWIN* | Windows_NT) windows_notice; exit 1 ;;
  esac
  work_dir=$(mktemp -d "${TMPDIR:-/tmp}/tend-install.XXXXXX")

  had_tend=
  if [ -n "${TEND_FROM_SOURCE:-}${TEND_REPO_URL:-}${TEND_REPO_REF:-}" ]; then
    install_from_source
  else
    choose_dir
    [ ! -e "$install_dir/tend" ] || had_tend=1
    install_release
  fi
  cli=$("$install_dir/tend" --version) || fail "$install_dir/tend does not run"
  "$install_dir/tendd" --version >/dev/null || fail "$install_dir/tendd does not run"
  say "installed $cli in $install_dir"
  case " $* " in
    *' --dry-run '*) ;; # asked to change no settings
    *) renew_service ;;
  esac
  [ -z "$had_tend" ] || say 'updated. Restart a running daemon with: tend daemon restart'

  run=tend
  case ":$PATH:" in
    *":$install_dir:"*)
      hash -r 2>/dev/null || :
      first=$(command -v tend) || first=
      if [ "$first" != "$install_dir/tend" ]; then
        run="$install_dir/tend"
        say "your PATH finds another tend first: $first"
      fi
      ;;
    *)
      run="$install_dir/tend"
      say "$install_dir is not on your PATH. Add it to this shell, and to your shell's startup file:"
      # shellcheck disable=SC2016 # printed for the person to copy
      printf '\n  export PATH="%s:$PATH"\n\n' "$install_dir" >&2
      ;;
  esac
  command -v tmux >/dev/null 2>&1 ||
    say 'tmux was not found. tend follows agents that run in tmux 3.x; install it first.'

  if [ "$#" -gt 0 ]; then
    PATH="$install_dir:$PATH"
    export PATH
    cleanup
    work_dir=
    exec tend init "$@"
  fi
  say "next: run \`$run status\` to see the agents in your tmux."
}

# Everything is in main, so a download cut short runs nothing.
main "$@"
