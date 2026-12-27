#!/usr/bin/env bash
# Inside the container, after setup.sh: print every dialog Claude Code can
# wait on, at two widths. The output is the format of
# crates/tend/src/screen/fixtures/claude-dialogs.txt.
set -euo pipefail
version=$(claude --version | cut -d' ' -f1)
names='twoquestions migrate runbash writefile fetchpage planit'
cap() { echo "=== $version $1 $2"; tmux capture-pane -p -t "$1:$2" | sed 's/[ \t]*$//' | cat -s; }
key() { tmux send-keys -t "$1" "$2"; sleep .7; }
cd ~/shop
for width in 110 44; do
  tmux new-session -d -s "w$width" -x "$width" -y 45
  for n in $names; do
    mode=default; [ "$n" != planit ] || mode=plan
    tmux new-window -d -t "w$width" -n "$n" claude --permission-mode "$mode" "$n now"
  done
done
sleep 14
for s in w110 w44; do
  for n in $names; do cap $s "$n"; done
  key $s:runbash Down; cap $s runbash
  key $s:migrate Down; cap $s migrate
  key $s:twoquestions Enter; cap $s twoquestions
  for _ in 1 2 3; do key $s:twoquestions Down; done; cap $s twoquestions
  for _ in 1 2 3; do key $s:twoquestions Up; done
  key $s:twoquestions Enter; key $s:twoquestions Right; cap $s twoquestions
done
