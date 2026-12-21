"""Exercise the embedded guest protocol using disposable repositories and real Git."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

VM = Path(__file__).resolve().parents[2] / "rust/crates/tools/src/vm"
SCRIPT = (VM / "git_import.py").read_text() + "\n" + (VM / "git_action.py").read_text()


class PanelTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.cwd = self.root / "project"
        self.cwd.mkdir()
        self.env = dict(HOME=str(self.root), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1")
        self.author = dict(name="Tester", email="test@example.invalid", message="Initial commit")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.cwd, env=self.env, text=True).strip()

    def action(self, kind, ok=True, approve=True, **fields):
        payload = json.dumps(dict(kind=kind, **fields)) + "\n"
        if approve:
            payload += "ok\n"
        result = subprocess.check_output(["python3", "-I", "-c", SCRIPT], cwd=self.cwd,
                                         env=self.env, input=payload, text=True)
        reply = json.loads(result.splitlines()[-1])
        self.assertEqual(reply["ok"], ok, reply["message"])
        return reply["view"]

    def test_literal_paths_stale_preview_and_replay(self):
        path = self.cwd / ":(glob)*"
        path.write_text("one")
        (self.cwd / "other").write_text("unrelated")
        view = self.action("init", branch="main", remote="")
        stage = dict(version=view["version"], paths=[path.name])
        self.action("stage", approve=False, ok=False, **stage)
        self.assertFalse(self.git("ls-files"))
        view = self.action("stage", **stage)
        self.assertEqual(self.git("ls-files"), path.name)
        path.write_text("two")
        self.action("commit", ok=False, version=view["version"], **self.author)
        view = self.action("inspect")
        self.action("commit", ok=False, version=view["version"], **self.author)
        view = self.action("stage", version=view["version"], paths=[path.name])
        commit = dict(version=view["version"], **self.author)
        self.action("commit", **commit)
        self.action("commit", ok=False, **commit)
        self.assertEqual(self.git("rev-list", "--count", "HEAD"), "1")
        self.assertEqual(self.git("show", "HEAD:" + path.name), "two")

    def test_stale_mode_and_hidden_worktree_change(self):
        path = self.cwd / "run.sh"
        path.write_text("one")
        path.chmod(0o644)
        view = self.action("init", branch="main", remote="")
        path.chmod(0o755)
        self.action("stage", ok=False, version=view["version"], paths=[path.name])
        self.action("stage", version=self.action("inspect")["version"], paths=[path.name])
        self.git("update-index", "--assume-unchanged", path.name)
        path.write_text("two")
        self.action("commit", ok=False, version=self.action("inspect")["version"], **self.author)
        self.assertEqual(self.git("show", ":run.sh"), "one")
        self.assertFalse(self.git("branch", "--list"))

    def test_history_preserved_without_checkout(self):
        self.git("init", "-q", "-b", "main")
        (self.cwd / "tracked").write_text("original")
        self.git("add", "tracked")
        self.git("-c", "user.name=Dev", "-c", "user.email=a@b.invalid", "commit", "-qm", "first")
        sha = self.git("rev-parse", "HEAD")
        self.git("tag", "v1")
        self.git("branch", "topic")
        with tempfile.NamedTemporaryFile(dir="/tmp", suffix=".bundle") as bundle:
            self.git("bundle", "create", bundle.name, "--branches", "--tags", "HEAD")
            (self.cwd / ".git").rename(self.root / "saved")
            (self.cwd / "tracked").write_text("local")
            source = dict(source=bundle.name, branch="main", remote="")
            view = self.action("import", **source)
            self.assertEqual(view["head"], sha)
            self.assertEqual(self.git("rev-parse", "v1"), sha)
            self.assertEqual(self.git("rev-parse", "topic"), sha)
            self.assertEqual((self.cwd / "tracked").read_text(), "local")
            self.assertFalse(self.git("diff", "--cached", "--name-only"))
            self.action("import", ok=False, **source)
            self.action("connect", ok=False, remote="https://user:secret@github.com/org/repo",
                        version=view["version"])
            self.assertFalse(self.git("remote"))


if __name__ == "__main__":
    unittest.main()
