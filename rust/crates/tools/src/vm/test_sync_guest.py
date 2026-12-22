"""Run from this directory with python3 -B -m unittest test_sync_guest."""
import base64
import hashlib
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import sync_guest as bridge


def digest(b):
    return hashlib.sha256(b).hexdigest()


class WorkspaceTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        workspace = Path(temp.name) / "workspace"
        override = patch.object(bridge, "WORKSPACE", str(workspace))
        override.start()
        self.addCleanup(override.stop)
        self.project = workspace / "project"

    def call(self, op, **kwargs):
        return bridge.request(dict(root=str(self.project), op=op, exclude=[".git"], **kwargs))

    def put(self, path, expected, data=b"data"):
        return self.call("apply", path=path, expected=expected,
                         data=base64.b64encode(data).decode(), mode=0o755)

    def test_missing_root_and_versions(self):
        with self.assertRaises(FileNotFoundError):
            self.call("scan", init=False)
        self.assertFalse(self.project.exists())
        self.assertTrue(self.call("scan", init=True)["fresh"])
        name = "nested/换 行\nfile"
        self.put(name, None)
        self.assertEqual(self.call("scan"), dict(files={name:digest(b"data")}, fresh=False,
                                                blocked=[], executable=[name]))
        result = self.call("get", path=name, expected=digest(b"data"))
        self.assertEqual(base64.b64decode(result["data"]), b"data")
        self.assertEqual(result["mode"], 0o755)
        self.put(name, digest(b"data"), b"next")
        self.call("apply", path=name, expected=digest(b"next"), data=None)
        self.assertEqual(self.call("scan")["files"], {})

    def test_refuse_stale_writes_deletes_and_downloads(self):
        self.call("scan", init=True)
        self.put("a", None)
        with self.assertRaises(FileExistsError):
            self.put("a", None, b"oops")
        for op in ("get", "apply"):
            with self.assertRaises(ValueError):
                self.call(op, path="a", expected=digest(b"stale"), data=None)
        self.assertEqual((self.project / "a").read_bytes(), b"data")

    def test_race_preserves_displaced_bytes(self):
        self.call("scan", init=True)
        self.put("a", None)
        exchange = bridge.exchange

        def race(*args):
            (self.project / "a").write_bytes(b"concurrent")
            exchange(*args)

        with patch.object(bridge, "exchange", race), self.assertRaises(RuntimeError):
            self.put("a", digest(b"data"), b"next")
        saved, = self.project.parent.glob(".nonoclaw-sync-*")
        self.assertEqual(saved.read_bytes(), b"concurrent")

    def test_no_escape_or_special_files(self):
        self.call("scan", init=True)
        (self.project / "link").symlink_to(self.project.parent)
        os.mkfifo(self.project / "pipe")
        (self.project / ".git").write_text("excluded")
        (self.project / ".nonoclaw-sync-foo").write_text("excluded")
        result = self.call("scan")
        self.assertEqual(result["files"], {})
        self.assertCountEqual(result["blocked"], ["pipe", "link"])
        for path in ("../oops", "/oops", "link/oops", ".git/oops", ".nonoclaw-sync-tmp"):
            with self.assertRaises((ValueError, OSError)):
                self.put(path, None)
        self.assertFalse((self.project.parent / "oops").exists())

    def test_batch(self):
        self.call("scan", init=True)
        items = [dict(op="apply", path=name, expected=None, mode=0o644, data="YQ==")
                 for name in ("foo", "nested/file")]
        self.assertEqual(self.call("batch", items=items), {})
        scan = self.call("scan")
        self.assertEqual(scan["files"], {"foo":digest(b"a"), "nested/file":digest(b"a")})
        self.assertEqual(scan["executable"], [])


if __name__ == "__main__":
    unittest.main()
