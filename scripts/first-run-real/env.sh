# Source me: a fresh, isolated newcomer profile under $FRR (default /tmp/frr).
# Nothing here touches the owner's HOME, tmux servers, tendd or launchd.
: "${FRR:=/tmp/frr}"
export FRR
export REAL_HOME="${REAL_HOME:-$HOME}"
export HOME="$FRR/home"
export XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share"
export XDG_STATE_HOME="$HOME/.local/state" XDG_CACHE_HOME="$HOME/.cache"
export XDG_RUNTIME_DIR="$FRR/run" TMUX_TMPDIR="$FRR/t" TMPDIR="$FRR/tmp/"
export PATH="$HOME/.local/bin:$FRR/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export LANG=en_US.UTF-8 TERM=xterm-256color
unset TMUX TMUX_PANE TEND_SOCKET TEND_CONFIG CLAUDE_CONFIG_DIR CODEX_HOME \
      CLAUDE_CODE_OAUTH_TOKEN TEND_HOST ZDOTDIR
