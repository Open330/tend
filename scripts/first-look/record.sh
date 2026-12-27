#!/usr/bin/env bash
# Walk the README's path on a clean computer and record it.
#
#   scripts/first-look/record.sh          time the steps, write docs/first-look.gif
#   scripts/first-look/record.sh --time   only time the steps
#
# Needs Docker; the recording also needs vhs and ffmpeg. Real Claude Code and the
# released Tend, installed by scripts/install.sh. Only the model's replies
# are canned (model.py), so there is no account and no cost. This checkout's
# screen rules are used in place of the release's.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
name=tend-first-look
trap 'docker rm -f $name >/dev/null 2>&1 || :' EXIT
docker build -q -t $name "$here" >/dev/null
docker rm -f $name >/dev/null 2>&1 || :
docker run -d --name $name -e TERM=xterm-256color -e COLORTERM=truecolor $name sleep infinity >/dev/null
docker exec -i $name sh -c 'mkdir -p ~/.config/tend/agents; cat > ~/.config/tend/agents/claude.toml' < "$root/crates/tend/src/screen/agents/claude.toml"
docker exec -i $name sh -c 'cat > ~/install.sh' < "$root/scripts/install.sh"
docker exec $name /opt/setup.sh

docker exec -i $name bash <<'IN'
set -euo pipefail
ms() { date +%s%3N; }
t0=$(ms); sh ~/install.sh 2>/dev/null; t1=$(ms)
tmux send-keys -t work:shell 'tend status' Enter
until tmux capture-pane -p -t work:shell | grep -q '^Your turn (1)'; do
  [ $(($(ms) - t1)) -lt 60000 ] || { echo 'the question never reached Your turn' >&2; exit 1; }
  sleep .1
done
t2=$(ms)
echo "install $((t1 - t0)) ms, first status with the question in Your turn $((t2 - t1)) ms"
tmux send-keys -t work:shell clear Enter
IN
[ "${1:-}" != --time ] || exit 0

out=$(mktemp -d)
(cd "$out" && vhs "$here/first-look.tape" >/dev/null)
seconds=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$out/first-look.gif")
case "$seconds" in 9.[3-9]* | 10.*) ;; *) echo "the clip is $seconds s, not about 9.6: record again when the computer is less busy" >&2; exit 1 ;; esac
"$root/docs/demo-optimize.sh" "$out/first-look.gif"
mv "$out/first-look.gif" "$root/docs/first-look.gif"
rmdir "$out"
