#!/usr/bin/env python3
"""Check that Tend on this machine is ready to use. Read-only and local.

Reads the installed CLI, the running tendd, its Fleet coverage, the dashboard
and notifier settings and the IPC traffic summary. It never uses SSH, starts or
changes anything, or posts a notification. Fleet state is what tendd already
holds. Config text, paths and command errors are never printed.
"""
import argparse
from datetime import datetime, timezone
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

try:
    import tomllib
except ImportError:  # Python before 3.11, such as the macOS system one
    tomllib = None

EXIT_CODES = """\
exit codes:
  0  every check passed
  1  at least one problem was found
  2  bad arguments, or --save could not write
  3  no problem was found, but some data was unavailable

With --watch the code is that of the last scan, returned on Ctrl-C.
A dashboard or notifier that is switched off counts as a problem.
"""
VERSION = re.compile(r"\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]{1,64})?")
ALIAS = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9_.-]{0,61}[A-Za-z0-9])?")
METRICS = ("non_queue_calls_per_hour", "error_share", "queue_reads_per_hour", "queue_share")
STATES = ("disabled", "connecting", "online", "degraded", "offline", "auth_failed", "version_skew")
NOTIFICATIONS = "org.freedesktop.Notifications"
HEALTH_LIMIT = 4096  # bytes; the real reply is under 100
# JSON can also hold Infinity or nest too deeply, and a traceback must not escape.
MALFORMED = (ValueError, KeyError, TypeError, AttributeError, OverflowError, RecursionError)


class Unavailable(Exception):
    """A command gave no usable answer. The message is safe to print."""

    def __init__(self, message, stderr=""):
        super().__init__(message)
        self.stderr = stderr  # for classification only, never printed


def run(args, timeout):
    """Return stdout. A command that overruns is killed with its children."""
    try:
        process = subprocess.Popen(
            args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            encoding="utf-8", errors="replace", start_new_session=True)
    except FileNotFoundError:
        raise Unavailable(f"{args[0]} is not on PATH") from None
    except OSError:
        raise Unavailable(f"{args[0]} could not be run") from None
    try:
        out, err = process.communicate(timeout=timeout)
    except BaseException as error:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except OSError:
            pass
        process.communicate()
        if isinstance(error, subprocess.TimeoutExpired):
            raise Unavailable(f"{args[0]} did not answer within {timeout:g}s") from None
        raise
    if process.returncode:
        raise Unavailable(f"{args[0]} exited with {process.returncode}", err)
    return out


def tend_json(timeout, *args):
    data = json.loads(run(["tend", *args], timeout))
    if not isinstance(data, dict):
        raise ValueError("expected an object")
    return data


def result(status, detail, **data):
    return {"status": status, "detail": detail, **data}


def version_of(value):
    if not isinstance(value, str) or not VERSION.fullmatch(value):
        raise ValueError("not a version")
    return value


# ---- Checks -----------------------------------------------------------------

def check_cli(timeout, expected):
    try:
        words = run(["tend", "--version"], timeout).split()
    except Unavailable as error:
        return result("problem", str(error))
    if len(words) < 2 or words[0] != "tend":
        raise ValueError("unexpected version output")
    version = version_of(words[1])
    if expected and version != expected:
        return result("problem", f"tend {version}, expected {expected}", version=version)
    return result("ok", f"tend {version}", version=version)


def check_daemon(timeout, expected, cli):
    try:
        data = tend_json(timeout, "daemon", "status", "--json")
    except Unavailable as error:
        if "tendd is not running" in error.stderr:
            return result("problem", "tendd is not running", running=False)
        return result("problem", f"tendd did not report its status: {error}", running=None)
    if data["running"] is not True:
        return result("problem", "tendd is not running", running=False)
    version = version_of(data["version"])
    problems = []
    if cli and version != cli:
        problems.append(f"the CLI is {cli}")
    if expected and version != expected:
        problems.append(f"expected {expected}")
    detail = "; ".join([f"running tendd {version}", *problems])
    return result("problem" if problems else "ok", detail, running=True, version=version)


