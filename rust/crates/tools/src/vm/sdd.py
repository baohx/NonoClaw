"""SDD file transaction. Only fixed filenames under the project specs directory."""
import fcntl
import json
import os
import re
import secrets
import stat
import sys

DOCS = ("spec", "design", "tasks", "acceptance")
STATE = "nonoclaw.json"
READ = os.O_RDONLY | os.O_NOFOLLOW
DIR = READ | os.O_DIRECTORY


def read(parent, name, limit):
    fd = os.open(name, READ | os.O_NONBLOCK, dir_fd=parent)
    with os.fdopen(fd, "rb") as file:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError("规格目录含不安全的文件")
        data = file.read(limit + 1)
        if len(data) > limit:
            raise ValueError("规格文档过大，请拆分需求")
        return data.decode("utf-8")


def write(parent, name, content):
    tmp = ".sdd-" + secrets.token_hex(16)
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644, dir_fd=parent)
    try:
        with os.fdopen(fd, "wb") as file:
            file.write(content.encode())
            file.flush()
            os.fsync(fd)
        os.replace(tmp, name, src_dir_fd=parent, dst_dir_fd=parent)
        os.fsync(parent)
    finally:
        try:
            os.unlink(tmp, dir_fd=parent)
        except FileNotFoundError:
            pass


def run():
    root = sys.argv[1]
    if os.path.realpath(root) != root:
        raise ValueError("工作区路径异常")
    project = os.open(root, DIR)
    fcntl.flock(project, fcntl.LOCK_EX)
    try:
        specs = os.open("specs", DIR, dir_fd=project)
    except FileNotFoundError:
        specs = None
    docs = {}
    state = None
    original = None
    if specs is not None:
        try:
            original = read(specs, STATE, 256 * 1024)
        except FileNotFoundError:
            pass
        if original is not None:
            state = json.loads(original)
            if not isinstance(state, dict) or state.get("format") != 1:
                raise ValueError("无法识别 specs/nonoclaw.json")
            size = 0
            for item in state["items"]:
                key = item["id"]
                if not re.fullmatch(r"F[0-9]{3}", key) or key in docs:
                    raise ValueError("需求编号异常")
                folder = os.open(key, DIR, dir_fd=specs)
                docs[key] = {d: read(folder, d + ".md", 128 * 1024) for d in DOCS}
                os.close(folder)
                size += sum(len(t.encode()) for t in docs[key].values())
                if size > 4 * 1024 * 1024:
                    raise ValueError("规格总量超出 4 MiB，请归档旧需求")
    print(json.dumps({"state": state, "docs": docs}, ensure_ascii=False), flush=True)
    line = sys.stdin.buffer.readline()
    if not line:
        return
    change = json.loads(line)
    if specs is None:
        os.mkdir("specs", dir_fd=project)
        specs = os.open("specs", DIR, dir_fd=project)
    try:
        current = read(specs, STATE, 256 * 1024)
    except FileNotFoundError:
        current = None
    if current != original:
        raise ValueError("规格状态已变化，请刷新")
    if change["init"]:
        for name, body in (("architecture.md", "# 系统架构\n"), ("principles.md", "# 开发原则\n")):
            try:
                fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644, dir_fd=specs)
            except FileExistsError:
                continue
            with os.fdopen(fd, "wb") as file:
                file.write(body.encode())
    key = change["state"]["active"]
    if change["new"]:
        try:
            os.mkdir(key, dir_fd=specs)
        except FileExistsError:
            raise ValueError(f"specs/{key} 已存在，请先核对已有目录")
    if change["files"]:
        folder = os.open(key, DIR, dir_fd=specs)
        for doc, text in change["files"].items():
            if not change["new"] and read(folder, doc + ".md", 128 * 1024) != docs[key][doc]:
                raise ValueError("规格文件已变化，请刷新")
            write(folder, doc + ".md", text)
        os.close(folder)
    write(specs, STATE, json.dumps(change["state"], indent=2, ensure_ascii=False) + "\n")
    print('{"ok": true}', flush=True)


try:
    run()
except (OSError, KeyError, TypeError, ValueError) as exc:
    message = str(exc) if type(exc) is ValueError else "请检查规格文件的格式、路径、权限或已有同名目录"
    print(json.dumps({"error": message}))
