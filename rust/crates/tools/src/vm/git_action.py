"""Executed inside the guest, following git_import.py. JSON over pinned SSH."""
import hashlib
import json
import sys
from pathlib import Path


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def git(*args, optional=False, timeout=25, error="Git 操作失败，请检查 VM 仓库状态"):
    result = subprocess.run(
        ["git", "--no-pager", "--no-optional-locks", "--literal-pathspecs",
         "-c", "core.fsmonitor=false", "-c", "http.followRedirects=false", *args],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        timeout=timeout)
    if optional and result.returncode == 1:
        return ""
    require(result.returncode == 0, error)
    return result.stdout.decode().rstrip("\n")


def fingerprint(path):
    target = Path(path)
    require(not target.is_symlink() and target.resolve() == Path.cwd() / target,
            "暂不支持符号链接，请在 VM 中核对文件")
    if not target.exists():
        return None
    require(target.is_file(), "暂不支持子模块或目录，请在 VM 中检查")
    with target.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inspect_repo():
    require(Path(".git").is_dir() and not Path(".git").is_symlink()
            and git("rev-parse", "--show-toplevel") == os.getcwd()
            and git("rev-parse", "--absolute-git-dir") == os.path.join(os.getcwd(), ".git"),
            "只支持当前 VM 项目根目录的独立仓库")
    require(not any(Path(".git", name).exists() for name in
                    ("MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-apply",
                     "rebase-merge", "sequencer", "BISECT_LOG")),
            "请先在 VM 中完成合并、变基或其他进行中的 Git 操作")
    branch = git("symbolic-ref", "--quiet", "HEAD", optional=True)
    require(branch.startswith("refs/heads/"), "请先在 VM 检出本地分支")
    head = git("rev-parse", "--verify", "--quiet", "HEAD", optional=True)
    status = git("status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all",
                 "--ignore-submodules=none")
    files, hashes = [], {}
    for item in status.split("\0"):
        if not item:
            continue
        require(len(files) < 5000 and item[:2] not in ("UU", "AA", "DD", "AU", "UA", "DU", "UD"),
                "文件过多或存在未解决的合并冲突，请在 VM 中检查")
        path = item[3:]
        files.append(dict(path=path, x=item[0], y=item[1]))
        hashes[path] = fingerprint(path)
    remote = ""
    if "origin" in git("remote").splitlines():
        remote = git("remote", "get-url", "--push", "--all", "origin")
        try:
            validate_remote(remote)
        except ValueError:
            remote = "不支持的 origin 地址"
    view = dict(files=files, branch=branch[11:], head=head, remote=remote,
                name=git("config", "--get", "user.name", optional=True),
                email=git("config", "--get", "user.email", optional=True))
    index = git("ls-files", "-v", "--stage", "-z")
    modes = {p: os.stat(p).st_mode & stat.S_IXUSR for p, h in hashes.items() if h is not None}
    stamp = [os.stat(".git").st_ino, view, hashes, modes, index]
    view["version"] = hashlib.sha256(json.dumps(stamp).encode()).hexdigest()
    return view, hashes


def verify_index(paths):
    # Porcelain may hide differences under assume-unchanged or skip-worktree.
    entries = {}
    for row in git("ls-files", "-v", "--stage", "-z").split("\0"):
        if row:
            fields, path = row.split("\t", 1)
            entries[path] = fields.split()
    for path in paths:
        if path not in entries:
            require(not os.path.lexists(path), "已暂存删除的文件重新出现，请重新检查")
            continue
        flag, mode, oid, stage = entries[path]
        require(flag == "H" and stage == "0" and mode in ("100644", "100755"),
                "暂存文件含特殊索引标记或类型，请在 VM 中检查")
        require(os.path.isfile(path) and not os.path.islink(path)
                and bool(os.stat(path).st_mode & stat.S_IXUSR) == (mode == "100755")
                and git("hash-object", "--no-filters", "--", path) == oid,
                "暂存内容或执行权限与工作文件不同，请重新暂存或检查 Git 过滤器")


def publish_commit(action, view):
    message = action["message"].strip()
    require(message and len(message) <= 4096, "请填写提交说明，最多 4096 字")
    identity = []
    for key in ("name", "email"):
        value = action[key].strip() or view[key]
        require(value and len(value) <= 256 and not any(c in value for c in "\n\r<>\0"),
                "请填写有效的作者姓名和邮箱")
        identity += ["-c", "user." + key + "=" + value]
    tree = git("write-tree")
    require(inspect_repo()[0]["version"] == view["version"], "提交前仓库已变化，请重新检查")
    git(*identity, "commit", "-m", message, timeout=90,
        error="提交失败，请检查 VM 的提交钩子、签名配置和作者信息")
    sha = git("rev-parse", "HEAD")
    require(git("show", "-s", "--no-show-signature", "--format=%T:%P", sha) == tree + ":" + view["head"],
            "提交已执行，但钩子或并发操作改变了结果，请检查历史，勿重复提交")
    return "已提交 " + sha


