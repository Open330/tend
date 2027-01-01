#!/usr/bin/env python3
"""Run the Tend readiness watcher in the foreground without systemd (POSIX)."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import stat
import sys

from reliability_monitor import monitor


STATE = Path.home() / ".local/state/tend-readiness"
SNAPSHOT = STATE / "watch.json"
LOCK = STATE / "watch.lock"
CHECKER = Path(__file__).resolve().with_name("check-tend-readiness.py")


def running():
    """A file left behind after exit is harmless. Only a held lock counts."""
    try:
        fd = os.open(LOCK, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return False
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError
        try:
            fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--expect-host", action="append", default=[], metavar="ALIAS")
    parser.add_argument("--status", action="store_true",
                        help="check watcher lock and 15-minute freshness without probing Tend")
    args = parser.parse_args()
    try:
        if args.status:
            report = monitor(SNAPSHOT, 900, args.expect_host)
            report["running"] = running()
            if not report["running"]:
                report.update(status="problem", detail="No fallback watcher holds the lock")
            print(json.dumps(report))
            return {"ok": 0, "problem": 1, "unknown": 3}[report["status"]]

        STATE.mkdir(parents=True, mode=0o700, exist_ok=True)
        fd = os.open(LOCK, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("Readiness watcher already locked", file=sys.stderr)
            return 1
        # Keep the lock across exec. Signals go directly to the watcher.
        os.set_inheritable(fd, True)
        command = [sys.executable, "-I", str(CHECKER), "--json", "--watch", "300",
                   "--save", str(SNAPSHOT)]
        command.extend(f"--expect-host={host}" for host in args.expect_host)
        os.execv(sys.executable, command)
    except OSError:
        print("Cannot access readiness watch state or start checker", file=sys.stderr)
        return 3


if __name__ == "__main__":
    sys.exit(main())
