"""No live Tend process, local socket or installed artifact is used."""
import hashlib
import json
import os
from pathlib import Path
import stat
import struct
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import reliability_build as subject


class BuildTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.manifest = self.root / "manifest"
        self.hashes = {}
        for name in ("tend", "tendd"):
            data = name.encode()
            (self.root / name).write_bytes(data)
            self.hashes[name] = hashlib.sha256(data).hexdigest().upper()
        self.manifest.write_text(json.dumps(self.hashes))

    def check(self, running="tendd", manifest=True):
        image = subject._digest(self.root / running)
        with patch.object(subject.shutil, "which", side_effect=lambda name: self.root / name), \
                patch.object(subject, "_running", return_value=image):
            report = subject.build({}, self.manifest if manifest else None)
        encoded = json.dumps(report)
        self.assertNotIn(str(self.root), encoded)
        for digest in self.hashes.values():
            self.assertNotIn(digest.lower(), encoded.lower())
        return report

    def test_matching_images_require_independent_manifest(self):
        self.assertEqual(self.check()["status"], "ok")
        self.assertEqual(self.check(manifest=False)["status"], "unknown")
        self.assertEqual(self.check("missing")["status"], "unknown")
        (self.root / "tend").unlink()
        self.assertEqual(self.check()["status"], "unknown")

    def test_mismatches_survive_other_missing_evidence(self):
        for supplied in (True, False):
            result = self.check("tend", supplied)
            self.assertEqual(result["status"], "problem")
            self.assertFalse(result["running_matches_installed"])
        (self.root / "tend").write_bytes(b"another build")
        result = self.check("missing")
        self.assertEqual(result["status"], "problem")
        self.assertFalse(result["cli_matches_manifest"])
        (self.root / "tendd").write_bytes(b"other daemon")
        self.assertFalse(self.check()["daemon_matches_manifest"])

    def test_bad_manifest_never_verifies(self):
        good = self.manifest.read_text()
        for text in ("", "[]", "{}", "no", good.replace(self.hashes["tend"], "x"),
                     '{"tend": "x", ' + good[1:], good + (" " * subject.MAX_MANIFEST)):
            with self.subTest(text=text[:12]):
                self.manifest.write_text(text)
                self.assertEqual(self.check()["status"], "unknown")

    def test_files_are_bounded(self):
        with patch.object(subject, "MAX_BINARY", 4):
            self.assertEqual(self.check()["status"], "unknown")
        if hasattr(os, "mkfifo"):
            self.manifest.unlink()
            os.mkfifo(self.manifest)
            self.assertEqual(self.check()["status"], "unknown")

    def test_unavailable_peer_is_unknown(self):
        with patch.object(subject.shutil, "which", return_value=None):
            self.assertEqual(subject.build({}, None)["status"], "unknown")
        with patch.object(subject.sys, "platform", "darwin"), patch.object(subject.socket, "socket") as connect:
            self.assertIsNone(subject._running({"running": True, "socket": "/example"}))
            connect.assert_not_called()

    @unittest.skipUnless(hasattr(subject.socket, "SO_PEERCRED"), "Linux only")
    def test_peer_requires_same_owner_and_stable_socket(self):
        def info(owner, mode=stat.S_IFSOCK, inode=1):
            return SimpleNamespace(st_mode=mode, st_uid=owner, st_ino=inode, st_dev=2)

        status = {"socket": "/example", "running": True}
        for initial, pid, uid, replaced, ok in [
            (info(9), 12, 8, False, False), (info(8, stat.S_IFREG), 12, 8, False, False),
            (info(8), 12, 9, False, False), (info(8), 0, 8, False, False),
            (info(8), 12, 8, True, False), (info(8), 12, 8, False, True)
        ]:
            with patch.object(subject.sys, "platform", "linux"), \
                    patch.object(subject.os, "getuid", return_value=8), \
                    patch.object(subject.os, "lstat", side_effect=[initial, info(8, inode=2) if replaced else initial]), \
                    patch.object(subject.socket, "socket") as create, \
                    patch.object(subject, "_digest", return_value="verified") as digest:
                peer = create.return_value.__enter__.return_value
                peer.getsockopt.return_value = struct.pack("iII", pid, uid, 0)
                self.assertEqual(subject._running(status), "verified" if ok else None)
                if ok:
                    digest.assert_called_once_with("/proc/12/exe")
                elif not replaced:
                    digest.assert_not_called()
                peer.send.assert_not_called()
                peer.sendall.assert_not_called()


if __name__ == "__main__":
    unittest.main()
