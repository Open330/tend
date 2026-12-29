#!/usr/bin/env python3
"""Compare PATH binaries and live daemon versions with the published release.

Run on the hub with gh and ssh available. Extra arguments are OpenSSH aliases
for hosts registered on another hub. No host is updated or restarted.
"""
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


def check(host, expected):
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
    print(f"{host or 'local'}  {'OK' if ok else 'CHECK'}  {summary}")
    return ok


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("extra", nargs="*", help="additional OpenSSH aliases")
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
        checks = list(pool.map(lambda host: check(host, tag[1:]), [None, *sorted(aliases)]))
    return 0 if all(checks) else 1


if __name__ == "__main__":
    sys.exit(main())
