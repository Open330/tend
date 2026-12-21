"""Reads a live-bench folder (log, shown) and prints the request rate and display delays.

    live-bench-report.py <out dir>

`log` (the server): `<ms> req <method> <path>` and `<ms> answer <n>`.
`shown` (the app): `<ms> shown <key>`; newer apps add `<ms> dup <key>`
(a line shown twice), and `<ms> start`, `loaded`,
`link = ...`, `problem = ...` and a last `<ms> stop <why>` (LiveBench.swift).

The app runs TAIL_MS past the measured window (live-bench.zsh), so an answer
from inside the window has that long to show. In the new format answers are:
  - before the app's first fleet fetch: not timed (it times the connect);
  - in the window (up to TAIL_MS before the stop): timed, or missing;
  - in the TAIL_MS grace before the stop: listed apart, never timed;
  - after the stop: the server outlives the app; never judged.
Older folders (`shown` lines only) read as the first version of this report:
every shown answer is timed, and one not shown is missing when it came more
than TAIL_MS before the last fleet fetch. The last fetch is not taken for
when the app stopped: later answers are only listed.

Keys are the answer numbers, or with BENCH_MIX `q<n>` (questions),
`b<n>` (the answer that covered n) and `s<ms>` (the same words, keyed by
the turn's response time). The log's `<ms> cover <n> b<n>` names a cover:
it is only a test of the journal when no fleet fetch came between the two
answers. The app's `<ms> order <key> ...` lists the keys in chat order.

Exit status: 1 when an answer in the window never showed, showed twice,
showed before it was sent, stands in the chat out of the order it was
sent, a cover had a fetch between its answers, or (new format) a line
showed that the server never sent;
the app stopped
on its own terms (`stop signal`, `stop not-loaded`) or left no stop line
in the new format (killed or crashed), or there is no valid sample (fewer
than two fleet fetches, no time between them, no answer timed); else 0.
The numbers print either way.
"""
import math
import os
import statistics
import sys

# How long past the window the app runs, so an answer at its very end can show.
TAIL_MS = 5000


def parse_log(lines):
    requests, answers, covers = [], {}, []
    for line in lines:
        parts = line.split()
        if len(parts) >= 4 and parts[1] == "req":
            requests.append((int(parts[0]), parts[3]))
        elif len(parts) == 3 and parts[1] == "answer":
            answers[parts[2]] = int(parts[0])
        elif len(parts) == 4 and parts[1] == "cover":
            covers.append((parts[2], parts[3]))
    return requests, answers, covers


def parse_shown(lines):
    """Returns (shown {n: ms}, events [(ms, kind, rest)])."""
    shown, events = {}, []
    for line in lines:
        parts = line.split()
        if len(parts) < 2 or not parts[0].isdigit():
            continue  # a line cut off by a kill
        ms, kind = int(parts[0]), parts[1]
        if kind == "shown" and len(parts) == 3:
            shown.setdefault(parts[2], ms)
        elif kind == "dup" and len(parts) == 3:
            events.append((ms, kind, parts[2]))
        elif kind != "shown":
            rest = " ".join(parts[2:])
            events.append((ms, kind, rest[2:] if rest.startswith("= ") else rest))
    return shown, events


def nearest_rank(sorted_values, q):
    return sorted_values[math.ceil(q * len(sorted_values)) - 1]  # as ChatPerformanceBench


def by_number(keys):
    return sorted(keys, key=lambda k: (not k.isdigit(), int(k) if k.isdigit() else k))


