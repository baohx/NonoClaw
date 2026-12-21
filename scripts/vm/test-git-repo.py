"""VM Git worktree and submodule behavior with disposable repositories."""
import runpy
import unittest
from pathlib import Path

helpers = runpy.run_path(str(Path(__file__).with_name("test-git-actions.py")))


class RepoTest(unittest.TestCase):
    action = helpers["PanelTest"].action
    git = helpers["PanelTest"].git

    def setUp(self):
        helpers["PanelTest"].setUp(self)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Tester")
        self.git("config", "user.email", "test@example.invalid")
        (self.cwd / ".gitignore").write_text("ignored\n")
        self.git("add", ".gitignore")
        self.git("commit", "-qm", "base")

    def repo(self, op, ok=True, **args):
        result = self.action("advanced", version=self.action("inspect")["version"],
                             op="repo_" + op, args=args, ok=ok)
        if ok:
            return result["extra"]["repo"]

    def create(self):
        self.git("branch", "topic")
        return self.repo("create", ref="refs/heads/topic")

    def test_new_branch(self):
        self.repo("create", branch="../invalid", ok=False)
        tree = self.repo("create", branch="feature/topic")["selected"]
        self.assertEqual(self.git("-C", tree, "branch", "--show-current"), "feature/topic")
        self.assertEqual(self.git("branch", "--show-current"), "main")

    def test_clean_remove_only(self):
        repo = self.create()
        self.assertEqual(len(repo["trees"]), 2)
        path = Path(repo["selected"])
        self.assertNotIn(self.cwd, path.parents)
        head = self.git("rev-parse", "HEAD")
        self.repo("remove", path=str(self.cwd), head=head, ok=False)
        self.repo("remove", path=str(path), head="wrong", ok=False)
        for name in ("ignored", "new"):
            (path / name).write_text("preserve")
            self.repo("remove", path=str(path), head=head, ok=False)
            self.assertEqual((path / name).read_text(), "preserve")
            (path / name).unlink()
        self.repo("remove", path=str(path), head=head)
        self.assertFalse(path.exists())
        self.assertEqual(self.git("rev-parse", "topic"), head)

    def setup_module(self, url):
        self.git("config", "-f", ".gitmodules", "submodule.lib.path", "lib")
        self.git("config", "-f", ".gitmodules", "submodule.lib.url", url)
        self.git("add", ".gitmodules")
        sha = self.git("rev-parse", "HEAD")
        self.git("update-index", "--add", "--cacheinfo", "160000", sha, "lib")
        self.git("commit", "-qm", "module")
        repo = self.create()
        return dict(path=repo["selected"], head=self.git("rev-parse", "HEAD"),
                    module=repo["modules"][0])

    def test_invalid_remote(self):
        args = self.setup_module("file:///tmp/repo.git")
        self.repo("update", ok=False, **args)
        self.assertFalse((Path(args["path"]) / "lib/.git").exists())

    def test_module(self):
        remote = self.root / "source.git"
        self.git("clone", "--bare", ".", str(remote))
        args = self.setup_module(str(remote))
        # Map the guest's trusted local bare repository root to this temporary HOME.
        namespace = helpers["PanelTest"].action.__globals__
        script = namespace["SCRIPT"]
        namespace["SCRIPT"] = script.replace('r"/root/', 'r"' + str(self.root) + '/')
        self.addCleanup(namespace.__setitem__, "SCRIPT", script)
        item = self.repo("update", **args)["modules"][0]
        self.assertEqual(item["head"], args["module"]["sha"])
        self.assertFalse((self.cwd / "lib").exists())
        args["module"] = item
        newer = self.git("rev-parse", "HEAD")
        self.git("push", str(remote), "main")
        self.git("-C", args["path"], "update-index", "--cacheinfo", "160000", newer, "lib")
        self.git("-C", args["path"], "commit", "-qm", "advance gitlink")
        args["head"] = self.git("-C", args["path"], "rev-parse", "HEAD")
        args["module"]["sha"] = newer
        args["module"] = self.repo("update", **args)["modules"][0]
        self.assertEqual(args["module"]["head"], newer)
        dirty = Path(args["path"]) / "lib/.gitignore"
        dirty.write_text("keep")
        self.repo("update", ok=False, **args)
        self.assertEqual(dirty.read_text(), "keep")


if __name__ == "__main__":
    unittest.main()
