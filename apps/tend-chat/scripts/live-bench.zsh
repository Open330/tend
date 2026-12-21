#!/bin/zsh
# Live bench: one Tend Chat build against one dashboard build, on a busy
# synthetic fleet (4 hosts x 50 agents, a clock tick every 50 ms, an
# answer every 15 s). Prints fleet fetches per minute and how long each
# answer took to show in the chat. See ../PERFORMANCE.md.
#
#   live-bench.zsh <tend checkout> <Tend Chat binary> <seconds> <out dir> [port]
#
# The checkout must have the ignored `live_bench_serve` test (in
# crates/tend/src/dashboard/devices/tests.rs; append it to an older one).
# The binary is a macOS build of this app with `--bench-live`.
# Exits with the report's status (1: an answer did not show, the app
# stopped on a signal or never loaded, or nothing to measure), or the app's
# when it failed and the report did not.
set -eu
src=${1:A}; app=$2; seconds=$3; out=${4:A}; port=${5:-18790}
# The app runs this much past the window, so an answer at its very end has
# time to show (the report's TAIL_MS).
tail_seconds=5
mkdir -p $out; rm -f $out/token $out/log $out/shown
here=${0:A:h}
# BENCH_MIX=1 and BENCH_PHASE_MS from the environment pass through (see
# live_bench_serve); a checkout without them ignores them.
(cd $src && BENCH_PORT=$port BENCH_SECONDS=$((seconds + 25)) BENCH_EVERY=${BENCH_EVERY:-15} BENCH_DIR=$out \
  cargo test -q --release -p tend --features dashboard --lib live_bench_serve -- --ignored --nocapture \
  > $out/server.txt 2>&1) &
server=$!
# The server goes with the script, however it ends: the whole tree, as
# cargo runs the test binary as a child of its own.
stop() { local child; for child in $(pgrep -P $1); do stop $child; done; kill $1 2>/dev/null || true; }
client=
trap 'stop $server; [ -n "$client" ] && stop $client; exit 130' INT TERM
trap 'stop $server' EXIT
for _ in {1..6000}; do
  [ -s $out/token ] && break
  kill -0 $server 2>/dev/null || { echo "the server stopped: $out/server.txt"; exit 1; }
  sleep 0.1
done
[ -s $out/token ] || { echo "the server did not start: $out/server.txt"; exit 1; }
sleep 1
# In the background, so a signal reaches the traps at once.
"$app" --bench-live http://127.0.0.1:$port "$(cat $out/token)" $((seconds + tail_seconds)) $out/shown > $out/app.txt 2>&1 &
client=$!
app_status=0
wait $client || app_status=$?
client=
# The server's log is written line by line: nothing is lost stopping it now.
stop $server
wait $server 2>/dev/null || true
trap - EXIT
report_status=0
python3 $here/live-bench-report.py $out || report_status=$?
(( app_status == 0 )) || echo "the app exited with $app_status: $out/app.txt" >&2
(( report_status != 0 )) && exit $report_status
exit $app_status