def check_fleet(timeout, expected):
    data = tend_json(timeout, "fleet", "status", "--coverage", "--json",
                     *(f"--expect-host={alias}" for alias in expected))
    hosts, problems, unknown = [], [], []
    for row in data["hosts"]:
        alias = row["alias"]
        if not ALIAS.fullmatch(alias):
            raise ValueError("invalid alias")
        snapshot = row["snapshot"]
        state = "missing" if row["missing"] or snapshot is None else snapshot["state"]
        if state != "missing" and state not in STATES:
            state = "unknown"
        coverage = row["decisions"]["coverage"]
        if coverage not in ("complete", "partial", "unavailable"):
            coverage = "unknown"
        hosts.append({"alias": alias, "state": state, "coverage": coverage})
        wanted = alias in expected
        if state == "disabled" and not wanted:
            continue  # switched off by its owner
        if state == "missing":
            problems.append(f"{alias} is absent")
        elif state == "unknown" or (state == "connecting" and not wanted):
            unknown.append(f"{alias} is {state}")  # on-demand hosts rest in connecting
        elif state not in ("online", "degraded"):
            problems.append(f"{alias} is {state}")
        elif coverage in ("partial", "unavailable"):
            problems.append(f"{alias} coverage is {coverage}")
        elif coverage == "unknown":
            unknown.append(f"{alias} coverage is unknown")
    seen = {host["alias"] for host in hosts}
    problems.extend(f"{alias} is absent" for alias in expected if alias not in seen)
    status = "problem" if problems else "unknown" if unknown or not hosts else "ok"
    detail = "; ".join(problems + unknown) or (
        f"{len(hosts)} host(s) covered" if hosts else "no hosts reported")
    return result(status, detail, hosts=hosts)


def check_traffic(timeout):
    data = tend_json(timeout, "health", "--json")
    ledger, counts = data["ledger"], data["current"]["counts"]
    if ledger["recording"] is not True:
        return result("unknown", "collaboration is off, so no traffic is recorded")
    if counts is None:
        return result("unknown", "no traffic records are retained for the last 24h")
    calls, failed = int(counts["calls"]), int(counts["failed"])
    verdicts = {row["metric"]: row for row in data["comparisons"] if row["metric"] in METRICS}
    elevated, unavailable = [], []
    for metric in METRICS:
        row = verdicts.get(metric)
        if row and row["verdict"] == "elevated":
            ratio = row["ratio"]
            elevated.append(metric + (f" x{float(ratio):.1f}" if ratio is not None else ""))
        elif not row or row["verdict"] != "not_elevated":
            # Too few calls is a quiet host. Any other reason is missing evidence.
            if not (row and str(row["reason"]).startswith("under 100 ")):
                unavailable.append(metric)
    detail = f"{calls} calls, {failed} failed in 24h"
    # Absolute daily volume also catches steady polling without growth.
    queue = counts.get("queue")
    if queue and data["current"].get("coverage") == "spanned":
        hits = queue["conditional"]["hits"]
        samples = queue["conditional"]["samples"]
        reads = queue["calls"]
        boundary = counts["boundary_calls"]
        if (any(type(n) is not int for n in (hits, samples, reads, boundary))
                or not 0 <= hits <= samples <= reads <= calls or not 0 <= boundary <= calls):
            raise ValueError
        if reads - boundary >= 4800 and samples * 100 < reads * 95:
            unavailable.append("queue outcome coverage below 95%")
        elif hits - boundary >= 4800 and hits * 100 >= samples * 99:
            elevated.append(f"unchanged queue reads {hits}/{samples} measured out of {reads} in 24h (check relay readers)")
    if elevated:
        detail += "; elevated: " + ", ".join(elevated)
    if unavailable:
        detail += "; no usable baseline: " + ", ".join(unavailable)
    status = "problem" if elevated else "unknown" if unavailable else "ok"
    return result(status, detail, calls=calls, failed=failed)


# ---- Settings ---------------------------------------------------------------

def parse_settings(text):
    """The [dashboard] and [notifier] tables. Raises ValueError if unsure."""
    if tomllib:
        document = tomllib.loads(text)
        return {name: document.get(name, {}) for name in ("dashboard", "notifier")}
    # Just enough TOML for scalar keys in two plain tables. Anything that could
    # be misread is refused, so an unusual file is never reported as "off".
    if '"""' in text or "'''" in text or re.search(
            r"(?m)^\s*\[?\s*[\"'](dashboard|notifier)[\"']", text):
        raise ValueError("needs a full TOML parser")
    tables, section = {"dashboard": {}, "notifier": {}}, None
    wanted = ("enabled", "backend", "bind", "auth", "token", "allow_public")
    for line in map(str.strip, text.splitlines()):
        if line.startswith("["):
            header = re.fullmatch(r"\[\s*([\w-]+)\s*\]\s*(?:#.*)?", line)
            section = header[1] if header else ""
        elif section is None and re.match(r"(dashboard|notifier)\s*[.=]", line):
            raise ValueError("needs a full TOML parser")
        elif section in tables:
            key, _, value = line.partition("=")
            key = key.strip().strip("\"'")
            if key not in wanted:
                continue
            scalar = re.fullmatch(
                r"""\s*(?:(true|false)|"([^"\\]*)"|'([^']*)')\s*(?:#.*)?""", value)
            if not scalar:
                raise ValueError("needs a full TOML parser")
            tables[section][key] = (scalar[1] == "true" if scalar[1]
                                    else scalar[2] if scalar[2] is not None else scalar[3])
    return tables


