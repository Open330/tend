"""Compare PATH and the local daemon with a trusted, operator-supplied build.

The manifest must come from an independent release or build record. Generating
it from the installed files would only compare the installation with itself.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import stat
import struct
import sys


MAX_BINARY = 512 * 1024 * 1024
MAX_MANIFEST = 4096


def _open_regular(path):
    # In particular, do not wait for a writer if a FIFO is supplied.
    def opener(name, flags):
        return os.open(name, flags | getattr(os, "O_NONBLOCK", 0))

    stream = open(path, "rb", opener=opener)
    if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
        stream.close()
        raise ValueError("not a regular file")
    return stream


def _expected(manifest):
    if manifest is None:
        return {}
    try:
        with _open_regular(manifest) as stream:
            raw = stream.read(MAX_MANIFEST + 1)
        if len(raw) > MAX_MANIFEST:
            return {}
        # Require exactly two distinct names, even for JSON with repeated keys.
        pairs = json.loads(raw, object_pairs_hook=tuple)
        if not isinstance(pairs, tuple) or len(pairs) != 2:
            return {}
        values = dict(pairs)
        if set(values) == {"tend", "tendd"} and all(
            isinstance(v, str) and re.fullmatch(r"[0-9a-fA-F]{64}", v)
            for v in values.values()
        ):
            return {k: v.lower() for k, v in values.items()}
    except (OSError, ValueError, RecursionError):
        pass
    return {}


def _digest(path):
    if path is None:
        return None
    try:
        with _open_regular(path) as stream:
            before = os.fstat(stream.fileno())
            if not 0 < before.st_size <= MAX_BINARY:
                return None
            digest = hashlib.sha256()
            remaining = before.st_size
            while remaining:
                block = stream.read(min(1024 * 1024, remaining))
                if not block:
                    return None
                digest.update(block)
                remaining -= len(block)
            after = os.stat(path)
            if (os.path.samestat(before, after) and before.st_size == after.st_size
                    and before.st_mtime_ns == after.st_mtime_ns):
                return digest.hexdigest()
    except (OSError, ValueError):
        pass
    return None


def _running(daemon):
    """A same-user Linux peer can still be running an unlinked old image."""
    if (sys.platform != "linux" or not hasattr(socket, "SO_PEERCRED")
            or not isinstance(daemon, dict) or daemon.get("running") is not True):
        return None
    name = daemon.get("socket")
    if not isinstance(name, str) or not os.path.isabs(name):
        return None
    try:
        info = os.lstat(name)
        if not stat.S_ISSOCK(info.st_mode) or info.st_uid != os.getuid():
            return None
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
            peer.settimeout(2)
            peer.connect(name)
            creds = peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
            pid, uid, _ = struct.unpack("iII", creds)
            if pid <= 0 or uid != os.getuid():
                return None
            value = _digest(f"/proc/{pid}/exe")
            if os.path.samestat(info, os.lstat(name)):
                return value
    except (OSError, ValueError, struct.error):
        pass
    return None


def build(daemon: dict, manifest: Path | None) -> dict:
    expected = _expected(manifest)
    cli = _digest(shutil.which("tend"))
    installed = _digest(shutil.which("tendd"))
    running = _running(daemon)
    checks = {
        "cli_matches_manifest": (cli, expected.get("tend")),
        "daemon_matches_manifest": (installed, expected.get("tendd")),
        "running_matches_manifest": (running, expected.get("tendd")),
        "running_matches_installed": (running, installed),
    }
    results = {key: a == b for key, (a, b) in checks.items() if a and b}
    if not all(results.values()):
        status, detail = "problem", "Build mismatch detected"
    elif not expected:
        status, detail = "unknown", "Trusted build manifest missing or invalid"
    elif len(results) != len(checks):
        status, detail = "unknown", "Installed or running image could not be verified"
    else:
        status, detail = "ok", "Both installed binaries and the running daemon match the manifest"
    return dict(status=status, detail=detail, manifest_valid=bool(expected), **results)
