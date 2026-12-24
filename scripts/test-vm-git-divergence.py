#!/usr/bin/env python3
"""Exercise the VM Git update invariant with independent local and remote commits."""
from pathlib import Path
import subprocess
import tempfile


def git(*args: str, cwd: Path) -> str:
    result = subprocess.run(
        ["git", *args], cwd=cwd, check=True, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    return result.stdout.strip()


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="nonoclaw-git-divergence-") as raw:
        root = Path(raw)
        origin = root / "origin.git"
        git("init", "--bare", str(origin), cwd=root)
        seed = root / "seed"
        git("clone", str(origin), str(seed), cwd=root)
        git("switch", "-c", "main", cwd=seed)
        git("config", "user.name", "NonoClaw test", cwd=seed)
        git("config", "user.email", "test@example.invalid", cwd=seed)
        (seed / "README.md").write_text("base\n")
        git("add", "README.md", cwd=seed)
        git("commit", "-m", "base", cwd=seed)
        git("push", "-u", "origin", "main", cwd=seed)

        vm = root / "vm"
        other = root / "other"
        for checkout in (vm, other):
            git("clone", "--branch", "main", str(origin), str(checkout), cwd=root)
            git("config", "user.name", "NonoClaw test", cwd=checkout)
            git("config", "user.email", "test@example.invalid", cwd=checkout)

        (vm / "vm.txt").write_text("VM commit\n")
        git("add", "vm.txt", cwd=vm)
        git("commit", "-m", "vm change", cwd=vm)
        (other / "remote.txt").write_text("remote commit\n")
        git("add", "remote.txt", cwd=other)
        git("commit", "-m", "remote change", cwd=other)
        git("push", "origin", "main", cwd=other)
        git("fetch", "origin", cwd=vm)

        counts = git("rev-list", "--left-right", "--count", "HEAD...origin/main", cwd=vm)
        assert counts == "1\t1", counts
        git("merge", "--no-edit", "origin/main", cwd=vm)
        assert git("rev-list", "--count", "HEAD", cwd=vm) == "4"
        assert (vm / "vm.txt").read_text() == "VM commit\n"
        assert (vm / "remote.txt").read_text() == "remote commit\n"
        print("PASS VM Git divergence scenario", counts)


if __name__ == "__main__":
    main()