def is_tend_health(body):
    """Whether this is Tend's /api/health reply: {ok, version, protocol}."""
    try:
        data = json.loads(body)
        version_of(data["version"])
        return (data.keys() == {"ok", "version", "protocol"}
                and data["ok"] is True and type(data["protocol"]) is int)
    except MALFORMED:
        return False


def dashboard_answers(host, port, timeout):
    """Who answers there: "tend", "guarded", "other" or "nobody".

    Sends no token and follows no redirect. A 401 or 403 does not say whose it is.
    """
    connection = http.client.HTTPConnection(host, port, timeout=timeout)
    deadline = None
    try:
        connection.connect()
        # The socket timeout restarts with every byte, so also cap the whole reply.
        deadline = threading.Timer(timeout, hang_up, [connection.sock])
        deadline.start()
        connection.request("GET", "/api/health")
        response = connection.getresponse()
        if response.status in (401, 403):
            return "guarded"
        if response.status != 200:
            return "other"
        body = response.read(HEALTH_LIMIT + 1)
        return "tend" if len(body) <= HEALTH_LIMIT and is_tend_health(body) else "other"
    except (OSError, http.client.HTTPException):
        return "nobody"
    finally:
        if deadline:
            deadline.cancel()
        connection.close()


def hang_up(sock):
    try:
        sock.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass  # already closed


def is_local(address):
    """Whether this host owns the address, so a probe never leaves it."""
    if address.is_loopback:
        return True
    family = socket.AF_INET6 if address.version == 6 else socket.AF_INET
    try:
        with socket.socket(family, socket.SOCK_STREAM) as probe:
            probe.bind((str(address), 0))
        return True
    except OSError:
        return False


def check_dashboard(timeout, settings):
    if settings.get("enabled", False) is not True:
        return result("problem", "off in config", enabled=False)
    try:
        host, port = settings.get("bind", "127.0.0.1:7878").rsplit(":", 1)
        address, port = ipaddress.ip_address(host.strip("[]")), int(port)
        if not 0 < port < 65536:
            raise ValueError("port")
    except MALFORMED:
        return result("problem", "on, but its bind address is not valid", enabled=True)
    if address.is_unspecified:
        target = ipaddress.ip_address("::1" if address.version == 6 else "127.0.0.1")
    else:
        target = address
    if not is_local(target):
        return result("problem", "on, but its bind address is not on this host", enabled=True)
    answer = dashboard_answers(str(target), port, timeout)
    if answer == "tend":
        return result("ok", "on and answering", enabled=True)
    if answer == "guarded":
        return result("unknown", "on, but access is restricted, so Tend could not be verified",
                      enabled=True)
    if answer == "other":
        return result("problem", "on, but its configured address did not return Tend's health reply",
                      enabled=True)
    # Flags or tendd's environment can supply these, so they only explain a failure.
    reason = ""
    if settings.get("auth", "token") != "none" and not str(settings.get("token", "")).strip():
        reason = "; no token in config"
    elif not address.is_loopback and settings.get("allow_public") is not True:
        reason = "; allow_public is not set for a public address"
    return result("problem", "on, but not answering at its configured address" + reason,
                  enabled=True)


def check_notifier(timeout, settings):
    if settings.get("enabled", False) is not True:
        return result("problem", "off in config", enabled=False)
    if settings.get("backend", "none") != "libnotify":
        return result("problem", "on, but no backend is set", enabled=True)
    if sys.platform == "darwin":
        try:
            run(["launchctl", "print", f"gui/{os.getuid()}"], timeout)
        except Unavailable:
            return result("problem", "on, but no macOS desktop session was found", enabled=True)
        return result("ok", "on, with a desktop session (macOS permission is not checked)",
                      enabled=True)
    if not sys.platform.startswith("linux"):
        return result("unknown", "on, but this platform is not checked", enabled=True)
    return {**check_desktop_bus(timeout), "enabled": True}


