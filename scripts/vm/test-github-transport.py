"""Exercise the panel's Git transport against a disposable Smart HTTP remote."""
import json
import os
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

VM = Path(__file__).resolve().parents[2] / "rust/crates/tools/src/vm"
SCRIPT = "\n".join((VM / f"git_{name}.py").read_text() for name in
                   ("import", "flow", "diff", "repo", "github", "proof", "action"))
NATIVE = (VM / "git_import.py").read_text() + "\n" + (VM / "native_git.py").read_text()
REMOTE = "git@github.com:Org/Example.git"


class GitHttp(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path, _, query = self.path.partition("?")
        size = int(self.headers.get("Content-Length", "0"))
        self.server.requests.append((path, self.headers.get("Authorization")))
        if getattr(self.server, "during_clone", None):
            self.server.during_clone()
            self.server.during_clone = None
        if "/nonoclaw-ancestor/" in path:
            self.server.proof = self.rfile.read(size)
            self.send_response(200)
            self.end_headers()
            return
        env = dict(self.server.env, GIT_PROJECT_ROOT=self.server.env["HOME"],
                   GIT_HTTP_EXPORT_ALL="1", PATH_INFO=path, QUERY_STRING=query,
                   REQUEST_METHOD=self.command, CONTENT_TYPE=self.headers.get("Content-Type", ""),
                   CONTENT_LENGTH=str(size), REMOTE_USER="tester")
        result = subprocess.check_output(["git", "http-backend"], env=env, input=self.rfile.read(size))
        headers, data = result.split(b"\r\n\r\n", 1)
        self.send_response(200)
        for header in headers.decode().splitlines():
            self.send_header(*header.split(": ", 1))
        self.end_headers()
        self.wfile.write(data)

    do_POST = do_GET


class Transport(unittest.TestCase):
    def test_native_clone_checks_out_once_and_never_replaces_existing_files(self):
        with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), GitHttp) as server:
            root = Path(folder).resolve()
            env = server.env = dict(HOME=folder, PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                                    NONOCLAW_GITHUB_API=str(server.server_port))
            server.requests = []
            threading.Thread(target=server.serve_forever, daemon=True).start()
            self.addCleanup(server.shutdown)

            def git(*args, cwd=root):
                return subprocess.check_output(["git", *args], cwd=cwd, env=env, text=True).strip()

            def prepare(target, source=REMOTE, branch="", code=0):
                result = subprocess.run(["python3", "-I", "-c", NATIVE,
                                         json.dumps([str(target), source, branch])], env=env)
                self.assertEqual(result.returncode, code)

            project = root / "workspace" / "demo"
            git("init", "-q", "-b", "main")
            git("config", "user.name", "Existing")
            git("config", "user.email", "test@example.invalid")
            (root / "file").write_text("base")
            git("add", "file")
            git("commit", "-qm", "first")
            git("tag", "release")
            git("switch", "-qc", "feature/new")
            (root / "file").write_text("feature")
            git("commit", "-qam", "change")
            git("switch", "-q", "main")
            git("clone", "-q", "--bare", ".", str(root / "org/example.git"))
            for invalid in ["missing", "release"]:
                prepare(project, branch=invalid, code=42)
                self.assertFalse(project.exists())
                self.assertEqual(list(project.parent.iterdir()), [])
            raced = root / "race"
            server.during_clone = raced.mkdir
            prepare(raced, code=41)
            self.assertEqual(list(raced.iterdir()), [])
            prepare(project, branch="feature/new")
            self.assertEqual(git("branch", "--show-current", cwd=project), "feature/new")
            self.assertEqual(git("rev-parse", "--abbrev-ref", "@{u}", cwd=project), "origin/feature/new")
            self.assertEqual(git("rev-list", "--count", "HEAD", cwd=project), "2")
            self.assertEqual(git("status", "--porcelain", cwd=project), "")
            self.assertEqual(git("remote", "get-url", "origin", cwd=project), REMOTE)
            self.assertNotIn("127.0.0.1", (project / ".git/config").read_text())
            self.assertEqual((project / "file").read_text(), "feature")
            (project / "file").write_text("unsaved")
            requests = list(server.requests)
            prepare(project, branch="feature/new")
            prepare(project, code=41)
            self.assertEqual(requests, server.requests)
            self.assertEqual((project / "file").read_text(), "unsaved")
            default = root / "default"
            prepare(default, "https://github.com/Org/Example")
            self.assertEqual((default / "file").read_text(), "base")
            self.assertEqual(git("branch", "--show-current", cwd=default), "main")
            self.assertTrue(all(p.startswith("/org/example.git/") and auth is None
                                for p, auth in server.requests))
            empty = root / "empty"
            prepare(empty, "")
            prepare(empty, "")
            prepare(empty, code=41)
            self.assertEqual(list(empty.iterdir()), [])
            (empty / "local").write_text("preserve")
            prepare(empty, code=41)
            self.assertEqual((empty / "local").read_text(), "preserve")
            link = root / "link"
            link.symlink_to(default)
            prepare(link, code=41)
            prepare(root / "invalid", str(root / "org/example.git"), code=42)

    def test_setup_is_idempotent_and_preserves_other_repositories(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            env = dict(HOME=folder, PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1")
            target = root / "nonoclaw-github.gitconfig"
            setup = (VM / "github_setup.py").read_text().replace("/run/", folder + "/").replace('dir="/run"', 'dir=' + repr(folder))
            base = "http://127.0.0.1:39471/org/example"
            settings = dict(name="Default", email="test@example.invalid", repo="org/example",
                            names=["Org/Example"], root=folder, base=base, githubAuth="gh")

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root, env=env, text=True).strip()

            git("init", "-q", "-b", "main")
            git("config", "--global", "user.name", "Existing")
            git("remote", "add", "origin", REMOTE.removesuffix(".git"))
            for _ in range(2):
                subprocess.run(["python3", "-I", "-c", setup, json.dumps(settings)], env=env, check=True)
            self.assertEqual(git("config", "--global", "--get-all", "include.path"), str(target))
            self.assertEqual(git("config", "user.name"), "Existing")
            self.assertEqual(git("config", "user.email"), settings["email"])
            self.assertEqual(git("config", "nonoclaw.githubAuth"), "gh")
            for branch in ("bot/test", None):
                settings.update(githubAuth="app", pushBranch=branch)
                subprocess.run(["python3", "-I", "-c", setup, json.dumps(settings)], env=env, check=True)
                self.assertEqual(git("config", "nonoclaw.githubAuth"), "app")
                self.assertEqual(git("config", "--default", "readonly", "--get", "nonoclaw.pushBranch"),
                                 branch or "readonly")
            self.assertEqual(git("remote", "get-url", "origin"), base)
            self.assertEqual(git("ls-remote", "--get-url", REMOTE), base + ".git")
            other = "git@github.com:Org/Example-docs.git"
            git("remote", "set-url", "origin", other)
            self.assertEqual(git("remote", "get-url", "origin"), other)
            target.unlink()
            self.assertEqual(git("ls-remote", "--get-url", REMOTE), REMOTE)

    def test_panel_push_fetch_import_and_identity(self):
        with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), GitHttp) as server:
            env = server.env = dict(HOME=folder, PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                                    NONOCLAW_GITHUB_API=str(server.server_port))
            server.requests = []
            threading.Thread(target=server.serve_forever, daemon=True).start()
            self.addCleanup(server.shutdown)
            root = Path(folder)
            remote = root / "org/example.git"
            project = root / "work"
            project.mkdir()

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=project, env=env, text=True).strip()

            def action(kind, ok=True, **args):
                result = subprocess.check_output(["python3", "-I", "-c", SCRIPT], cwd=project,
                                                 env=env, text=True, input=json.dumps(dict(kind=kind, **args))+"\n")
                reply = json.loads(result.splitlines()[-1])
                self.assertEqual(reply["ok"], ok, reply["message"])
                return reply["view"]

            git("init", "-q", "--bare", "-b", "main", str(remote))
            git("init", "-q", "-b", "main")
            git("remote", "add", "origin", REMOTE)
            git("config", "user.name", "Existing")
            git("config", "user.email", "test@example.invalid")
            git("commit", "-qm", "fixture", "--allow-empty")
            view = action("inspect")
            action("push", ok=False, version=view["version"], remote=REMOTE, branch="main", sha="a"*40)
            self.assertEqual(server.requests, [])
            head = view["head"]
            first = dict(first=True, version=view["version"], remote=REMOTE, branch="main", sha=head)
            git("config", "branch.main.remote", "other")
            action("push", ok=False, **first)
            self.assertEqual(server.requests, [])
            git("config", "--unset", "branch.main.remote")
            pushed = action("push", **first)
            self.assertEqual(git("--git-dir", str(remote), "rev-parse", "main"), head)
            self.assertEqual(pushed["remote"], REMOTE)
            self.assertEqual(pushed["refs"]["refs/remotes/origin/main"], head)
            self.assertEqual(git("config", "--get", "branch.main.remote"), "origin")
            action("push", ok=False, first=True, version=pushed["version"], remote=REMOTE, branch="main", sha=head)
            fetched = action("fetch", version=pushed["version"], remote=REMOTE)
            self.assertEqual(fetched["head"], head)
            old = head
            git("commit", "-qm", "second", "--allow-empty")
            git("commit", "-qm", "third", "--allow-empty")
            long_side = git("rev-parse", "HEAD")
            tree = git("rev-parse", "HEAD^{tree}")
            short_side = git("commit-tree", tree, "-p", old, "-m", "large" * 1000)
            merge = git("commit-tree", tree, "-p", long_side, "-p", short_side, "-m", "merge")
            git("reset", "--soft", merge)
            view = action("inspect")
            head = view["head"]
            action("push", ok=False, first=True, version=view["version"], remote=REMOTE, branch="main", sha=head)
            self.assertEqual(git("--git-dir", str(remote), "rev-parse", "main"), old)
            action("push", version=view["version"], remote=REMOTE, branch="main", sha=head)
            self.assertEqual(git("--git-dir", str(remote), "rev-parse", "main"), head)
            self.assertTrue(server.proof.endswith(old.encode()))
            self.assertNotIn(git("cat-file", "commit", short_side).encode(), server.proof)
            self.assertIn(git("cat-file", "commit", long_side).encode(), server.proof)
            self.assertIn(git("cat-file", "commit", head).encode(), server.proof)
            git("reset", "--soft", old)
            git("commit", "-qm", "diverged", "--allow-empty")
            view = action("inspect")
            action("push", ok=False, version=view["version"], remote=REMOTE, branch="main", sha=view["head"])
            self.assertEqual(git("--git-dir", str(remote), "rev-parse", "main"), head)
            project = root / "import"
            project.mkdir()
            imported = action("import", source=REMOTE, branch="main")
            self.assertEqual(imported["head"], head)
            self.assertEqual(imported["remote"], REMOTE)
            self.assertTrue(server.requests)
            for path, auth in server.requests:
                self.assertTrue(path.startswith("/org/example.git/"))
                self.assertIsNone(auth)


if __name__ == "__main__":
    unittest.main()
