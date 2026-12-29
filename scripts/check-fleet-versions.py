#!/usr/bin/env python3
"""Compare PATH binaries and live daemon versions with the published release.

Run on the hub with gh and ssh available. Extra arguments are OpenSSH aliases
for hosts registered on another hub. No host is updated or restarted.
"""
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
import argparse
import tempfile
import concurrent.futures
import json
import re
import shlex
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


# Run only on explicitly selected Unix hosts. Never copy the database, keys,
# paths or request bodies into the controller's report.
PROBE = """
import hashlib, json, os, pathlib, shutil, sqlite3, sys, time
out = {}
if 'hash' in sys.argv:
    for name in ('tend', 'tendd'):
        digest = hashlib.sha256()
        with open(shutil.which(name), 'rb') as binary:
            for block in iter(lambda: binary.read(1048576), b''):
                digest.update(block)
        out[name] = digest.hexdigest()
if 'hub' in sys.argv:
    home = pathlib.Path.home()
    root = home / ('Library/Application Support' if sys.platform == 'darwin' else '.local/share')
    path = pathlib.Path(os.environ.get('XDG_DATA_HOME') or root) / 'tend/dashboard-devices/devices.sqlite3'
    db = sqlite3.connect(path.resolve().as_uri()+'?mode=ro', uri=True, timeout=2)
    watching = finished = retryable = overdue = 0
    now = int(time.time())
    for row, in db.execute("select record from device_followups where json_extract(record,'$.state')='unknown'"):
        item = json.loads(row)
        outcome = item.get('outcome', {})
        age = now - item['updated_at']
        active = not outcome.get('final_read') if outcome.get('tracked') else age < 86400
        if active:
            watching += 1
            overdue += int((item.get('next_check_at') or item['updated_at']) < now - 900)
        else:
            finished += 1
        retryable += int(item.get('text') is not None and age < 600 and now < item['expires_at'])
    db.close()
    out.update(watching=watching, finished=finished, retryable=retryable, overdue=overdue)
print(json.dumps(out))
"""


def ssh_prefix(host):
    return [] if host is None else [
        "ssh", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
        "-o", "ConnectTimeout=8", "--", host,
    ]


def inspect_installation(host, hashes, hub):
    prefix = ssh_prefix(host)
    command = ["python3", "-c", PROBE]
    if hashes is not None:
        command.append("hash")
    if hub:
        command.append("hub")
    data = json.loads(run(*prefix, shlex.join(command)) if prefix else run(*command))
    details = []
    ok = True
    if hashes is not None:
        ok = all(data[key] == hashes[key] for key in ("tend", "tendd"))
        details.append("build=matched" if ok else "build=changed")
    review = False
    if hub:
        ok = ok and not data["overdue"]
        review = bool(data["watching"] or data["retryable"])
        details.extend(f"unknown_{k}={data[k]}" for k in ("watching", "finished", "retryable", "overdue"))
    return ok, review, " ".join(details)


def check(host, expected, audit=False, hashes=None, hub=False):
    prefix = ssh_prefix(host)
    live = None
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
    if audit and isinstance(live, dict) and live.get("running") is True:
        complete, attention, details = audit_host(prefix)
        summary += "  " + details
        ok = ok and complete
    if hashes is not None or hub:
        try:
            verified, review, extra = inspect_installation(host, hashes, hub)
            ok = ok and verified
            attention |= review
            summary += "  " + extra
        except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError):
            ok = False
            summary += "  probe=unverified"
    label = "CHECK" if not ok else ("REVIEW" if attention else "OK")
    return ok, f"{host or 'local'}  {label}  {summary}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("extra", nargs="*", help="additional OpenSSH aliases")
    parser.add_argument("--audit", action="store_true",
                        help="also preview stale holds, orphans, idle workers and IPC traffic")
    parser.add_argument("--save", type=Path, help="atomically replace this summary after the scan")
    parser.add_argument("--hub", help="Unix host for follow-up counts (local or SSH alias)")
    parser.add_argument("--hashes", type=Path, help="JSON map of Unix hosts to expected tend and tendd SHA-256")
    args = parser.parse_args()
    hashes = json.loads(args.hashes.read_text()) if args.hashes else {}
    try:
        tag = run("gh", "release", "view", "-R", "Open330/tend", "--json",
                  "tagName", "--jq", ".tagName")
        if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
            raise ValueError("unexpected stable release tag")
    except (ValueError, OSError, subprocess.SubprocessError):
        # The host audit still works during a release service outage.
        tag = None
    inventory_ok = False
    aliases = set(args.extra) | (set(hashes) - {"local"})
    if args.hub and args.hub != "local":
        aliases.add(args.hub)
    try:
        inventory = json.loads(run("tend", "fleet", "host", "list", "--json"))
        if isinstance(inventory, list):
            inventory_ok = any(h.get("local") is True for h in inventory)
            for host in inventory:
                # Switched off by its owner: only named explicitly.
                if host.get("local") is False and host.get("state") == "disabled":
                    continue
                if host.get("local") is False and isinstance(host.get("ssh_target"), str):
                    aliases.add(host["ssh_target"])
                elif host.get("local") is not True:
                    inventory_ok = False
    except (ValueError, AttributeError, OSError, subprocess.SubprocessError):
        inventory_ok = False
    if any(not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.@-]*", h) for h in aliases):
        raise ValueError("expected OpenSSH aliases")
    expected = tag[1:] if tag else None
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        checks = list(pool.map(lambda host: check(
            host, expected, args.audit, hashes.get(host or "local"), (host or "local") == args.hub
        ), [None, *sorted(aliases)]))
    lines = [f"Published release {tag or 'unverified'}"]
    if not inventory_ok:
        lines.append("Fleet inventory  CHECK  unverified")
    lines.extend(summary for _, summary in checks)
    print(*lines, sep="\n")
    if args.save:
        stamp = datetime.now(timezone.utc).isoformat(timespec="seconds")
        tmp = tempfile.NamedTemporaryFile(mode="w", dir=args.save.parent, delete=False)
        try:
            with tmp:
                print(stamp, *lines, sep="\n", file=tmp)
            Path(tmp.name).replace(args.save)
        finally:
            Path(tmp.name).unlink(missing_ok=True)
    return 0 if inventory_ok and all(ok for ok, _ in checks) else 1


if __name__ == "__main__":
    sys.exit(main())
