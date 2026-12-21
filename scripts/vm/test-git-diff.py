"""Run the VM diff protocol against real Git repositories."""
import runpy
from pathlib import Path
import unittest

panel = runpy.run_path(str(Path(__file__).with_name("test-git-actions.py")))["PanelTest"]


class DiffTest(unittest.TestCase):
    action, git = panel.action, panel.git

    setup_panel = panel.setUp

    def setUp(self):
        self.setup_panel()
        self.git("init", "-q", "-b", "main")
        self.path = self.cwd / "中 文"
        self.base = "\n".join(map(str, range(25)))
        self.path.write_text(self.base)
        self.git("add", ".")
        self.git("-c", "user.name=test", "-c", "user.email=test@example.test", "commit", "-qm", "base")
        self.path.write_text("first\n" + self.base + "\nlast")

    def diff(self, op="preview", staged=False, ok=True, approve=True, **args):
        view = self.action("advanced", version=self.action("inspect")["version"], ok=ok,
                           approve=approve, op="diff_" + op, args=dict(path=self.path.name, staged=staged, **args))
        if ok:
            return view["extra"]["diff"]

    def test_stage(self):
        first, second = self.diff()["hunks"]
        self.diff("stage", id=second["id"], approve=False, ok=False)
        self.diff("stage", id="forged", ok=False)
        self.assertFalse(self.git("diff", "--cached"))
        self.diff("stage", id=second["id"])
        self.assertEqual(self.git("show", ":" + self.path.name), self.base + "\nlast")
        hunk, = self.diff(staged=True)["hunks"]
        self.diff("unstage", staged=True, id=hunk["id"])
        self.assertFalse(self.git("diff", "--cached"))
        self.assertEqual(self.path.read_text(), "first\n" + self.base + "\nlast")

    def test_recovery(self):
        first, second = self.diff()["hunks"]
        self.diff("restore", id=second["id"], approve=False, ok=False)
        self.diff("restore", id=second["id"])
        self.assertEqual(self.path.read_text(), "first\n" + self.base)
        backup, = self.diff("backups")["backups"]
        self.path.write_text("concurrent")
        self.diff("recover", id=backup["id"], ok=False)
        self.assertEqual(self.path.read_text(), "concurrent")
        self.path.write_text("first\n" + self.base)
        self.diff("recover", id=backup["id"])
        self.assertEqual(self.path.read_text(), "first\n" + self.base + "\nlast")

    def test_untracked_and_binary(self):
        self.path = self.cwd / "-untracked"
        self.path.write_text("new")
        self.assertIn("+new", self.diff()["hunks"][0]["patch"])
        self.path.write_bytes(b"binary\x00")
        self.assertFalse(self.diff()["editable"])


del panel

if __name__ == "__main__":
    unittest.main()
