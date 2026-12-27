#!/usr/bin/env bash
# Inside the container: two Claude Code sessions started by hand in tmux,
# before Tend exists. `api` stops on a question, `docs` finishes.
set -euo pipefail
(setsid python3 /opt/model.py >/dev/null 2>&1 &)
python3 - <<'P'
import json, os
key = os.environ["ANTHROPIC_API_KEY"][-20:]
json.dump({"hasCompletedOnboarding": True, "theme": "dark", "hasSeenAutoDefaultNotice": True,
           "customApiKeyResponses": {"approved": [key], "rejected": []},
           "projects": {"/home/dev/shop": {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True}}},
          open(os.path.expanduser("~/.claude.json"), "w"))
P
cat > ~/.tmux.conf <<'C'
set -g status-right ""
set -g status-left ""
set -g status-style "bg=#21262d,fg=#8b949e"
set -g window-status-current-style "bg=#1f6feb,fg=#ffffff"
set -g window-status-format " #W "
set -g window-status-current-format " #W "
set -g default-terminal "tmux-256color"
set -g focus-events on
C
echo "PS1='~/shop \$ '; export PATH=\$HOME/.local/bin:\$PATH" >> ~/.bashrc
cd ~/shop
tmux new-session -d -s work -x "${COLS:-100}" -y "${ROWS:-26}" -n shell
tmux new-window -d -t work -n api claude 'Write the orders migration and test it'
tmux new-window -d -t work -n docs claude 'Tidy the README'
for _ in $(seq 60); do
  sleep .5
  tmux capture-pane -p -t work:api | grep -qi 'esc to cancel' &&
    tmux capture-pane -p -t work:docs | grep -q 'broken links' && exit 0
done
echo 'first-look: the two sessions did not reach their screens' >&2
exit 1
