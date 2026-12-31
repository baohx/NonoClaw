"""Run the same stdin bridge as SSH against a temporary Linux workspace."""
import json
import subprocess
import tempfile
import unittest
from pathlib import Path


VM = Path(__file__).resolve().parents[2] / "rust/crates/tools/src/vm"
HELPER = (VM / "sync_guest.py").read_text().split("if __name__ ==")[0]
BRIDGE = (VM / "workspace.py").read_text()


class WorkspaceTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "sample"
        self.root.mkdir()
        self.script = HELPER + f"\nWORKSPACE = {temp.name!r}\n" + BRIDGE

    def call(self, op, relative, *, native=True, ok=True, **options):
        key = "base" if op in ("glob", "grep") else "path"
        body = dict(version=1, op=op, **{key: str(self.root / relative)}, **options)
        if native or op in ("write", "edit"):
            body.update(native=native, root=str(self.root), relative=relative, exclude=[".git"])
        result = subprocess.run(["python3", "-I", "-c", self.script], input=json.dumps(body),
                                text=True, capture_output=True, check=True, timeout=10)
        value = json.loads(result.stdout)
        self.assertEqual(value["ok"], ok, value.get("error"))
        return value

    def test_native_instructions_are_bounded_and_guest_only(self):
        config = self.root / ".nonoclaw"
        rules = config / "rules"
        rules.mkdir(parents=True)
        (config / "NONOCLAW.md").write_text("guest")
        (rules / "safe.md").write_text("abcdef")
        (rules / "link.md").symlink_to(config / "NONOCLAW.md")
        (config / "settings.json").write_text("private")
        result = self.call("instructions", "", limit=8)
        self.assertEqual(result["files"], {"NONOCLAW.md": "guest", "rules/safe.md": "abc"})
        (config / "SYSTEM.md").write_text("override")
        (config / "APPEND_SYSTEM.md").write_text("append")
        self.assertEqual(self.call("instructions", "", limit=0)["files"],
                         {"SYSTEM.md": "override", "APPEND_SYSTEM.md": "append"})
        for index in range(65):
            (rules / f"{index}.md").write_text("x")
        self.assertEqual(len(self.call("instructions", "", limit=512)["files"]), 66)
        self.call("instructions", "", native=False, limit=8, ok=False)

    def test_guest_only_files_and_stale_edits(self):
        relative = "src/文档.txt"
        path = self.root / relative
        self.call("write", relative, content="one\r\ntwo\r\n")
        path.chmod(0o755)
        snapshot = self.call("read", relative, snapshot=True)
        self.assertEqual(snapshot["raw"], "one\r\ntwo\r\n")
        self.call("edit", relative, line_index=0, new_string="first", expected_hash=snapshot["hash"])
        self.assertEqual(path.read_bytes(), b"first\r\ntwo\r\n")
        self.assertEqual(path.stat().st_mode & 0o777, 0o755)
        self.call("edit", relative, old_string="two", new_string="bad",
                  expected_hash=snapshot["hash"], ok=False)
        self.call("edit", relative, old_string="two", new_string="second")
        self.assertEqual(self.call("read", relative, offset=2)["data"], "     2\tsecond\n")
        self.call("write", relative, content="x" * 140000)
        self.assertEqual(path.stat().st_size, 140000)

    def test_search_is_project_relative_and_skips_secrets(self):
        for relative in ("src/a.txt", "src/sub/b.txt", "root.txt", ".git/config", "src/secrets.key",
                         "src/credentials.json", "src/.env.local", "src/.SSH/s", ".config/gcloud/s"):
            path = self.root / relative
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_text("--foo")
        (self.root / "symlink").symlink_to(self.root / "src/.env.local")
        for base, pattern, expected in [
            ("", "**/*", {"root.txt", "src/a.txt", "src/sub/b.txt"}),
            ("", "src/**/*.txt", {"src/a.txt", "src/sub/b.txt"}),
            ("src", "sub/*.txt", {"src/sub/b.txt"}),
        ]:
            found = self.call("glob", base, pattern=pattern)["paths"]
            self.assertEqual(set(found), {str(self.root / p) for p in expected})
        matches = self.call("grep", "src", args=["--glob=**/*", "-l"], pattern="--foo")["data"]
        self.assertEqual(set(matches.splitlines()), {str(self.root / p) for p in ("src/a.txt", "src/sub/b.txt")})

    def test_missing_paths_and_symlinks_fail(self):
        (self.root / "outside").symlink_to(self.root.parent)
        self.call("read", "missing", ok=False)
        self.call("glob", "missing", pattern="**/*", ok=False)
        self.call("write", "outside/leak", content="bad", ok=False)
        self.call("grep", "outside", args=[], pattern="a", ok=False)
        self.assertFalse((self.root.parent / "leak").exists())

    def test_hybrid_uses_host_baseline(self):
        created = self.call("write", "a", native=False, content="base", expected_hash=None)
        path = self.root / "a"
        self.assertEqual(self.call("read", "a", native=False)["data"], "     1\tbase\n")
        path.write_text("external change")
        self.call("write", "a", native=False, content="stale", expected_hash=created["hash"], ok=False)
        self.assertEqual(path.read_text(), "external change")


if __name__ == "__main__":
    unittest.main()
