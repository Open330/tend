# Source me with FRR set to the scratch root prepare.sh made: a fresh,
# isolated newcomer profile. Nothing here touches the user's HOME, tmux
# servers, tendd or launchd.
: "${FRR:?FRR must name the scratch root prepare.sh created}"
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
