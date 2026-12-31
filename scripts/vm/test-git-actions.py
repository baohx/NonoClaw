"""Exercise the embedded guest protocol using disposable repositories and real Git."""
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
from threading import Thread
import unittest

VM = Path(__file__).resolve().parents[2] / "rust/crates/tools/src/vm"
SCRIPT = "\n".join((VM / (name + ".py")).read_text() for name in ['git_import', 'git_flow', 'git_diff', 'git_repo', 'git_github', 'git_proof', 'git_incoming', 'git_action'])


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

    def incoming(self, source, data=b"", expected="", ok=True, **kwargs):
        view = self.action("inspect")
        request = dict(kind="incoming", source=source, version=view["version"], expected=expected, **kwargs)
        if source in ("commits", "changes"):
            request["host"] = dict(head=kwargs.get("head", view["head"]), size=len(data),
                                   origin="org/repo", branch="feature")
        payload = json.dumps(request).encode() + b"\n" + data + b"ok\n"
        out = subprocess.check_output(["python3", "-I", "-c", SCRIPT], cwd=self.cwd, env=self.env, input=payload)
        result = json.loads(out.splitlines()[-1])
        self.assertEqual(result["ok"], ok, result)
        if ok and not expected:
            self.assertIsNotNone(result["view"])
            return json.loads(result["preview"])
        return result

    def test_changes_and_undo(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        self.code.write_text("host")
        new = self.cwd/"binary"
        new.write_bytes(b"\0data")
        self.git("add", "-A")
        patch = self.git("diff", "--cached", "--binary", "--full-index").encode()+b"\n\n"
        self.git("reset", "--hard")
        self.code.write_text("VM")
        preview = self.incoming("changes", patch)
        self.assertEqual(preview["conflicts"], ["code"])
        self.assertEqual(preview["files"], ["binary"])
        self.assertFalse(new.exists())
        self.code.write_text("edited")
        self.incoming("changes", patch, expected=preview["token"], ok=False)
        self.assertFalse(new.exists())
        preview = self.incoming("changes", patch)
        self.incoming("changes", patch, expected=preview["token"])
        self.assertEqual(new.read_bytes(), b"\0data")
        self.assertEqual(self.code.read_text(), "edited")
        undo = self.incoming("rollback")
        new.write_bytes(b"changed after import")
        self.incoming("rollback", expected=undo["token"], ok=False)
        self.assertFalse(self.incoming("rollback")["canApply"])
        new.write_bytes(b"\0data")
        self.incoming("rollback", expected=undo["token"])
        self.assertFalse(new.exists())
        self.assertEqual(self.code.read_text(), "edited")

    def test_patch_checkout_conversion(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        self.git("config", "core.autocrlf", "true")
        file = self.cwd / "new.txt"
        file.write_bytes(b"hi\n")
        self.git("add", "new.txt")
        patch = self.git("diff", "--cached", "--binary", "--full-index").encode() + b"\n"
        self.git("reset", "--hard")
        preview = self.incoming("changes", patch)
        self.incoming("changes", patch, expected=preview["token"])
        self.assertEqual(file.read_bytes(), b"hi\r\n")
        self.incoming("rollback", expected=self.incoming("rollback")["token"])
        self.assertFalse(file.exists())

    def test_incoming_converted_checkout_and_failed_update(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        base = self.git("rev-parse", "HEAD")
        (self.cwd / ".gitattributes").write_text("*.bat text eol=crlf\n")
        bat = self.cwd / "script.bat"
        bat.write_bytes(b"echo hello\n")
        self.git("add", ".")
        self.git("commit", "-qm", "crlf")
        tip = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", base)
        preview = self.incoming("commits", head=tip)
        lock = self.cwd / ".git/refs/nonoclaw/incoming.lock"
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.touch()
        try:
            self.incoming("commits", head=tip, expected=preview["token"], ok=False)
            self.assertFalse(bat.exists())
            self.assertEqual(self.git("rev-parse", "HEAD"), base)
        finally:
            lock.unlink()
        log = self.cwd / ".git/logs/refs/heads/main"
        if log.is_file():
            backup = log.with_suffix(".bak")
            log.rename(backup)
            log.mkdir()
            (log / "block").touch()
            try:
                self.incoming("commits", head=tip, expected=preview["token"], ok=False)
                self.assertEqual(self.git("rev-parse", "HEAD"), base)
                self.assertFalse(bat.exists())
                self.assertFalse(self.git("status", "--porcelain"))
            finally:
                (log / "block").unlink()
                log.rmdir()
                backup.rename(log)
        self.incoming("commits", head=tip, expected=preview["token"])
        self.assertEqual(bat.read_bytes(), b"echo hello\r\n")
        point = self.git("rev-parse", "refs/nonoclaw/incoming")
        self.git("commit", "--allow-empty", "-qm", "next")
        nxt = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", tip)
        preview = self.incoming("commits", head=nxt)
        lock = self.cwd / ".git/index.lock"
        lock.touch()
        try:
            self.incoming("commits", head=nxt, expected=preview["token"], ok=False)
        finally:
            lock.unlink()
        self.assertEqual(self.git("rev-parse", "refs/nonoclaw/incoming"), point)
        self.incoming("rollback", expected=self.incoming("rollback")["token"])
        self.assertEqual(self.git("rev-parse", "HEAD"), base)
        self.assertFalse(bat.exists())

    def serve_origin(self):
        # Serve a real bare repository through Git's dumb HTTP transport.
        bare = self.root / "http/org/repo.git"
        self.git("clone", "-q", "--bare", ".", str(bare))
        self.git("--git-dir=" + str(bare), "update-server-info")
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")

        class Handler(SimpleHTTPRequestHandler):
            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0),
                                     lambda *args: Handler(*args, directory=self.root / "http"))
        self.addCleanup(server.server_close)
        Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        self.env["NONOCLAW_GITHUB_API"] = str(server.server_port)
        return dict(remote=self.git("remote", "get-url", "origin"))

    def test_remote_identical_and_disjoint_edits(self):
        self.prepare_flow()
        mcp = self.cwd / "mcp.rs"
        mcp.write_text("original\n")
        base = "first\n2\n3\nmiddle\n5\n6\nlast\n"
        self.code.write_text(base)
        self.git("add", ".")
        self.git("commit", "-qm", "base files")
        old = self.git("rev-parse", "HEAD")
        mcp.write_text("same fix\n")
        self.code.write_text(base.replace("middle", "remote"))
        self.git("commit", "-qam", "upstream")
        tip = self.git("rev-parse", "HEAD")
        remote = self.serve_origin()
        self.git("reset", "--hard", old)
        mcp.write_text("same fix\n")
        staged = base.replace("first", "staged")
        self.code.write_text(staged)
        self.git("add", "code")
        working = staged.replace("last", "working")
        self.code.write_text(working)

        preview = self.incoming("remote", **remote)
        self.assertEqual(preview["conflicts"], [])
        self.assertTrue(preview["canApply"])
        self.assertEqual(self.code.read_text(), working)
        self.incoming("remote", expected=preview["token"], **remote)
        self.assertEqual(self.git("rev-parse", "HEAD"), tip)
        self.assertEqual(mcp.read_text(), "same fix\n")
        self.assertEqual(self.git("status", "--porcelain"), "MM code")
        self.assertEqual(self.git("show", ":code"), staged.replace("middle", "remote").strip())
        merged = working.replace("middle", "remote")
        self.assertEqual(self.code.read_text(), merged)

        undo = self.incoming("rollback")
        self.code.write_text("later edit")
        self.incoming("rollback", expected=undo["token"], ok=False)
        self.assertFalse(self.incoming("rollback")["canApply"])
        self.assertEqual(self.code.read_text(), "later edit")
        self.code.write_text(merged)
        self.incoming("rollback", expected=self.incoming("rollback")["token"])
        self.assertEqual(self.git("rev-parse", "HEAD"), old)
        self.assertEqual(self.git("show", ":code"), staged.strip())
        self.assertEqual(self.code.read_text(), working)
        self.assertEqual(mcp.read_text(), "same fix\n")
        self.assertEqual(self.git("status", "--porcelain"), "MM code\n M mcp.rs")

    def test_remote_deletion_and_binary(self):
        self.prepare_flow()
        path = self.cwd / "new.bin"
        self.code.unlink()
        path.write_bytes(b"\0remote")
        self.git("add", "-A")
        self.git("commit", "-qm", "replace")
        remote = self.serve_origin()
        self.git("reset", "--hard", "HEAD^")
        self.code.unlink()
        path.write_bytes(b"\0local")
        self.assertEqual(self.incoming("remote", **remote)["conflicts"], ["new.bin"])
        path.write_bytes(b"\0remote")
        original = self.git("status", "--porcelain")
        plan = self.incoming("remote", **remote)
        self.assertTrue(plan["canApply"])
        self.git("add", "-A")
        self.incoming("remote", expected=plan["token"], ok=False, **remote)
        self.assertEqual(self.git("diff", "--cached", "--name-only"), "code\nnew.bin")
        self.git("reset", "-q")
        plan = self.incoming("remote", **remote)
        self.incoming("remote", expected=plan["token"], **remote)
        self.assertFalse(self.git("status", "--porcelain"))
        self.incoming("rollback", expected=self.incoming("rollback")["token"])
        self.assertEqual(self.git("status", "--porcelain"), original)
        self.assertEqual(path.read_bytes(), b"\0remote")
        self.assertFalse(self.code.exists())

    def test_incoming_index_directory_collision(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        self.code.write_text("same")
        path = self.cwd / "foo"
        path.write_text("remote")
        self.git("add", ".")
        self.git("commit", "-qm", "upstream")
        tip = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", "HEAD^")
        self.code.write_text("same")
        path.mkdir()
        (path/"bar").write_text("only in index")
        self.git("add", "foo/bar")
        (path/"bar").unlink()
        path.rmdir()
        plan = self.incoming("commits", head=tip)
        self.assertEqual(plan["conflicts"], ["foo"])
        self.assertFalse(plan["canApply"])
        self.assertEqual(self.git("show", ":foo/bar"), "only in index")

    def test_incoming_binary_attribute_and_checkout_failure(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        self.code.write_text("a\nb\nc\n")
        self.git("commit", "-qam", "base")
        self.code.write_text("remote\nb\nc\n")
        self.git("commit", "-qam", "upstream")
        tip = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", "HEAD^")
        self.code.write_text("a\nb\nlocal\n")
        attr = self.cwd / ".gitattributes"
        attr.write_text("code binary\n")
        self.assertEqual(self.incoming("commits", head=tip)["conflicts"], ["code"])
        attr.unlink()
        plan = self.incoming("commits", head=tip)
        # Fail after Git has written the merged file but before publishing the index.
        import shutil
        wrapper = self.root / "git"
        wrapper.write_text(f"""#!/bin/sh
{shutil.which('git')} "$@" || exit $?
case " $* " in *" read-tree -u -m "*) exit 1;; esac
""")
        wrapper.chmod(0o755)
        self.env["PATH"] = str(self.root) + ":" + self.env["PATH"]
        result = self.incoming("commits", head=tip, expected=plan["token"], ok=False)
        ref = self.git("for-each-ref", "--format=%(refname)", "refs/nonoclaw/recovery/")
        self.assertTrue(ref)
        self.assertIn(ref, result["message"])
        self.assertEqual(self.git("show", ref + ":work/code"), "a\nb\nlocal")
        self.assertEqual(self.git("show", ref + ":index/code"), "a\nb\nc")
        self.assertEqual(self.code.read_text(), "remote\nb\nlocal\n")

    def test_incoming_attributes_and_raw_rollback(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        attr = self.cwd / ".gitattributes"
        attr.write_text("code text eol=lf\n")
        self.code.write_text("a\nb\nc\n")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.code.write_text("remote\nb\nc\n")
        self.git("commit", "-qam", "text")
        tip = self.git("rev-parse", "HEAD")
        attr.write_text("code binary\n")
        self.git("commit", "-qam", "binary")
        binary = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", "HEAD~2")
        original = b"a\r\nb\r\nlocal\r\n"
        self.code.write_bytes(original)
        self.assertEqual(self.incoming("commits", head=binary)["conflicts"], ["code"])
        preview = self.incoming("commits", head=tip)
        self.incoming("commits", head=tip, expected=preview["token"])
        merged = b"remote\nb\nlocal\n"
        self.assertEqual(self.code.read_bytes(), merged)
        self.code.write_bytes(merged.replace(b"\n", b"\r\n"))
        self.assertFalse(self.incoming("rollback")["canApply"])
        self.code.write_bytes(merged)
        self.incoming("rollback", expected=self.incoming("rollback")["token"])
        self.assertEqual(self.code.read_bytes(), original)

        attr.write_text("code text eol=crlf\n")
        self.assertFalse(self.incoming("commits", head=tip)["canApply"])

        self.git("add", ".gitattributes")
        self.code.write_bytes(b"remote\nb\nc\n")
        self.git("commit", "-qam", "change checkout rules")
        tip = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", "HEAD^")
        self.code.write_bytes(original)
        preview = self.incoming("commits", head=tip)
        self.incoming("commits", head=tip, expected=preview["token"])
        self.assertEqual(self.code.read_bytes(), merged.replace(b"\n", b"\r\n"))
        self.incoming("rollback", expected=self.incoming("rollback")["token"])
        self.assertEqual(self.code.read_bytes(), original)

    def test_incoming_untracked_attributes(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        self.code.write_text("a\nb\nc\n")
        self.git("commit", "-qam", "base")
        self.code.write_text("remote\nb\nc\n")
        self.git("commit", "-qam", "text")
        tip = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", "HEAD^")
        original = b"a\nb\nlocal\n"
        merged = b"remote\nb\nlocal\n"
        self.code.write_bytes(original)
        (self.cwd / ".gitattributes").write_text("code text eol=crlf\n")
        preview = self.incoming("commits", head=tip)
        self.incoming("commits", head=tip, expected=preview["token"])
        self.assertEqual(self.code.read_bytes(), merged.replace(b"\n", b"\r\n"))
        self.incoming("rollback", expected=self.incoming("rollback")["token"])
        self.assertEqual(self.code.read_bytes(), original)

    def test_incoming_removed_intent(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        path = self.cwd / "empty"
        path.touch()
        self.git("add", "empty")
        self.git("commit", "-qm", "empty file")
        tip = self.git("rev-parse", "HEAD")
        self.git("reset", "--hard", "HEAD^")
        path.touch()
        self.git("add", "-N", "empty")
        path.unlink()
        plan = self.incoming("commits", head=tip)
        self.assertEqual(plan["conflicts"], ["empty"])
        self.assertFalse(plan["canApply"])
        self.assertFalse(self.git("diff", "--cached", "--name-only"))

    def test_remote_overlap_blocks_entire_update(self):
        self.prepare_flow()
        self.code.write_text("upstream")
        other = self.cwd / "other"
        other.write_text("new")
        self.git("add", ".")
        self.git("commit", "-qm", "upstream")
        remote = self.serve_origin()
        self.git("reset", "--hard", "HEAD^")
        old = self.git("rev-parse", "HEAD")
        self.code.write_text("VM")
        plan = self.incoming("remote", **remote)
        self.assertEqual(plan["conflicts"], ["code"])
        self.assertFalse(plan["canApply"])
        self.incoming("remote", expected=plan["token"], ok=False, **remote)
        self.assertEqual(self.git("rev-parse", "HEAD"), old)
        self.assertEqual(self.code.read_text(), "VM")
        self.assertFalse(other.exists())

    def test_incoming_history(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/org/repo.git")
        base = self.git("rev-parse", "HEAD")
        other = self.cwd/"other"
        other.write_text("new")
        self.git("add", "other")
        self.git("commit", "-qm", "second")
        new = self.git("rev-parse","HEAD")
        bundle = self.root/"head.bundle"
        self.git("bundle", "create", str(bundle), "HEAD", "^" + base)
        self.git("reset", "--hard", base)
        other.write_text("VM")
        transfer = dict(head=new, data=bundle.read_bytes())
        plan = self.incoming("commits", **transfer)
        self.assertFalse(plan["canApply"])
        self.assertEqual(plan["conflicts"], ["other"])
        other.unlink()
        self.code.write_text("staged")
        self.git("add", "code")
        self.code.write_text("working")
        plan = self.incoming("commits", **transfer)
        self.incoming("commits", expected=plan["token"], **transfer)
        self.assertEqual(self.git("rev-parse","HEAD"), new)
        self.assertEqual(other.read_text(), "new")
        restore = self.incoming("rollback")
        self.incoming("rollback", expected=restore["token"])
        self.assertFalse(other.exists())
        self.assertEqual(self.git("rev-parse", "HEAD"), base)
        self.assertEqual(self.git("show", ":code"), "staged")
        self.assertEqual(self.code.read_text(), "working")

    def prepare_flow(self):
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Dev")
        self.git("config", "user.email", "dev@example.org")
        self.code = self.cwd/"code"
        self.code.write_text("base")
        self.git("add", "code")
        self.git("commit", "-qm", "base")

    def advanced(self, op, ok=True, approve=True, **args):
        return self.action("advanced", version=self.action("inspect")["version"], op=op,
                           args=args, ok=ok, approve=approve)

    def test_cursor_is_display_only(self):
        self.prepare_flow()
        url = "https://origin.cursor.com/org/project.git"
        self.git("remote", "add", "origin", url)
        view = self.action("inspect")
        self.assertTrue(view["extra"]["cursorOrigin"])
        self.assertEqual(view["remote"], "不支持的 origin 地址")
        self.action("fetch", version=view["version"], remote=url, ok=False)
        self.git("remote", "set-url", "origin", url.replace("https://", "https://secret@"))
        view = self.action("inspect")
        self.assertNotIn("cursorOrigin", view["extra"])
        self.assertNotIn("secret@", json.dumps(view))

    def test_cursor_origin_can_promote_existing_github_remote(self):
        self.prepare_flow()
        cursor = "https://origin.cursor.com/org/project.git"
        github = "https://github.com/org/project.git"
        self.git("remote", "add", "origin", cursor)
        self.git("remote", "add", "github", github)
        self.git("fetch", "--no-tags", ".", "main:refs/remotes/github/main")
        view = self.action("inspect")
        self.assertEqual(view["extra"]["githubRemote"], {"name": "github", "url": github})
        self.action("connect", version=view["version"], remote=github)
        self.assertEqual(self.git("remote", "get-url", "origin"), github)
        self.assertEqual(self.git("remote", "get-url", "cursor"), cursor)
        self.assertNotIn("cursorOrigin", self.action("inspect")["extra"])

    def preview(self, ok=True, version=None):
        return self.action("publish_preview", version=version or self.action("inspect")["version"], ok=ok)

    def test_publish_preview_counts_committed_files_without_modifying_repository(self):
        self.prepare_flow()
        for i in range(100):
            (self.cwd / f"file-{i:02}").write_text("text")
        self.git("add", ".")
        self.git("commit", "-qm", "add files")
        (self.cwd / "new").write_text("unstaged")
        version = self.action("inspect")["version"]
        journal = self.cwd / ".git/nonoclaw-operations.sqlite"
        journal.unlink()
        before = (self.cwd / ".git/index").read_bytes()
        view = self.preview(version=version)
        scan = view["extra"]["publishScan"]
        self.assertEqual((scan["commits"], scan["fileCount"], scan["origin"]), (2, 101, ""))
        self.assertEqual(scan["files"], ["code"] + [f"file-{i:02}" for i in range(99)])
        self.assertEqual(view["version"], version)
        self.assertEqual(before, (self.cwd / ".git/index").read_bytes())
        self.assertFalse(journal.exists())
        self.assertFalse(self.git("remote"))
        self.git("commit", "-qm", "changed", "--allow-empty")
        self.preview(ok=False, version=version)

    def test_publish_validates_both_origin_urls_and_rewrites(self):
        self.prepare_flow()
        url = "git@github.com:Owner/Project.git"
        self.git("remote", "add", "origin", url)
        self.assertEqual(self.preview()["extra"]["publishScan"]["origin"], url)
        self.git("config", "remote.origin.pushurl", "git@github.com:Owner/unrelated.git")
        self.preview(ok=False)
        self.git("config", "remote.origin.pushurl", url)
        self.assertEqual(self.preview()["extra"]["publishScan"]["origin"], url)
        self.git("config", "url.https://redirect.invalid/.insteadOf", url)
        self.preview(ok=False)
        self.git("config", "--unset", "url.https://redirect.invalid/.insteadOf")
        self.git("config", "--add", "remote.origin.url", url)
        self.preview(ok=False)
        self.git("config", "--replace-all", "remote.origin.url", "https://private@github.com/a/b.git")
        self.preview(ok=False)

    def test_publish_rejects_deleted_secret_and_reused_blob_in_merged_branch(self):
        self.prepare_flow()
        self.git("switch", "-qc", "topic")
        self.git("mv", "code", ".env.local")
        self.git("commit", "-qm", "old path")
        self.git("mv", ".env.local", "code")
        self.git("commit", "-qm", "restored")
        self.git("switch", "-q", "main")
        self.assertEqual(self.preview()["extra"]["publishScan"]["commits"], 1)
        self.git("merge", "--no-ff", "-qm", "merge", "topic")
        self.preview(ok=False)

    def test_publish_accepts_variable_references_in_history(self):
        self.prepare_flow()
        source = self.cwd / "module.py"
        source.write_text("token = response.json\npassword = user.password\napi_key = config_value\n")
        for ext in ("mts", "cts", "tsx", "mjs", "cjs"):
            (self.cwd / ("module." + ext)).write_text("const token = response.json\n")
        self.git("add", ".")
        self.git("commit", "-qam", "read credentials from config")
        self.assertEqual(self.preview()["extra"]["publishScan"]["commits"], 2)
        (self.cwd / "config.ini").write_bytes(source.read_bytes())
        self.git("add", "config.ini")
        self.git("commit", "-qm", "same content as config")
        self.git("rm", "-q", "config.ini")
        self.git("commit", "-qm", "remove config")
        self.preview(ok=False)

    def test_publish_counts_paths_without_raw_headers_across_chunks(self):
        guest = {}
        exec(SCRIPT.rsplit("\ntry:\n    response = main()", 1)[0], guest)
        scan = guest["historical_sources"]
        oid = b"b" * 40
        header = b":100644 100644 " + b"a" * 40 + b" " + oid + b" M\0"
        paths = b"module.cts\0"
        payload = (header + paths) * 2000
        budget = len(paths) * 2000
        self.assertEqual(scan(io.BytesIO(payload), budget), {oid})
        for raw, limit in [(payload, budget - 1), (payload[:-1], budget), (header, budget)]:
            with self.assertRaises(ValueError):
                scan(io.BytesIO(raw), limit)

    def test_publish_rejects_unquoted_config_credentials(self):
        self.prepare_flow()
        for path, data in [("app.yaml", "password: SuperSecret123"),
                           ("app.properties", "api_key=abcdef1234567890"),
                           ("settings.sh", "export token=SuperSecret123")]:
            with self.subTest(path=path):
                (self.cwd / path).write_text(data)
                self.git("add", path)
                self.git("commit", "-qm", "config")
                self.preview(ok=False)
                self.git("reset", "--hard", "HEAD~1")

    def test_publish_rejects_historical_tokens_and_commit_messages_without_echo(self):
        self.prepare_flow()
        for secret in ["ghp_" + "a" * 32, "-----BEGIN OPENSSH PRIVATE KEY-----",
                       "API_KEY='not-a-real-key'", "token=example-not-a-real-key", "sk-proj-" + "b" * 30]:
            with self.subTest(secret=secret):
                self.code.write_text(secret)
                self.git("commit", "-qam", "upload")
                self.code.write_text("base")
                self.git("commit", "-qam", "remove")
                self.preview(ok=False)
                self.git("reset", "--hard", "HEAD~2")
        secret = "github_pat_" + "X" * 30
        self.git("commit", "--allow-empty", "-qm", secret)
        payload = dict(kind="publish_preview", version=self.action("inspect")["version"])
        response = subprocess.check_output(["python3", "-I", "-c", SCRIPT], cwd=self.cwd,
                                           env=self.env, input=json.dumps(payload) + "\n", text=True)
        self.assertFalse(json.loads(response)["ok"])
        self.assertNotIn(secret, response)

    def test_publish_rejects_incomplete_history(self):
        self.prepare_flow()
        self.git("commit", "-qm", "next", "--allow-empty")
        self.git("replace", "HEAD", "HEAD~")
        self.preview(ok=False)
        self.git("replace", "-d", "HEAD")
        (self.cwd / ".git/shallow").write_text(self.git("rev-parse", "HEAD") + "\n")
        self.preview(ok=False)

    def test_publish_refuses_to_replace_another_upstream(self):
        self.prepare_flow()
        self.git("remote", "add", "origin", "https://github.com/Org/Project.git")
        self.git("config", "branch.main.remote", "other")
        self.git("config", "branch.main.merge", "refs/heads/main")
        self.preview(ok=False)
        self.assertEqual(self.git("config", "branch.main.remote"), "other")
        self.git("config", "branch.main.remote", "origin")
        self.git("config", "branch.main.merge", "refs/heads/dev")
        self.preview(ok=False)
        self.git("config", "branch.main.merge", "refs/heads/main")
        self.assertEqual(self.preview()["extra"]["publishScan"]["commits"], 1)

    def test_stash_round_trip(self):
        self.prepare_flow()
        self.code.write_text("new")
        self.git("add", "code")
        self.code.write_text("later")
        (self.cwd/"other").write_text("other")
        sha = self.advanced("stash_save")["extra"]["stashes"][0]
        self.assertFalse(self.git("status", "--porcelain"))
        self.advanced("stash_apply", sha=sha)
        self.assertEqual(self.git("show", ":code"), "new")
        self.assertEqual(self.code.read_text(), "later")
        self.assertEqual((self.cwd/"other").read_text(), "other")
        self.assertFalse(self.advanced("stash_drop", sha=sha)["extra"]["stashes"])

    def test_stash_staged_deletion(self):
        self.prepare_flow()
        self.git("rm", "-q", "code")
        view = self.advanced("stash_save")
        self.assertEqual(self.code.read_text(), "base")
        self.assertEqual(len(view["extra"]["stashes"]), 1)
        self.advanced("stash_apply", sha=view["extra"]["stashes"][0])
        self.assertFalse(self.code.exists())
        self.assertEqual(self.git("diff", "--cached", "--name-only"), "code")

    def test_duplicate_request(self):
        self.prepare_flow()
        self.code.write_text("new")
        data = dict(version=self.action("inspect")["version"], op="stash_save", request_id="a"*36)
        self.action("advanced", **data)
        self.action("advanced", ok=False, **data)
        self.assertEqual(len(self.action("inspect")["extra"]["history"]), 1)

    def exercise_conflict(self, mode):
        self.prepare_flow()
        self.git("switch", "-qc", "topic")
        self.code.write_text("topic")
        self.git("commit", "-qam", "topic")
        self.git("switch", "-q", "main")
        self.code.write_text("main")
        self.git("commit", "-qam", "main")
        self.advanced(mode, target="refs/heads/topic")
        self.advanced("flow_abort")
        self.assertEqual(self.git("branch", "--show-current"), "main")
        flow = self.advanced(mode, target="refs/heads/topic")["extra"]["flow"]
        self.assertEqual(set(flow["texts"].values()), {"base", "topic", "main"})
        self.advanced("flow_resolve", path="code", choice="manual", text="combined")
        self.assertEqual(self.advanced("flow_continue")["extra"]["flow"]["phase"], "ready")
        self.advanced("flow_apply", ok=False, approve=False)
        self.assertEqual(self.code.read_text(), "main")
        self.advanced("flow_apply")
        self.assertEqual(self.code.read_text(), "combined")
        self.assertEqual(len(self.git("show", "-s", "--format=%P").split()), 2 if mode == "flow_merge" else 1)

    def test_interactive_merge(self):
        self.exercise_conflict("flow_merge")

    def test_interactive_rebase(self):
        self.exercise_conflict("flow_rebase")

    def test_switch_merge_and_conflict_preserve_history(self):
        path = self.cwd / "base"
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Tester")
        self.git("config", "user.email", "test@example.invalid")

        def commit(filename, text):
            (self.cwd / filename).write_text(text)
            self.git("add", "--", filename)
            self.git("commit", "-qm", text)
            return self.git("rev-parse", "HEAD")

        def change(kind, target, ok=True, approve=True):
            return self.action(kind, version=self.action("inspect")["version"],
                               target=target, name="", email="", ok=ok, approve=approve)

        base = commit("base", "original")
        change("create", "topic", approve=False, ok=False)
        self.assertEqual(self.git("branch", "--show-current"), "main")
        change("create", "topic")
        topic = commit("base", "change")
        path.write_text("dirty")
        change("switch", "refs/heads/main", ok=False)
        self.assertEqual(path.read_text(), "dirty")
        path.write_text("change")
        change("switch", "refs/heads/main")
        self.assertEqual(path.read_text(), "original")
        main = commit("extra", "new")
        view = change("merge", "refs/heads/topic")
        self.assertEqual(self.git("show", "-s", "--format=%P", view["head"]), main + " " + topic)
        self.assertEqual(path.read_text(), "change")
        self.git("switch", "-qc", "conflict", base)
        commit("base", "other")
        change("switch", "refs/heads/main")
        change("merge", "refs/heads/conflict", ok=False)
        self.assertEqual(self.git("rev-parse", "HEAD"), view["head"])
        self.assertFalse((self.cwd / ".git/MERGE_HEAD").exists())
        self.assertFalse(self.git("status", "--porcelain"))

    def test_merge_unrelated_histories_preserves_both_trees(self):
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Tester")
        self.git("config", "user.email", "test@example.invalid")
        (self.cwd / "local.txt").write_text("local")
        self.git("add", "local.txt")
        self.git("commit", "-qm", "local root")
        self.git("switch", "-q", "--orphan", "remote-root")
        self.git("clean", "-q", "-fd")
        (self.cwd / "remote.txt").write_text("remote")
        self.git("add", "remote.txt")
        self.git("commit", "-qm", "remote root")
        remote = self.git("rev-parse", "HEAD")
        self.git("switch", "-q", "main")
        view = self.action("merge", target="refs/heads/remote-root", version=self.action("inspect")["version"],
                           name="Tester", email="test@example.invalid")
        self.assertEqual(self.git("show", "-s", "--format=%P", view["head"]),
                         f"{self.git('rev-parse', 'HEAD^1')} {remote}")
        self.assertEqual((self.cwd / "local.txt").read_text(), "local")
        self.assertEqual((self.cwd / "remote.txt").read_text(), "remote")

    def test_stale_branch_ignored_files_and_unsafe_names(self):
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Tester")
        self.git("config", "user.email", "test@example.invalid")
        (self.cwd / ".gitignore").write_text("local\n")
        self.git("add", ".gitignore")
        self.git("commit", "-qm", "first")
        self.git("switch", "-qc", "other")
        (self.cwd / "local").write_text("tracked")
        self.git("add", "-f", "local")
        self.git("commit", "-qm", "track")
        self.git("switch", "-q", "main")
        (self.cwd / "local").write_text("private")
        view = self.action("inspect")
        self.action("switch", target="refs/heads/other", version=view["version"], ok=False)
        self.assertEqual((self.cwd / "local").read_text(), "private")
        self.action("create", target="--detach", version=view["version"], ok=False)
        self.git("branch", "later")
        self.action("switch", target="refs/heads/later", version=view["version"], ok=False)
        self.assertEqual(self.git("branch", "--show-current"), "main")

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
        (self.cwd / "identical").write_text("same")
        self.git("add", "tracked", "identical")
        self.git("-c", "user.name=Dev", "-c", "user.email=a@b.invalid", "commit", "-qm", "first")
        sha = self.git("rev-parse", "HEAD")
        self.git("tag", "v1")
        self.git("branch", "topic")
        with tempfile.NamedTemporaryFile(dir="/tmp", suffix=".bundle") as bundle:
            self.git("bundle", "create", bundle.name, "--branches", "--tags", "HEAD")
            (self.cwd / ".git").rename(self.root / "saved")
            (self.cwd / "tracked").write_text("local")
            source = dict(source=bundle.name, branch="main", remote="")
            def preview():
                result = subprocess.check_output(["python3", "-I", "-c", SCRIPT], cwd=self.cwd,
                    env=self.env, input=json.dumps(dict(kind="import", preview=True, **source)), text=True)
                return json.loads(result)
            plan = preview()
            self.assertIn("1 个跟踪文件", plan["message"])
            self.assertFalse((self.cwd / ".git").exists())
            self.action("import", ok=False, expected="stale", **source)
            view = self.action("import", expected=plan["preview"], **source)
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
