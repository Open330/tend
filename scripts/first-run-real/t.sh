#!/usr/bin/env bash
# t.sh keys...  | t.sh -c (capture) : drive the terminal stand-in
. "$(dirname "$0")/env.sh"
S=$FRR/term.sock
if [ "${1:-}" = -c ]; then tmux -S $S capture-pane -p -t term ${2:+-S -$2} | sed '/^$/N;/^\n$/D'; else tmux -S $S send-keys -t term "$@"; fi
