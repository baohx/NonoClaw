"""Line-oriented workspace bridge. Embedded by the host and run via python3 -c."""
import base64
import ctypes
import hashlib
import fcntl
import json
import os
import stat
import sys
import uuid
from contextlib import ExitStack, contextmanager

WORKSPACE = "/workspace"


def check(condition, reason):
    if not condition:
        raise ValueError(reason)


@contextmanager
def directory(name, parent=None, create=False):
    fresh = False
    if create:
        try:
            os.mkdir(name, dir_fd=parent)
            fresh = True
        except FileExistsError:
            pass
    fd = os.open(name, os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
    try:
        yield fd, fresh
    finally:
        os.close(fd)


def version(parent, name, with_data=False):
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    with os.fdopen(fd, "rb") as stream:
        before = os.fstat(fd)
        check(stat.S_ISREG(before.st_mode), "not a regular file")
        digest = hashlib.sha256()
        data = bytearray()
        for block in iter(lambda: stream.read(256 * 1024), b""):
            digest.update(block)
            if with_data:
                data.extend(block)
        after = os.fstat(fd)
        check(before.st_ctime_ns == after.st_ctime_ns and
              os.path.samestat(after, os.stat(name, dir_fd=parent, follow_symlinks=False)),
              "file changed during read")
        return digest.hexdigest(), data, before.st_mode & 0o777


def scan(root, exclude, fresh):
    files = {}
    blocked = []
    executable = []

    def visit(parent, prefix):
        with os.scandir(parent) as entries:
            for item in entries:
                name = item.name
                if name in exclude or name.startswith(".nonoclaw-sync-"):
                    continue
                path = prefix + name
                path.encode("utf8")  # Fail on non-UTF8 instead of reporting a deletion.
                mode = os.stat(name, dir_fd=parent, follow_symlinks=False).st_mode
                if stat.S_ISDIR(mode):
                    with directory(name, parent) as (child, _):
                        visit(child, path + "/")
                elif stat.S_ISREG(mode):
                    files[path] = version(parent, name)[0]
                    if mode & stat.S_IXUSR:
                        executable.append(path)
                else:
                    blocked.append(path)

    fcntl.flock(root, fcntl.LOCK_SH | fcntl.LOCK_NB)
    busy = any(os.path.lexists(f"/proc/self/fd/{root}/.git/{name}") for name in
               ("index.lock", "MERGE_HEAD", "rebase-apply", "rebase-merge", "CHERRY_PICK_HEAD", "REVERT_HEAD"))
    check(not busy, "Git operation in progress, sync paused")
    visit(root, "")
    return dict(files=files, blocked=blocked, fresh=fresh, executable=executable)


def exchange(left, src, right, dst):
    # Linux RENAME_EXCHANGE preserves the exact displaced inode for verification.
    rename = ctypes.CDLL(None, use_errno=True).renameat2
    if rename(left, os.fsencode(src), right, os.fsencode(dst), 2) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def apply(workspace, parent, name, req):
    expected = req["expected"]
    deleting = req["data"] is None
    stage = ".nonoclaw-sync-" + uuid.uuid4().hex
    remove_stage = False
    try:
        if not deleting:
            data = base64.b64decode(req["data"], validate=True)
            fd = os.open(stage, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=workspace)
            remove_stage = True
            with os.fdopen(fd, "wb") as stream:
                stream.write(data)
                stream.flush()
                os.fchmod(fd, (req["mode"] & 0o777) | 0o600)
                os.fsync(fd)
        if expected is None:
            check(not deleting, "missing expected deletion hash")
            # Atomic no-clobber create, including if a symlink just appeared.
            os.link(stage, name, src_dir_fd=workspace, dst_dir_fd=parent, follow_symlinks=False)
            return {}
        check(version(parent, name)[0] == expected, "guest file changed before apply")
        if deleting:
            os.rename(name, stage, src_dir_fd=parent, dst_dir_fd=workspace)
        else:
            exchange(workspace, stage, parent, name)
        remove_stage = False
        try:
            check(version(workspace, stage)[0] == expected, "guest file changed during apply")
        except Exception as error:
            # Leave the displaced version outside the synchronized tree. Never
            # overwrite a third edit while attempting to roll back.
            raise RuntimeError(f"concurrent guest edit retained at {WORKSPACE}/{stage}") from error
        remove_stage = True
        return {}
    finally:
        if remove_stage:
            os.unlink(stage, dir_fd=workspace)


def request(req):
    root = req["root"]
    check(os.path.dirname(root) == WORKSPACE and os.path.basename(root) not in ("", ".", ".."),
          "invalid workspace root")
    with open("/proc/self/mountinfo", "rb") as mounts:
        for row in mounts:
            mount = row.split()[4]
            check(mount != os.fsencode(WORKSPACE) and not mount.startswith(os.fsencode(WORKSPACE + "/")),
                  "isolated sync refused on mounted workspace")
    exclude = set(req["exclude"])
    op = req["op"]
    initialize = op == "scan" and req.get("init", False)
    with directory(WORKSPACE, create=initialize) as (workspace, _), \
            directory(os.path.basename(root), workspace, create=initialize) as (project, fresh):
        if op == "scan":
            return scan(project, exclude, fresh)
        if op == "batch":
            for item in req["items"]:
                check(item["op"] == "apply", "unexpected batch operation")
                file_request(project, workspace, exclude, item)
            return {}
        return file_request(project, workspace, exclude, req)


def file_request(project, workspace, exclude, req):
    op = req["op"]
    parts = req["path"].split("/")
    check(all(p not in ("", ".", "..") and p not in exclude and
              not p.startswith(".nonoclaw-sync-") for p in parts), "invalid path")
    with ExitStack() as dirs:
        parent = project
        for component in parts[:-1]:
            create = op == "apply" and req["expected"] is None
            parent, _ = dirs.enter_context(directory(component, parent, create))
        if op == "get":
            digest, data, mode = version(parent, parts[-1], True)
            check(digest == req["expected"], "guest file changed before download")
            return dict(data=base64.b64encode(data).decode("ascii"), mode=mode)
        check(op == "apply", "unknown operation")
        return apply(workspace, parent, parts[-1], req)


if __name__ == "__main__":
    for line in sys.stdin:
        print(json.dumps(request(json.loads(line))), flush=True)
