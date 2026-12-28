"""Native UI file tree and editor. Never send file contents to the host."""
import json
import os
import pathlib
import subprocess
import sys

root, target, skip, max_depth, limit = json.loads(sys.argv[1])
root = pathlib.Path(root)
if root.resolve(strict=True) != root or not root.is_dir():
    sys.exit(1)
entries = []


def walk(parent, depth):
    if depth >= max_depth or len(entries) >= limit:
        return
    with os.scandir(parent) as scan:
        items = sorted(scan, key=lambda e: (not e.is_dir(follow_symlinks=False), e.name.lower()))
    for item in items:
        if len(entries) >= limit:
            break
        if item.name.startswith(".") and item.name != ".nonoclaw":
            continue
        directory = item.is_dir(follow_symlinks=False)
        if directory and item.name in skip or not (directory or item.is_file(follow_symlinks=False)):
            continue
        if os.fsencode(item.name).decode(errors="ignore") != item.name:
            continue
        path = pathlib.Path(item.path)
        entries.append(dict(name=item.name, path=str(path.relative_to(root)),
                            is_dir=directory, depth=depth))
        if directory:
            walk(path, depth + 1)


if target is None:
    walk(root, 0)
    print(json.dumps(entries))
else:
    path = root / target
    if (not path.is_relative_to(root) or ".." in path.parts or ".git" in path.parts
            or path.resolve(strict=True) != path or not (path.is_file() or path.is_dir())):
        sys.exit(2)
    if path.is_dir():
        walk(path, len(path.relative_to(root).parts))
        print(json.dumps(entries))
        sys.exit(0)
    # No desktop file handlers: an untrusted checkout may contain launchers.
    subprocess.Popen(["xfce4-terminal", "--disable-server", "-x", "nano", "--ignorercfiles", "--", str(path)],
                     cwd=root, env=dict(os.environ, DISPLAY=":99"), start_new_session=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