def push(view):
    sha = view["head"]
    require(sha and view["remote"], "请先提交并配置 origin")
    remote = validate_remote(view["remote"])
    ref = "refs/heads/" + view["branch"]
    require(git("remote", "get-url", "--all", "origin") == remote
            and git("config", "--bool", "--get", "remote.origin.mirror", optional=True) != "true",
            "origin 地址不一致或启用了镜像推送，请在 VM 内检查")
    os.environ["GIT_ALLOW_PROTOCOL"] = "file" if remote.startswith("/") else "https:ssh"
    git("-c", "push.followTags=false", "push", "--no-force", "--recurse-submodules=no",
        "origin", sha + ":" + ref, timeout=100,
        error="推送未确认，请检查 VM 凭证、网络及远端分支是否领先。请勿重复提交")
    result = git("ls-remote", "--refs", "origin", ref, timeout=30,
                 error="已执行推送，无法核实远端，请检查网络和远端历史")
    require(result == sha + "\t" + ref, "远端提交号未确认，请检查分支历史")
    if not git("config", "--get", "branch." + view["branch"] + ".remote", optional=True):
        git("branch", "--set-upstream-to=origin/" + view["branch"], "--", view["branch"],
            error="远端已核实，未能设置上游，请在 VM 里检查跟踪分支")
    return "已核实 origin/" + view["branch"] + " · " + sha


def execute(action):
    kind = action["kind"]
    if kind in ("init", "import"):
        return import_repo(action)
    view, hashes = inspect_repo()
    if kind == "inspect":
        return "同步检查完成"
    require(view["version"] == action["version"], "文件、暂存区或分支已变化，请重新同步检查")
    if kind == "connect":
        require(not view["remote"], "已有 origin，不能覆盖")
        git("remote", "add", "origin", validate_remote(action["remote"]))
        return "已绑定 origin"
    if kind == "push":
        return push(view)
    staged = {f["path"] for f in view["files"] if f["x"] not in (" ", "?")}
    paths = sorted(staged) if kind == "commit" else action["paths"]
    require(paths and all(p in hashes for p in paths), "请选择有效的变更文件")
    if kind == "commit":
        require(all(f["y"] == " " for f in view["files"] if f["path"] in staged),
                "暂存后文件又有变化，请重新暂存后提交")
    if kind != "unstage":
        # Host verifies only these literal paths against a fresh scan, including deletions.
        print(json.dumps(dict(check={p: hashes[p] for p in paths})), flush=True)
        require(sys.stdin.buffer.readline() == b"ok\n", "同步校验失败")
    require(inspect_repo()[0]["version"] == view["version"], "校验期间仓库发生变化，请刷新")
    if kind == "commit":
        verify_index(paths)
        return publish_commit(action, view)
    if kind == "stage":
        git("add", "-A", "--", *paths)
        return "已暂存"
    require(kind == "unstage" and set(paths) <= staged, "未找到暂存记录")
    if view["head"]:
        git("restore", "--staged", "--", *paths)
    else:
        git("rm", "--cached", "-f", "--", *paths)
    return "已取消暂存，工作文件保留"


def main():
    os.environ.update(GIT_TERMINAL_PROMPT="0", GIT_SSH_COMMAND="ssh -o BatchMode=yes",
                      GIT_NO_REPLACE_OBJECTS="1", LC_ALL="C")
    action = json.loads(sys.stdin.buffer.readline())
    if action.get("source") == ".nonoclaw/import.bundle":
        with tempfile.NamedTemporaryFile(dir="/tmp", suffix=".bundle") as bundle:
            shutil.copyfileobj(sys.stdin.buffer, bundle)
            bundle.flush()
            action["source"] = bundle.name
            message = execute(action)
    else:
        message = execute(action)
    try:
        view, _ = inspect_repo()
    except Exception:
        view = None
        message += "。暂时无法读取最新状态，请刷新检查"
    return dict(ok=True, message=message, view=view)


try:
    response = main()
except (UnicodeError, OSError, subprocess.TimeoutExpired):
    response = dict(ok=False, message="VM 文件或网络异常，请刷新核对结果后再操作", view=None)
except ValueError as exc:
    response = dict(ok=False, message=str(exc), view=None)
print(json.dumps(response))
