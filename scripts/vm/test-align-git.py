import json
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = (Path(__file__).resolve().parents[2] / "rust/crates/tools/src/vm/align_git.py").read_text()


class AlignTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.host = Path(temp.name) / "host"
        self.guest = Path(temp.name) / "guest"
        self.host.mkdir()
        self.guest.mkdir()
        self.git("init", "-qb", "main", host=True)
        for name in ["a", "b", "c"]:
            (self.host / name).write_text("base")
        self.git("add", ".", host=True)
        self.git("commit", "-qm", "base", host=True)
        self.base = self.git("rev-parse", "HEAD", host=True)

    def git(self, *args, host=False):
        return subprocess.check_output(["git", "-c", "user.name=Tester", "-c", "user.email=test@test",
                                        *args], cwd=self.host if host else self.guest).decode().strip()

    def align(self, ok=True, send_pack=True, history=b"HEAD\n", **args):
        payload = dict(branch="main", head=self.git("rev-parse", "HEAD", host=True),
                       origin="https://github.com/Org/Project.git")
        pack = subprocess.check_output(["git", "pack-objects", "--revs", "--stdout"], cwd=self.host,
                                       input=history) if send_pack else b""
        payload.update(bytes=len(pack))
        payload.update(args)
        result = json.loads(subprocess.check_output(["python3", "-I", "-c", SCRIPT], cwd=self.guest,
                                                   input=json.dumps(payload).encode() + b"\n" + pack))
        self.assertEqual(result["ok"], ok, result)
        return result

    def test_create_and_repeat(self):
        (self.guest / "a").write_text("unsaved")
        self.align(expected_head="", expected_branch="")
        self.assertEqual(self.git("rev-parse", "HEAD"), self.base)
        self.assertEqual(self.git("config", "remote.origin.url"), "https://github.com/Org/Project.git")
        self.assertFalse((self.guest / "b").exists())
        self.git("add", "a")
        self.assertNotIn("backup", self.align(send_pack=False))
        self.assertEqual(self.git("show", ":a"), "unsaved")

    def test_cursor_origin_is_local_only_and_provider_scoped(self):
        cursor = "https://origin.cursor.com/Org/Project.git"
        self.align(origin=cursor)
        self.assertEqual(self.git("remote", "get-url", "origin"), cursor)
        self.align(send_pack=False, origin=cursor.removesuffix(".git"))
        for other in ["https://github.com/Org/Project.git", cursor.lower(),
                      cursor.replace("https://", "https://token@"), cursor + "?secret",
                      cursor.replace("cursor.com/", "cursor.com.invalid/")]:
            self.align(ok=False, send_pack=False, origin=other)
        self.git("config", "remote.origin.pushurl", "git@github.com:Org/Project.git")
        self.align(ok=False, send_pack=False, origin=cursor)

    def test_only_clean_tracked_docs_can_seed_an_absent_directory(self):
        root = self.host / ".nonoclaw"
        docs = ["NONOCLAW.md", "artifacts/f1-add/plan.md"]
        for name in docs + ["local.md"]:
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"content\n\n")
        self.git("add", ".", host=True)
        self.git("commit", "-qm", "tracked docs", host=True)
        self.align(documents=docs)
        target = self.guest / ".nonoclaw"
        for name in docs:
            self.assertEqual((target / name).read_bytes(), b"content\n\n")
        self.assertFalse((target / "local.md").exists())
        (target / docs[0]).write_text("VM edit")
        (target / docs[1]).unlink()
        self.align(send_pack=False, documents=docs)
        self.assertEqual((target / docs[0]).read_text(), "VM edit")
        self.assertFalse((target / docs[1]).exists())

    def test_existing_repo_repairs_only_on_request_and_preserves_staging(self):
        root = self.host / ".nonoclaw"
        root.mkdir()
        (root / "NONOCLAW.md").write_text("original")
        self.git("add", ".", host=True)
        self.git("commit", "-qm", "docs", host=True)
        self.align()
        guest = self.guest / ".nonoclaw"
        self.align(send_pack=False)
        self.assertFalse(guest.exists())
        self.align(ok=False, send_pack=False, documents=["../private"])
        self.git("rm", "--cached", ".nonoclaw/NONOCLAW.md")
        self.align(send_pack=False, documents=["NONOCLAW.md"])
        self.assertFalse(guest.exists())
        self.git("restore", "--staged", ".nonoclaw")
        self.align(send_pack=False, documents=["NONOCLAW.md"])
        self.assertEqual((guest / "NONOCLAW.md").read_text(), "original")

    def test_incremental_pack_requires_previous_history(self):
        self.git("commit", "--allow-empty", "-qm", "next", host=True)
        self.align(ok=False, history=b"HEAD\n^HEAD~1\n")
        self.assertFalse((self.guest / ".git").exists())
        self.align(head=self.base, history=b"HEAD~1\n")
        self.align(history=b"HEAD\n^HEAD~1\n")
        self.assertEqual(self.git("rev-parse", "HEAD~1"), self.base)

    def test_staged_conflict_and_untracked(self):
        self.align()
        (self.host / "a").write_text("host")
        self.git("commit", "-qam", "host", host=True)
        for name in ("a", "b"):
            (self.guest / name).write_text("staged")
        self.git("add", "a", "b")
        self.git("rm", "-q", "c")
        (self.guest / "a").write_text("host")
        (self.guest / "b").write_text("unstaged")
        (self.guest / "other").write_text("untouched")
        before = (self.guest / ".git/index").read_bytes()
        result = self.align(expected_head=self.base, expected_branch="main")
        self.assertIn("1 个暂存冲突", result["message"])
        stamp = result["backup"]
        self.assertEqual((self.guest / ".git/nonoclaw-align" / stamp / "index").read_bytes(), before)
        self.assertEqual(self.git("show", ":a"), "host")
        self.assertEqual(self.git("show", ":b"), "staged")
        self.assertEqual(self.git("diff", "--cached", "--name-only"), "b\nc")
        self.assertEqual((self.guest / "b").read_text(), "unstaged")
        self.assertEqual((self.guest / "other").read_text(), "untouched")
        self.git("gc", "--prune=now")
        self.assertEqual(self.git("show", f"refs/nonoclaw/align/{stamp}/index:a"), "staged")

    def test_divergent_and_existing_target(self):
        self.align()
        self.git("commit", "--allow-empty", "-qm", "local")
        target = self.git("rev-parse", "main")
        self.git("switch", "-qc", "topic")
        self.git("commit", "--allow-empty", "-qm", "topic")
        topic = self.git("rev-parse", "HEAD")
        self.git("commit", "--allow-empty", "-qm", "remote", host=True)
        stamp = self.align()["backup"]
        self.assertEqual(self.git("symbolic-ref", "--short", "HEAD"), "main")
        self.assertEqual(self.git("rev-parse", "HEAD"), self.git("rev-parse", "HEAD", host=True))
        self.assertEqual(self.git("rev-parse", "topic"), topic)
        self.assertEqual(self.git("rev-parse", f"nonoclaw-backup/{stamp}/current"), topic)
        self.assertEqual(self.git("rev-parse", f"nonoclaw-backup/{stamp}/target"), target)

    def test_unborn_then_branch_only_with_hooks_disabled(self):
        self.git("init", "-qb", "unused")
        (self.guest / "extra").write_text("local")
        self.git("add", "extra")
        hook = self.guest / ".git/hooks/reference-transaction"
        hook.write_text("#!/bin/sh\ntouch called\nexit 1\n")
        hook.chmod(0o755)
        self.align(expected_branch="unused", expected_head="")
        self.assertEqual(self.git("show", ":extra"), "local")
        self.align(branch="topic", send_pack=False)
        self.assertEqual(self.git("symbolic-ref", "--short", "HEAD"), "topic")
        self.assertEqual(self.git("show", ":extra"), "local")
        self.assertFalse((self.guest / "called").exists())

    def test_reject_linked_metadata_and_unsupported_flags(self):
        self.align()
        index = self.guest / ".git/index"
        saved = self.host / "outside"
        index.rename(saved)
        index.symlink_to(saved)
        self.align(ok=False, branch="new")
        index.unlink()
        saved.rename(index)
        self.git("update-index", "--split-index")
        self.align(ok=False, branch="new")
        self.git("update-index", "--no-split-index")
        self.git("update-index", "--skip-worktree", "a")
        self.align(ok=False, branch="new")
        self.assertEqual(self.git("symbolic-ref", "--short", "HEAD"), "main")

    def test_reject_shallow_guest_and_unverified_remote_even_at_same_head(self):
        self.align()
        self.align(ok=False, origin=None, send_pack=False)
        (self.guest / ".git/shallow").write_text(self.base + "\n")
        result = self.align(ok=False, send_pack=False)
        self.assertIn("浅克隆", result["message"])
        self.assertEqual(self.git("rev-parse", "HEAD"), self.base)

    def test_empty_and_duplicate_guest_origins_block_alignment(self):
        self.align()
        self.git("config", "remote.origin.pushurl", "")
        self.align(ok=False)
        self.git("config", "--unset", "remote.origin.pushurl")
        self.git("config", "--add", "remote.origin.url", "")
        self.align(ok=False)
        self.git("config", "--replace-all", "remote.origin.url", "")
        self.align(ok=False)

    def test_refuse_mismatches_and_busy_state(self):
        self.align()
        self.git("commit", "--allow-empty", "-qm", "host", host=True)
        for args in [dict(origin="https://github.com/Other/Repo"), dict(expected_branch="topic"),
                     dict(expected_head=""), dict(send_pack=False), dict(bytes=1)]:
            self.align(ok=False, **args)
        for item in ("index.lock", "MERGE_HEAD", "nonoclaw-integration.json"):
            marker = self.guest / ".git" / item
            marker.touch()
            self.align(ok=False)
            self.assertTrue(marker.exists())
            marker.unlink()
        self.git("worktree", "add", "-q", "-b", "other", "../other")
        self.align(ok=False, branch="other")
        self.assertEqual(self.git("rev-parse", "main"), self.base)
        self.assertEqual(self.git("rev-parse", "other"), self.base)

    def test_failed_ref_transaction_keeps_head_and_index(self):
        self.align()
        self.git("add", "-u")
        before = (self.guest / ".git/index").read_bytes()
        self.git("branch", "topic")
        self.align(ok=False, branch="topic/child")
        self.assertEqual(self.git("symbolic-ref", "--short", "HEAD"), "main")
        self.assertEqual((self.guest / ".git/index").read_bytes(), before)
        for lock in ("HEAD.lock", "index.lock"):
            self.assertFalse((self.guest / ".git" / lock).exists())


if __name__ == "__main__":
    unittest.main()