def report(name, log_lines, shown_lines):
    """Returns (printed lines, failures)."""
    requests, answers, covers = parse_log(log_lines)
    shown, events = parse_shown(shown_lines)
    out, failures = [], []
    stop = next(((ms, rest) for ms, kind, rest in reversed(events) if kind == "stop"), None)
    if stop is not None and stop[1] != "done":
        failures.append(f"the app stopped: {stop[1]} (see app.txt)")
    fleet = [t for t, path in requests if path == "/api/device/fleet"]
    streams = sum(1 for _, path in requests if path == "/api/device/events")
    others = len(requests) - len(fleet) - streams
    if len(fleet) < 2:
        failures.append(f"{len(fleet)} fleet fetch(es): too few to measure (see app.txt)")
        return [f"{name}: " + "; ".join(failures)], failures
    minutes = (fleet[-1] - fleet[0]) / 60000
    if minutes <= 0:
        failures.append(f"{len(fleet)} fleet fetches in no time: too short to measure")
        return [f"{name}: " + "; ".join(failures)], failures
    gaps = sorted((b - a) / 1000 for a, b in zip(fleet, fleet[1:]))
    # N fetches span N-1 gaps: the rate counts the gaps (the first version,
    # 56dba08d, divided N by the span; see PERFORMANCE.md).
    out.append(f"{name}: {len(fleet)} fleet fetches in {minutes:.1f} min = {len(gaps) / minutes:.1f}/min, "
               f"gap median {statistics.median(gaps):.2f} s / p95 {nearest_rank(gaps, 0.95):.2f} s / "
               f"max {gaps[-1]:.2f} s, {streams} event stream(s), {others} other request(s)")
    new = bool(events)
    if new and stop is None:
        # A new app always ends with a stop line: without one it was killed
        # or crashed, whatever it showed before.
        failures.append("no stop line: the app was killed or crashed (see app.txt)")
    # The old format has no stop: the last fetch bounds what is judged, but
    # it is not taken for when the app stopped.
    end = stop[0] if stop is not None else fleet[-1]
    since = fleet[0] if new else 0
    window_end = end - TAIL_MS
    early = by_number(k for k, t in answers.items() if t < since)
    judged = {k: t for k, t in answers.items() if since <= t < window_end}
    missing = by_number(k for k in judged if k not in shown)
    if new:
        # Only answers from the window are timed; one that came in the grace
        # is listed apart, shown or not.
        timed = {k: t for k, t in judged.items() if k in shown}
        grace = {k: t for k, t in answers.items() if window_end <= t < end}
        grace_shown = by_number(k for k in grace if k in shown)
        grace_pending = by_number(k for k in grace if k not in shown)
        after = by_number(k for k, t in answers.items() if t >= end)
    else:
        # As the first report: every shown answer is timed.
        timed = {k: t for k, t in answers.items() if k in shown}
        unjudged = by_number(k for k, t in answers.items() if t >= window_end and k not in shown)
    delays = sorted((shown[k] - t) / 1000 for k, t in timed.items())
    if delays:
        out.append(f"  {len(delays)} of {len(timed) + len(missing)} answers shown: "
                   f"median {statistics.median(delays):.2f} s, p95 {nearest_rank(delays, 0.95):.2f} s, "
                   f"worst {delays[-1]:.2f} s; missing {missing or 'none'}")
    else:
        out.append(f"  0 of {len(missing)} answers shown; missing {missing or 'none'}")
        failures.append("no answer to time")
    if missing:
        failures.append(f"answers never shown: {missing}")
    dups = by_number({rest for _, kind, rest in events if kind == "dup"})
    if dups:
        out.append(f"  shown twice: {dups}")
        failures.append(f"answers shown twice: {dups}")
    notes = []
    if early:
        notes.append(f"{len(early)} before the first fetch {early}")
    if new:
        if grace_shown:
            shown_in = ", ".join(f"{k} in {(shown[k] - grace[k]) / 1000:.2f} s" for k in grace_shown)
            notes.append(f"{len(grace_shown)} came in the {TAIL_MS // 1000} s grace and showed ({shown_in})")
        if grace_pending:
            notes.append(f"{len(grace_pending)} came in the {TAIL_MS // 1000} s grace, not shown yet {grace_pending}")
        if after:
            notes.append(f"{len(after)} after the app stopped {after}")
    elif unjudged:
        notes.append(f"{len(unjudged)} within {TAIL_MS // 1000} s of the last fetch or later, not shown "
                     f"(old log: when the app stopped is not known) {unjudged}")
    if notes:
        out.append("  not timed: " + "; ".join(notes))
    out.append(f"  server answers: {len(answers)}")
    unknown = by_number(k for k in shown if k not in answers)
    if unknown:
        out.append(f"  shown but not in the server log: {unknown}")
        if new:
            failures.append(f"shown but never sent: {unknown}")
    early_shown = by_number(k for k, t in answers.items() if k in shown and shown[k] < t)
    if early_shown:
        failures.append(f"shown before it was sent: {early_shown}")
    order = next((rest.split() for _, kind, rest in reversed(events) if kind == "order"), None)
    if order is not None:
        # The final chat holds every sent line it showed exactly once.
        listed = [k for k in order if k in answers]
        counts = {k: listed.count(k) for k in set(listed)}
        twice = by_number(k for k, n in counts.items() if n > 1)
        gone = by_number(k for k in shown if k in answers and k not in counts)
        if twice:
            failures.append(f"in the final chat more than once: {twice}")
        if gone:
            failures.append(f"shown but not in the final chat: {gone}")
        firsts = list(dict.fromkeys(listed))
        expected = sorted(firsts, key=lambda k: answers[k])
        if firsts != expected:
            out.append(f"  chat order {firsts} != sent order {expected}")
            failures.append("out of order in the chat")
    for covered, cover in covers:
        if covered not in answers or cover not in answers:
            continue
        between = [t for t in fleet if answers[covered] - 200 <= t <= answers[cover]]
        if between:
            failures.append(f"cover {covered}/{cover} not a journal test: a fetch came between")
    if covers:
        out.append(f"  covers: {len(covers)} ({', '.join(c for c, _ in covers)} covered)")
    problems = [rest for _, kind, rest in events if kind == "problem" and rest != "none"]
    if problems:
        out.append(f"  problems shown: {len(problems)} ({problems[-1]})")
    links = [rest for _, kind, rest in events if kind == "link"]
    if links:
        drops = sum(1 for rest in links if rest.startswith("down"))
        out.append(f"  live signal: {len(links)} change(s), {drops} drop(s), last {links[-1]}")
    return out, failures


def main(argv):
    if len(argv) != 2:
        sys.exit(f"usage: {os.path.basename(argv[0])} <out dir>")
    folder = argv[1]
    name = os.path.basename(os.path.normpath(folder))
    with open(os.path.join(folder, "log")) as log:
        log_lines = log.readlines()
    try:
        with open(os.path.join(folder, "shown")) as shown:
            shown_lines = shown.readlines()
    except FileNotFoundError:
        shown_lines = []
        print(f"{name}: no shown file (see app.txt)", file=sys.stderr)
    lines, failures = report(name, log_lines, shown_lines)
    print("\n".join(lines))
    if failures:
        print(f"{name}: FAILED: " + "; ".join(failures), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
