#!/usr/bin/env python3
"""Collect local Tend reliability evidence without changing any state.

A passing scan describes the evidence available here. It cannot certify a
deployment, confirm a notification reached a person or approve a review.
"""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import subprocess
import sys

from reliability_build import build
from reliability_monitor import monitor
from reliability_queue import critical_recoveries, queue_checks
from reliability_traffic import traffic


CODES = {"ok": 0, "problem": 1, "unknown": 3}
READINESS = Path(__file__).resolve().with_name("check-tend-readiness.py")
LIVE = {
    "cli": ("CLI identified", "check tend --version and PATH"),
    "daemon": ("daemon running", "check tend daemon status and the CLI version"),
    "fleet": ("Fleet covered", "inspect tend fleet status --coverage"),
    "dashboard": ("health endpoint verified", "check dashboard settings and local health endpoint"),
    "notifier": ("desktop backend detected, delivery untested", "check notifier settings and desktop session"),
}
ORDER = ("problem", "unknown", "ok")


def read(command, timeout, *, readiness=False):
    """A failed command provides no evidence. Never forward output or errors."""
    try:
        proc = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, timeout=timeout)
        if proc.returncode not in (CODES.values() if readiness else (0,)):
            return {}
        data = json.loads(proc.stdout)
        if not isinstance(data, dict):
            return {}
        if readiness and (data.get("schema") != 1 or CODES.get(data.get("status")) != proc.returncode):
            return {}
        return data
    except (OSError, ValueError, TypeError, OverflowError, RecursionError, subprocess.TimeoutExpired):
        return {}


def unknown():
    return {"status": "unknown", "detail": "evidence unavailable"}


def live_check(name, row, hosts):
    """Only copy known labels and counts. Readiness details can name hosts."""
    status = row.get("status") if isinstance(row, dict) else None
    if status not in ORDER:
        status = "unknown"
    passed, follow_up = LIVE[name]
    result = {"status": status, "detail": passed if status == "ok" else follow_up}
    if name == "fleet" and isinstance(row, dict) and isinstance(row.get("hosts"), list):
        rows = [r for r in row["hosts"] if isinstance(r, dict)]
        seen = {r["alias"] for r in rows if isinstance(r.get("alias"), str)}
        missing = sum(r.get("state") == "missing" for r in rows) + len(set(hosts) - seen)
        partial = sum(r.get("coverage") == "partial" for r in rows)
        result.update(missing=missing, partial=partial)
        if missing or partial:
            result.update(status="problem", detail=f"{missing} missing, {partial} partial. {follow_up}")
    elif name in ("notifier", "dashboard") and isinstance(row, dict) and row.get("enabled") is False:
        result.update(status="problem", detail="off in config. " + follow_up)
    return result


def evaluate(check, *args):
    """Keep one invalid input from hiding independent findings."""
    try:
        return check(*args)
    except (OSError, ValueError, TypeError, LookupError, AttributeError, OverflowError, RecursionError):
        return {}


def scan(args):
    hosts = list(dict.fromkeys(args.expect_host))
    # Read the scheduled result first. A successful live probe must never
    # stand in for evidence that the scheduled job has continued to run.
    scheduled = evaluate(monitor, args.snapshot, args.max_age, hosts)
    cmd = [sys.executable, str(READINESS), "--json", "--timeout", str(args.timeout)]
    cmd.extend(f"--expect-host={host}" for host in hosts)
    # The helper checks several commands and desktop services in sequence.
    live = read(cmd, 12 * args.timeout + 5, readiness=True).get("checks")
    checks = {name: live_check(name, live.get(name) if isinstance(live, dict) else None, hosts)
              for name in LIVE}
    checks["monitor"] = scheduled

    def tend(*words):
        return read(["tend", *words, "--json"], args.timeout)

    aging = tend("review", "aging")
    backlog = tend("review", "backlog", "--older-than", "7d", "--limit", "100", "--plan")
    queue = evaluate(queue_checks, aging, backlog)
    checks["lifecycle"] = queue.get("lifecycle") if aging else None
    checks["recovery"] = queue.get("recovery") if backlog else None
    checks["held"] = evaluate(critical_recoveries, tend("review", "backlog", "--critical"))
    health = tend("health", "--since", "1h", "--compare", "1h")
    checks["traffic"] = evaluate(traffic, health) if health else None
    daemon = tend("daemon", "status")
    checks["build"] = evaluate(build, daemon, args.artifact_manifest)

    for name, check in checks.items():
        if not isinstance(check, dict) or check.get("status") not in ORDER:
            checks[name] = unknown()
    states = {c["status"] for c in checks.values()}
    return {
        "schema": 1,
        "checked_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "status": next(s for s in ORDER if s in states),
        "checks": checks,
    }


def render(report):
    lines = [f"Tend evidence  {report['status'].upper()}  {report['checked_at']}"]
    rows = sorted(report["checks"].items(), key=lambda item: ORDER.index(item[1]["status"]))
    lines.extend(f"  {name:<10} {row['status'].upper():<8} {row['detail']}" for name, row in rows)
    return "\n".join(lines)


def positive(value):
    if not value.isdecimal() or not 1 <= int(value) <= 86400:
        raise argparse.ArgumentTypeError("expected 1 to 86400 seconds")
    return int(value)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="Exit codes: 0 all checks passed, 1 problem, 2 bad arguments, 3 incomplete evidence.")
    parser.add_argument("--json", action="store_true", help="include machine-readable evidence")
    parser.add_argument("--expect-host", action="append", default=[], metavar="ALIAS",
                        help="require a connected Fleet host (repeatable)")
    parser.add_argument("--snapshot", type=Path,
                        default=Path.home() / ".local/state/tend-readiness/latest.json",
                        help="read an independent readiness summary (never overwritten)")
    parser.add_argument("--max-age", type=positive, default=900, metavar="SECONDS",
                        help="oldest acceptable readiness summary (default 900 seconds)")
    parser.add_argument("--artifact-manifest", type=Path, metavar="PATH",
                        help="trusted JSON with expected tend and tendd SHA-256 hashes")
    parser.add_argument("--timeout", type=positive, default=15, metavar="SECONDS",
                        help="limit per command or readiness probe (default 15 seconds)")
    args = parser.parse_args(argv)
    if any(not re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9_.-]{0,61}[A-Za-z0-9])?", host)
           for host in args.expect_host):
        parser.error("invalid Fleet alias")
    report = scan(args)
    print(json.dumps(report, indent=2) if args.json else render(report))
    return CODES[report["status"]]


if __name__ == "__main__":
    sys.exit(main())
