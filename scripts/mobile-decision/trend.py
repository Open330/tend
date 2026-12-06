"""Weekly trend of the iPhone lost-reply timings: the app's clock and the test's.

The hosted gate holds the app's own times (process start to card and to
receipt) under 60 s, and reports the test clock (with XCTest's launch work)
without gating it. One run says little about a slow drift, so every run on
main keeps its report, and this script lines the latest up against the
earlier ones:

    trend.py CURRENT_REPORT PREVIOUS_DIR OUT_DIR [--sha SHA] [--run ID] [--at ISO]

PREVIOUS_DIR holds earlier `report.json` files (any depth). OUT_DIR gets
`report.json` (the current one with its run), `trend.csv` and `trend.md`.
The trend compares the app's own launch time: process start → card on the
first launch plus process start → receipt on the relaunch (`app`, from the
app's `-TendLaunchTimings` marks). The gated total also holds the tap, the
lost replies and XCTest's terminate and reopen, so it is shown, not compared.
A run is slow when the app's launch time is over `RATIO` times the median of
at least `MIN_HISTORY` runs before it and over it by `MIN_SLOWER` seconds.
One slow run is flagged in the table; `STREAK` slow runs in a row fail, so
a real launch regression fails the scheduled run without one noisy runner
doing it. The test clock is shown, never gated: the runner owns it.
"""
import argparse
import csv
import json
import os
from pathlib import Path
import statistics
import sys

RATIO = 1.5
MIN_SLOWER = 5.0
MIN_HISTORY = 3
STREAK = 2
KEEP = 12

COLUMNS = [
    ("at", "Run at"),
    ("sha", "Commit"),
    ("app_launch", "App launch (compared)"),
    ("app_find", "App: start → card"),
    ("app_receipt", "App: relaunch → receipt"),
    ("gated_total", "Gated total"),
    ("test_total", "Test clock total"),
    ("harness_share", "XCTest share"),
    ("drops", "Lost replies"),
]


def row(report):
    harness = report.get("test_clock") or {}
    app = report.get("app") or {}
    test_total = harness.get("total")
    find, receipt = app.get("first_card"), app.get("relaunch_receipt")
    return {
        "at": report.get("run", {}).get("at", ""),
        "sha": report.get("run", {}).get("sha", "")[:9],
        "run": report.get("run", {}).get("id", ""),
        "app_launch": None if find is None or receipt is None else find + receipt,
        "gated_total": report["total"],
        "app_find": find,
        "app_receipt": receipt,
        "test_total": test_total,
        "harness_share": None if test_total is None else test_total - report["total"],
        "drops": report.get("consecutive_drops"),
    }


def load(directory):
    found = {}
    for path in sorted(Path(directory).rglob("report.json")) if directory else []:
        try:
            report = json.loads(path.read_text())
            entry = row(report)
        except (OSError, ValueError, KeyError, TypeError) as error:
            print(f"skipping {path}: {error}", file=sys.stderr)
            continue
        # The same run downloaded twice counts once.
        found[(entry["run"], entry["at"], entry["sha"])] = entry
    return sorted(found.values(), key=lambda entry: entry["at"])


def cell(value):
    if value is None or value == "":
        return "–"
    return f"{value:.2f}" if isinstance(value, float) else str(value)


def slower(current, history):
    """None when fine, else why the app was slower than the runs before it."""
    if not isinstance(current["app_launch"], (int, float)):
        return None
    earlier = [entry["app_launch"] for entry in history[-KEEP:] if isinstance(entry["app_launch"], (int, float))]
    if len(earlier) < MIN_HISTORY:
        return None
    median = statistics.median(earlier)
    total = current["app_launch"]
    if total > median * RATIO and total - median > MIN_SLOWER:
        return (f"app launch {total:.2f}s is over {RATIO}x the median {median:.2f}s "
                f"of the {len(earlier)} runs before it")
    return None


def streak(entries):
    """How many runs in a row, ending with the last, were slow."""
    count = 0
    for index in range(len(entries) - 1, -1, -1):
        if not slower(entries[index], entries[:index]):
            break
        count += 1
    return count


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("current")
    parser.add_argument("previous")
    parser.add_argument("out")
    parser.add_argument("--sha", default=os.environ.get("GITHUB_SHA", ""))
    parser.add_argument("--run", default=os.environ.get("GITHUB_RUN_ID", ""))
    parser.add_argument("--at", default="")
    args = parser.parse_args(argv)

    report = json.loads(Path(args.current).read_text())
    report["run"] = {"sha": args.sha, "id": args.run, "at": args.at}
    current = row(report)
    # Earlier runs beyond the table still give its first rows a median.
    history = [entry for entry in load(args.previous) if entry["run"] != current["run"]][-2 * KEEP:]
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    (out / "report.json").write_text(json.dumps(report) + "\n")
    everything = history + [current]
    entries = everything[-(KEEP + 1):]
    flags = {id(entry): slower(entry, everything[:index]) for index, entry in enumerate(everything)}
    with open(out / "trend.csv", "w", newline="") as file:
        writer = csv.writer(file)
        writer.writerow([key for key, _ in COLUMNS])
        for entry in entries:
            writer.writerow(["" if entry[key] is None else entry[key] for key, _ in COLUMNS])
    run = streak(everything)
    problem = flags[id(current)]
    lines = [
        "### iPhone launch trend: app clock vs test clock (s)",
        "",
        "The gate holds the app's own times; the test clock (XCTest's launch work included) is shown, not gated.",
        "",
        "| " + " | ".join(label for _, label in COLUMNS) + " | |",
        "|" + "---|" * (len(COLUMNS) + 1),
    ]
    for entry in entries:
        mark = "slow" if flags[id(entry)] else ""
        lines.append("| " + " | ".join(cell(entry[key]) for key, _ in COLUMNS) + f" | {mark} |")
    lines.append("")
    failed = run >= STREAK
    if failed:
        lines.append(f"**Regression:** {problem}; {run} slow runs in a row.")
    elif problem:
        lines.append(f"**Slow run:** {problem}. It fails if the next run is slow too.")
    elif len(history) < MIN_HISTORY:
        lines.append(f"{len(history)} earlier runs; the regression check needs {MIN_HISTORY}.")
    else:
        lines.append("No launch regression against the earlier runs.")
    text = "\n".join(lines) + "\n"
    (out / "trend.md").write_text(text)
    print(text)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as file:
            file.write(text)
    if failed:
        print(f"::error::iPhone launch regression: {problem}; {run} slow runs in a row")
        return 1
    if problem:
        print(f"::warning::iPhone launch slow run: {problem}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
