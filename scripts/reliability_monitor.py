"""Check existing readiness evidence without refreshing it or contacting Tend."""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import stat


MAX_BYTES = 1024 * 1024
REQUIRED = {"cli", "daemon", "fleet", "dashboard", "notifier", "traffic"}
STATES = ("problem", "unknown", "ok")


def _read(snapshot):
    # A substituted pipe must not make this independent check wait for a writer.
    def open_file(path, flags):
        return os.open(path, flags | getattr(os, "O_NONBLOCK", 0))

    with open(snapshot, "rb", opener=open_file) as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError
        raw = stream.read(MAX_BYTES + 1)
    if len(raw) > MAX_BYTES:
        raise ValueError
    return json.loads(raw.decode("utf-8"))


def _validate(report):
    if type(report["schema"]) is not int or report["schema"] != 1:
        raise ValueError
    checks = report["checks"]
    if not isinstance(checks, dict) or not REQUIRED.issubset(checks):
        raise ValueError
    states = set()
    for check in checks.values():
        if check["status"] not in STATES or not isinstance(check["detail"], str):
            raise ValueError
        states.add(check["status"])
    if report["status"] != next(s for s in STATES if s in states):
        raise ValueError
    stamp = report["checked_at"]
    if stamp.endswith("Z"):  # Python 3.10 requires the numeric offset.
        stamp = stamp[:-1] + "+00:00"
    checked = datetime.fromisoformat(stamp)
    if checked.tzinfo is None:
        raise ValueError
    return checked


def _host_aliases(fleet):
    # A reported "missing" host was checked. Its presence here says nothing
    # about whether that host is online or has any decisions waiting.
    if "hosts" not in fleet and fleet["status"] == "unknown":
        return set()
    hosts = fleet["hosts"]
    if not isinstance(hosts, list) or (not hosts and fleet["status"] == "ok"):
        raise ValueError
    aliases = set()
    for row in hosts:
        if not all(isinstance(row[k], str) and row[k] for k in ("alias", "state", "coverage")):
            raise ValueError
        aliases.add(row["alias"])
    return aliases


def monitor(snapshot: Path, max_age: int, expected_hosts: list[str], *, now=None):
    """Judge freshness and scope of the saved scan, independently of live health."""
    try:
        report = _read(snapshot)
        checked = _validate(report)
        seconds = ((now or datetime.now(timezone.utc)) - checked).total_seconds()
        if seconds < 0:
            return {"status": "problem", "detail": "Saved scan is dated in the future"}
        evidence = {"age_seconds": int(seconds), "max_age_seconds": max_age}
        if seconds > max_age:
            return {"status": "problem", "detail": "Saved scan is stale", **evidence}
        aliases = _host_aliases(report["checks"]["fleet"])
    except FileNotFoundError:
        return {"status": "problem", "detail": "No saved readiness scan"}
    except OSError:
        return {"status": "unknown", "detail": "Cannot read saved readiness scan"}
    except (ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError):
        return {"status": "unknown", "detail": "Invalid or incomplete readiness scan"}

    unrecorded = len(set(expected_hosts) - aliases)
    if unrecorded:
        return {"status": "unknown", "detail": "Fresh scan omits expected host records",
                "unrecorded_hosts": unrecorded, **evidence}
    return {"status": "ok", "detail": "Recent readiness scan recorded", **evidence}