def check_desktop_bus(timeout):
    """Ask the session bus who shows notifications, without starting anyone."""
    if not (os.environ.get("DBUS_SESSION_BUS_ADDRESS") or
            Path(os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}", "bus").exists()):
        return result("problem", "on, but there is no desktop session bus")

    def ask(method, *args):
        return run(["busctl", "--user", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
                    "org.freedesktop.DBus", method, *args], timeout)

    try:
        if ask("NameHasOwner", "s", NOTIFICATIONS).split() == ["b", "true"]:
            return result("ok", "on, with a desktop notification service")
        if f'"{NOTIFICATIONS}"' in ask("ListActivatableNames"):
            return result("ok", "on; the desktop starts its notification service on demand")
    except Unavailable as error:
        if "not on PATH" in str(error):
            return result("unknown", "on, but busctl is needed to check the desktop bus")
        return result("problem", "on, but the desktop session bus did not answer")
    return result("problem", "on, but the desktop has no notification service")


# ---- Report -----------------------------------------------------------------

def guarded(check, *args):
    try:
        return check(*args)
    except Unavailable as error:
        return result("unknown", f"unavailable: {error}")
    except MALFORMED:
        return result("unknown", "unavailable: unexpected output")


def scan(timeout, expected_hosts=(), expected_version=None):
    checks = {"cli": guarded(check_cli, timeout, expected_version)}
    checks["daemon"] = guarded(
        check_daemon, timeout, expected_version, checks["cli"].get("version"))
    if checks["daemon"].get("running", True):
        checks["fleet"] = guarded(check_fleet, timeout, expected_hosts)
        try:
            settings = parse_settings(tend_json(timeout, "config", "show", "--json")["text"])
        except Unavailable as error:
            settings, why = None, f"unavailable: {error}"
        except MALFORMED:
            settings, why = None, "unavailable: the config could not be read safely"
        for name, check in (("dashboard", check_dashboard), ("notifier", check_notifier)):
            checks[name] = (guarded(check, timeout, settings[name]) if settings is not None
                            else result("unknown", why))
    else:
        for name in ("fleet", "dashboard", "notifier"):
            checks[name] = result("unknown", "unavailable: needs a running tendd")
    checks["traffic"] = guarded(check_traffic, timeout)
    statuses = {check["status"] for check in checks.values()}
    return {
        "schema": 1,
        "checked_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "status": next((s for s in ("problem", "unknown") if s in statuses), "ok"),
        "checks": checks,
    }


def render(report):
    lines = [f"Tend readiness  {report['status'].upper()}  {report['checked_at']}"]
    lines.extend(f"  {name:<10} {check['status'].upper():<8} {check['detail']}"
                 for name, check in report["checks"].items())
    return "\n".join(lines)


def save(path, text):
    """Replace path whole, so a reader never sees a partial summary."""
    tmp = tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False, encoding="utf-8")
    try:
        with tmp:
            tmp.write(text + "\n")
        os.replace(tmp.name, path)
    except BaseException:
        os.unlink(tmp.name)
        raise


def matching(pattern, what, prefix=""):
    def parse(value):
        if prefix and value.startswith(prefix):
            value = value[len(prefix):]
        if not pattern.fullmatch(value):
            raise argparse.ArgumentTypeError(f"expected {what}")
        return value
    return parse


def seconds(value):
    try:
        number = float(value)
    except ValueError:
        number = 0
    if not 1 <= number <= 86400:
        raise argparse.ArgumentTypeError("expected 1 to 86400 seconds")
    return number


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, epilog=EXIT_CODES,
        formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--watch", type=seconds, metavar="SECONDS",
                        help="scan again this long after each scan ends (default: scan once)")
    parser.add_argument("--timeout", type=seconds, default=15, metavar="SECONDS",
                        help="limit for each command or probe (default: 15)")
    parser.add_argument("--json", action="store_true",
                        help="print JSON; one line per scan with --watch")
    parser.add_argument("--expect-host", action="append", default=[], metavar="ALIAS",
                        type=matching(ALIAS, "a Fleet alias"),
                        help="Fleet host that must be present and connected (repeatable)")
    parser.add_argument("--expect-version", metavar="VERSION",
                        type=matching(VERSION, "a version such as 1.2.3", "v"),
                        help="version the CLI and tendd must both be")
    parser.add_argument("--save", type=Path, metavar="PATH",
                        help="also write the latest summary here, replaced atomically")
    args = parser.parse_args(argv)
    hosts = list(dict.fromkeys(args.expect_host))
    code = 3
    try:
        while True:
            report = scan(args.timeout, hosts, args.expect_version)
            code = {"ok": 0, "problem": 1, "unknown": 3}[report["status"]]
            text = (json.dumps(report, indent=None if args.watch else 2) if args.json
                    else render(report))
            print(text, flush=True)
            if args.save:
                try:
                    save(args.save, text)
                except OSError as error:
                    print(f"could not write --save: {error.strerror}", file=sys.stderr)
                    code = 2
            if not args.watch:
                return code
            time.sleep(args.watch)
    except KeyboardInterrupt:
        return code


if __name__ == "__main__":
    sys.exit(main())
