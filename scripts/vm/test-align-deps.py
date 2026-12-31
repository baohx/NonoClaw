import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = (Path(__file__).resolve().parents[2] / "rust/crates/tools/src/vm/align_deps.py").read_text()


class Dependencies(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.home = Path(directory.name)
        self.project = self.home / "project"
        self.project.mkdir()
        self.bin = self.home / "bin"
        self.bin.mkdir()
        self.env = dict(HOME=str(self.home), PATH=str(self.bin))

    def align(self, success=True, manual=False):
        output = subprocess.check_output([sys.executable, "-I", "-c", SCRIPT], cwd=self.project,
                                         env=self.env, input=json.dumps(dict(manual=manual)), text=True)
        result = json.loads(output)
        self.assertIs(result["ok"], success, result)
        return result["message"]

    def npm(self, path):
        path.mkdir(parents=True, exist_ok=True)
        (path / "package.json").write_text('{"name":"app","version":"1.0.0"}')
        (path / "package-lock.json").write_text('{"lockfileVersion":3,"packages":{"":{}}}')
        return path / "node_modules"

    def tool(self, name, content):
        binary = self.bin / name
        binary.write_text("#!/bin/sh\nset -eu\n" + content)
        binary.chmod(0o755)

    @unittest.skipUnless(shutil.which("npm"), "npm required")
    def test_real_npm_local_link_scripts_disabled_and_idempotent(self):
        folder = self.project / "frontend"
        modules = self.npm(folder)
        helper = folder / "desktop/temp-cleanup"
        helper.mkdir(parents=True)
        (helper / "package.json").write_text('{"name":"helper","version":"1.0.0"}')
        manifest = dict(name="frontend", version="1.0.0",
                        dependencies=dict(helper="file:desktop/temp-cleanup"),
                        scripts=dict(install=f"touch {self.home}/ran"))
        (folder / "package.json").write_text(json.dumps(manifest))
        self.env["PATH"] = os.environ["PATH"]
        subprocess.check_call(["npm", "install", "--offline", "--ignore-scripts", "--no-fund",
                               "--package-lock-only", "--no-audit"], cwd=folder, env=self.env)
        (folder / ".npmrc").write_text("ignore-scripts=false\n")
        self.align()
        self.assertFalse((self.home / "ran").exists())
        self.assertEqual((modules / "helper").resolve(), helper)
        initial = modules.stat().st_ino
        self.align(manual=True)
        self.assertEqual(initial, modules.stat().st_ino)
        (modules / "helper").unlink()
        self.align()
        self.assertEqual((modules / "helper").resolve(), helper)
        current = modules.stat().st_ino
        lock = folder / "package-lock.json"
        lock.write_text(lock.read_text() + "\n")
        self.align()
        self.assertNotEqual(current, modules.stat().st_ino)

    def test_error_preserves_old_install_and_redacts_output(self):
        modules = self.npm(self.project)
        modules.mkdir()
        (modules / "important").write_text("old")
        self.assertIn("npm", self.align(False))
        self.tool("npm", 'echo sensitive >&2; echo sensitive; exit 1')
        self.assertNotIn("sensitive", self.align(False))
        self.assertEqual((modules / "important").read_text(), "old")
        self.assertFalse(list(self.home.glob(".nc-deps-*")))

    def test_reject_install_if_lock_changed_while_running(self):
        modules = self.npm(self.project)
        modules.mkdir()
        (modules / "old").touch()
        self.tool("npm", 'echo >> "$HOME/project/package-lock.json"')
        self.align(False)
        self.assertTrue((modules / "old").exists())

    def test_exclusions_and_symlinks(self):
        for name in (".git", ".nonoclaw", "target", "release", "node_modules", ".cache", "coverage", ".next", ".code-review-graph"):
            self.npm(self.project / name / "module")
        other = self.home / "outside"
        self.npm(other)
        (self.project / "other").symlink_to(other)
        (self.project / "package-lock.json").write_text("{}")
        self.align()
        folder = self.project / "frontend"
        modules = self.npm(folder)
        modules.symlink_to(other)
        self.tool("npm", 'echo ran > "$HOME/ran"')
        self.align(False)
        self.assertFalse((self.home / "ran").exists())
        self.assertTrue(modules.is_symlink())
        modules.unlink()
        manifest = folder / "package.json"
        manifest.unlink()
        manifest.symlink_to(other / "package.json")
        self.align(False)
        self.assertFalse((self.home / "ran").exists())

    def cargo(self, script, *members):
        root = self.project / "rust"
        metadata = dict(workspace_root=str(root),
                        packages=[dict(manifest_path=str(root / m / "Cargo.toml")) for m in members])
        self.tool("cargo", f"""if [ "$1" = metadata ]; then
  echo '{json.dumps(metadata)}'
  exit 0
fi
{script}""")

    def test_cargo_rejects_non_regular_manifest_before_metadata(self):
        (self.project / "Cargo.lock").write_text("version = 4\n")
        os.mkfifo(self.project / "Cargo.toml")
        self.tool("cargo", 'echo ran > "$HOME/ran"')
        self.assertIn("普通文件", self.align(False))
        self.assertFalse((self.home / "ran").exists())

    def test_cargo_reachable_manifests_only(self):
        root = self.project / "rust"
        other = root / "release/member"
        other.mkdir(parents=True)
        (root / "Cargo.lock").write_text("version = 4\n")
        manifest = root / "Cargo.toml"
        manifest.write_text('[workspace]\nmembers = ["release/member"]\n')
        (other / "Cargo.toml").write_text('[dependencies]\nlib = {registry = "private"}\n')
        self.cargo('echo ran > "$HOME/ran"', "release/member")
        self.assertIn("排除目录", self.align(False))
        self.cargo('echo ran > "$HOME/ran"')
        manifest.write_text('[dependencies]\nlib = {path = "release/member"}\n')
        self.assertIn("排除目录", self.align(False))
        other.rename(root / "fixture")
        manifest.write_text('[dependencies]\nlib = {path = "fixture"}\n')
        self.assertIn("自定义源", self.align(False))
        self.assertFalse((self.home / "ran").exists())
        (root / "fixture/Cargo.toml").write_text('[dependencies]\nlib = {workspace = true}\n')
        self.assertIn("跨工作区", self.align(False))
        self.assertFalse((self.home / "ran").exists())
        manifest.write_text('[workspace]\nexclude = ["fixture"]\n')
        self.align()
        self.assertTrue((self.home / "ran").exists())

    def test_unlocked_sources_never_reach_cargo(self):
        root = self.project / "rust"
        member = root / "member"
        member.mkdir(parents=True)
        (root / "Cargo.lock").write_text("version = 4\n")
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["member"]\n')
        self.cargo('echo ran > "$HOME/ran"', "member")
        for section in ("workspace.dependencies", "target.unix.build-dependencies",
                        "dev-dependencies", "patch.crates-io", "replace"):
            (member / "Cargo.toml").write_text(
                f'[{section}]\nlib = {{git = "https://example.invalid/unlocked.git"}}\n')
            self.assertIn("自定义源", self.align(False))
        (member / "Cargo.toml").write_text('[dependencies]\nlib = {registry = "private"}\n')
        self.assertIn("自定义源", self.align(False))
        self.assertFalse((self.home / "ran").exists())

    def test_cargo_fetch_locked_without_build_on_change_only(self):
        root = self.project / "rust"
        root.mkdir()
        lock = root / "Cargo.lock"
        lock.write_text("version = 4\n")
        (root / "Cargo.toml").write_text("[workspace]\n")
        self.assertIn("cargo", self.align(False))
        self.cargo("""
case "$*" in
  *--offline) /usr/bin/cmp -s "$HOME/project/rust/Cargo.lock" "$HOME/cache" ;;
  *) echo "$PWD $*" >> "$HOME/log"; /bin/cp "$HOME/project/rust/Cargo.lock" "$HOME/cache" ;;
esac""")
        self.align()
        self.align()
        log = self.home / "log"
        line, = log.read_text().splitlines()
        self.assertIn(" fetch --locked --manifest-path " + str(root / "Cargo.toml"), line)
        self.assertFalse(line.startswith(str(self.project)))
        lock.write_text("version = 4\n# change\n")
        self.align()
        self.assertEqual(len(log.read_text().splitlines()), 2)
        (self.home / "cache").unlink()
        self.align()
        self.assertEqual(len(log.read_text().splitlines()), 3)
        lock.write_text('[[package]]\nsource = "git+https://example.invalid"\n')
        self.align(False)
        self.assertEqual(len(log.read_text().splitlines()), 3)


if __name__ == "__main__":
    unittest.main()
