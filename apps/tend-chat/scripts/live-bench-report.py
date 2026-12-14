"""Reads a live-bench folder (log, shown) and prints the request rate and display delays."""
import math
import os
import statistics
import sys

out = sys.argv[1]
requests, answers, shown = [], {}, {}
for line in open(os.path.join(out, "log")):
    parts = line.split()
    if parts[1] == "req":
        requests.append((int(parts[0]), parts[3]))
    elif parts[1] == "answer":
        answers[parts[2]] = int(parts[0])
for line in open(os.path.join(out, "shown")):
    parts = line.split()
    if len(parts) == 3:
        shown[parts[2]] = int(parts[0])
fleet = [t for t, path in requests if path == "/api/device/fleet"]
streams = sum(1 for _, path in requests if path == "/api/device/events")
if len(fleet) < 2:
    sys.exit(f"{os.path.basename(out)}: {len(fleet)} fleet fetch(es): too few to measure (see app.txt)")
minutes = (fleet[-1] - fleet[0]) / 60000
if minutes <= 0:
    sys.exit(f"{os.path.basename(out)}: {len(fleet)} fleet fetches in no time: too short to measure")
gaps = [(b - a) / 1000 for a, b in zip(fleet, fleet[1:])]
# N fetches span N-1 gaps: the rate counts the gaps.
print(f"{os.path.basename(out)}: {len(fleet)} fleet fetches in {minutes:.1f} min = {len(gaps) / minutes:.1f}/min, "
      f"median gap {statistics.median(gaps):.2f} s, {streams} event stream(s)")
delays = sorted((shown[k] - answers[k]) / 1000 for k in answers if k in shown)
# An answer in the last seconds may land after the app stopped.
missing = [k for k in answers if k not in shown and answers[k] < fleet[-1] - 5000]
if delays:
    p95 = delays[math.ceil(0.95 * len(delays)) - 1]  # nearest rank, as ChatPerformanceBench
    print(f"  {len(delays)} of {len(answers)} answers shown: median {statistics.median(delays):.2f} s, "
          f"p95 {p95:.2f} s, worst {max(delays):.2f} s; missing {missing or 'none'}")
else:
    print(f"  0 of {len(answers)} answers shown; missing {missing or 'none'}")
