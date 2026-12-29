#!/usr/bin/env python3
"""Compare PATH binaries and live daemon versions with the published release.

Run on the hub with gh and ssh available. Extra arguments are OpenSSH aliases
for hosts registered on another hub. No host is updated or restarted.
"""
from collections import Counter
import argparse
import concurrent.futures
import json
import re
import subprocess
import sys


def run(*args):
    result = subprocess.run(args, text=True, stdin=subprocess.DEVNULL,
                            capture_output=True, timeout=25, check=True)
    return result.stdout.strip()


def audit_host(prefix):
    """Read only summaries. Never print messages, paths, revisions or session IDs."""
    metrics = []
    complete = True
    attention = False

    def read(*args):
        return json.loads(run(*prefix, "tend", *args, "--json"))

    def holds():
        nonlocal attention
        report = read("msg", "hold", "--older-than", "1m")
        ready = [h for h in report["holds"] if h["liveness"]["state"] == "gone"
                 and h["release"] in ("retire", "expire") and not h["blocked"]
                 and not h["open_follow_on"] and not h["wake_in_flight"]]
        sessions = Counter(h["recipient_session"] for h in report["holds"]
                           if h.get("recipient_session"))
        repeated = sum(1 for count in sessions.values() if count > 1)
        attention |= bool(report["gone"] or report["unknown"] or repeated)
        return (f"multi_hold_sessions={repeated} holds={report['total']} gone={report['gone']} "
                f"unknown={report['unknown']} reviewable={len(ready)}")

    def orphans():
        nonlocal attention
        plan = read("msg", "close-orphans")
        attention |= bool(plan["requests"] or plan["more"])
        return f"orphaned={len(plan['requests']) + plan['more']}"

    def workers():
        nonlocal attention
        plan = read("workers", "prune")["selection"]
        attention |= bool(plan["eligible"])
        return f"idle_eligible={plan['eligible']} primary={plan['primary']}"

    def traffic():
        nonlocal complete
        health = read("health")
        counts = health["current"]["counts"]
        if counts is None:
            complete = False
            return "traffic=missing" if health["ledger"]["recording"] else "traffic=disabled"
        q = counts["queue"]["conditional"]
        return (f"queue_reads={counts['queue_reads']} "
                f"unchanged={q['hits']}/{q['samples']} failures={counts['failed']}")

    for metric in (holds, orphans, workers, traffic):
        try:
            metrics.append(metric())
        except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as exc:
            disabled = "agent collaboration is disabled" in (getattr(exc, "stderr", "") or "")
            metrics.append(metric.__name__ + ("=disabled" if disabled else "=unverified"))
            complete = False
    return complete, attention, " ".join(metrics)


def check(host, expected, audit=False):
    prefix = [] if host is None else [
        "ssh", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
        "-o", "ConnectTimeout=8", "--", host,
    ]
    try:
        cli = run(*prefix, "tend", "--version").split()
        daemon = run(*prefix, "tendd", "--version").split()
        live = json.loads(run(*prefix, "tend", "daemon", "status", "--json"))
        if not isinstance(live, dict) or live.get("running") is not True:
            raise ValueError("daemon unavailable")
        version = live.get("version")
        ok = (cli == ["tend", expected] and daemon == ["tendd", expected]
              and version == expected)
        summary = f"{' '.join(cli)}, {' '.join(daemon)}, running {version}"
    except (ValueError, OSError, subprocess.SubprocessError) as exc:
        ok, summary = False, f"unverified ({exc})"
    attention = False
    if audit and ok:
        complete, attention, details = audit_host(prefix)
        summary += "  " + details
        ok = complete
    label = "CHECK" if not ok else ("REVIEW" if attention else "OK")
    return ok, f"{host or 'local'}  {label}  {summary}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("extra", nargs="*", help="additional OpenSSH aliases")
    parser.add_argument("--audit", action="store_true",
                        help="also preview stale holds, orphans, idle workers and IPC traffic")
    args = parser.parse_args()
    tag = run("gh", "release", "view", "-R", "Open330/tend", "--json",
              "tagName", "--jq", ".tagName")
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError("unexpected stable release tag")
    inventory = json.loads(run("tend", "fleet", "host", "list", "--json"))
    if not isinstance(inventory, list) or not any(h.get("local") for h in inventory):
        raise ValueError("incomplete Fleet inventory")
    aliases = {h["ssh_target"] for h in inventory if not h["local"]}
    aliases.update(args.extra)
    if any(not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.@-]*", h) for h in aliases):
        raise ValueError("expected OpenSSH aliases")
    print(f"Published release {tag}")
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        checks = list(pool.map(lambda host: check(host, tag[1:], args.audit), [None, *sorted(aliases)]))
    for _, summary in checks:
        print(summary)
    return 0 if all(ok for ok, _ in checks) else 1


if __name__ == "__main__":
    sys.exit(main())
