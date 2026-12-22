"""Executed inside the guest, following git_import.py. JSON over pinned SSH."""
import hashlib
import fcntl
import json
import sys
from pathlib import Path


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def git(*args, optional=False, timeout=25, env=None, error="Git 操作失败，请检查 VM 仓库状态"):
    result = subprocess.run(
        ["git", "--no-pager", "--no-optional-locks", "--literal-pathspecs",
         "-c", "core.fsmonitor=false", "-c", "http.followRedirects=false", *args],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        timeout=timeout, env=env)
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


def branch_info():
    refs = {}
    for line in git("for-each-ref", "--format=%(refname)%09%(objectname)%09%(symref)",
                    "refs/heads/", "refs/remotes/origin/").splitlines():
        ref, sha, sym = line.split("\t", 2)
        if not sym:
            refs[ref] = sha
    return refs


def fetch_origin(view):
    remote = validate_remote(view["remote"])
    require(checked_origin() == remote, "请先核对 origin 获取和推送地址")
    via = transport_url(remote)
    os.environ["GIT_ALLOW_PROTOCOL"] = "http" if via != remote else ("file" if remote.startswith("/") else "https:ssh")
    target = via if via != remote else "origin"
    fetch_env = None
    if via == remote and remote.startswith("https://github.com/") and git("remote", "get-url", "origin") != remote:
        # A previous session's global bridge include can outlive host logout.
        fetch_env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null")
        require(git("remote", "get-url", "origin", env=fetch_env) == remote, "VM Git 配置重写了远端地址")
    git("-c", "fetch.pruneTags=false", "fetch", "--atomic", "--no-tags", "--no-prune-tags",
        "--no-recurse-submodules", "--no-write-fetch-head", "--prune", "--refmap=",
        target, "+refs/heads/*:refs/remotes/origin/*", timeout=100, env=fetch_env,
        error="获取失败，请检查宿主机 gh 登录、网络和 origin 权限")
    return "已获取 origin 最新分支，工作文件未修改"


def checkout_plan(old, tree):
    # Read only the entries Git would change. Reject unsupported transitions
    # before asking the host to authorize any checkout.
    raw = git("diff-tree", "-r", "--raw", "--no-abbrev", "--no-renames", "-z", old, tree)
    parts = iter(raw.split("\0"))
    plan = {}
    for row in parts:
        if not row:
            continue
        path = next(parts)
        before, after, _, _, _ = row[1:].split()
        require({before, after} <= {"000000", "100644", "100755"},
                "变更包含符号链接或子模块，已停止")
        require(len(plan) < 5000 and not any(p in ("", ".", "..", ".git") for p in path.split("/")),
                "路径异常或本次变更超过 5000 个文件")
        old_hash = fingerprint(path)
        require((old_hash is None) == (before == "000000"),
                "目标与现有文件冲突，已停止")
        if old_hash is not None:
            require(bool(os.stat(path).st_mode & stat.S_IXUSR) == (before == "100755"),
                    "工作文件执行权限与索引不同，请先检查")
        plan[path] = [old_hash, before, after]
    return plan


def authorize_checkout(view, plan):
    # Keep the lock until this process exits, even if the SSH client disconnects.
    lock = os.open(".", os.O_DIRECTORY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    print(json.dumps(dict(checkout=plan)), flush=True)
    require(sys.stdin.buffer.readline() == b"ok\n", "宿主机未确认文件基线")
    require(inspect_repo()[0]["version"] == view["version"], "仓库已变化，请刷新")


def change_branch(action, view):
    kind, ref = action["kind"], action["target"]
    require(view["head"] and not view["files"], "请先提交改动，或在 VM 中用 git stash -u 保存改动")
    require(not any(s and not s.startswith("H ") for s in git("ls-files", "-v", "-z").split("\0")),
            "暂不支持稀疏检出或隐藏改动的索引标记")
    old = view["head"]
    if kind == "create":
        require(ref and not ref.startswith("-") and ref != "HEAD", "无效分支名")
        git("check-ref-format", "refs/heads/" + ref, error="无效分支名")
        require("refs/heads/" + ref not in view["refs"], "本地分支已存在")
        target, branch = old, ref
    else:
        require(ref in view["refs"], "目标分支不存在，请重新获取")
        target = view["refs"][ref]
        branch = ref[len("refs/heads/"):] if ref.startswith("refs/heads/") else ref[len("refs/remotes/origin/"):]
        require(not branch.startswith("-") and branch != "HEAD", "不支持该分支名")
    tree = git("rev-parse", target + "^{tree}")
    identity = []
    if kind in ("merge", "advance"):
        ahead, behind = map(int, git("rev-list", "--left-right", "--count", old + "..." + target).split())
        if not behind:
            return "当前分支已包含目标提交"
        if kind == "advance":
            require(ref == "refs/remotes/origin/" + view["branch"] and not ahead,
                    "分支已分叉或目标不同，请检查后选择合并")
        if ahead:
            tree = git("merge-tree", "--write-tree", old, target,
                       error="无法自动合并，存在冲突或没有共同历史。原分支未变，请在 VM 处理")
            for key in ("name", "email"):
                value = action[key].strip() or view[key]
                require(value and len(value) <= 256 and not any(c in value for c in "\n\r<>\0"),
                        "创建合并提交需要作者姓名和邮箱")
                identity += ["-c", "user." + key + "=" + value]
    plan = checkout_plan(old, tree)
    authorize_checkout(view, plan)
    if kind in ("merge", "advance"):
        git(*identity, "-c", "merge.autoStash=false", "merge", "--no-edit", "--no-overwrite-ignore",
            "--no-autostash", "--ff" if identity else "--ff-only", target, timeout=90,
            error="合并未完成，请检查 VM 中的分支、签名或合并状态")
        branch = view["branch"]
    elif kind == "create":
        git("switch", "--no-overwrite-ignore", "-c", branch, old)
    elif ref.startswith("refs/remotes/origin/"):
        require("refs/heads/" + branch not in view["refs"], "同名本地分支已存在，请先切换到本地分支")
        git("switch", "--no-overwrite-ignore", "-c", branch, "--track", ref)
    else:
        git("switch", "--no-overwrite-ignore", "--no-guess", "--", branch)
    require(git("symbolic-ref", "HEAD") == "refs/heads/" + branch
            and git("rev-parse", "HEAD^{tree}") == tree
            and (identity or git("rev-parse", "HEAD") == target),
            "分支或文件树与预期不同，请核对 VM 历史")
    return {"advance": "已快进到 ", "merge": "已合并到 "}.get(kind, "已切换到 ") + branch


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
        if Path(path).is_dir() and git("ls-files", "--stage", "-z", "--", path).startswith("160000 "):
            hashes[path] = None
            files[-1]["gitlink"] = True
        else:
            hashes[path] = fingerprint(path)
    remote = ""
    if "origin" in git("remote").splitlines():
        try:
            remote = checked_origin(push=True)
        except ValueError:
            remote = "不支持的 origin 地址"
    view = dict(files=files, branch=branch[11:], head=head, remote=remote,
                name=git("config", "--get", "user.name", optional=True),
                email=git("config", "--get", "user.email", optional=True))
    view["refs"] = branch_info()
    same = view["refs"].get("refs/remotes/origin/" + view["branch"])
    view["distance"] = (list(map(int, git("rev-list", "--left-right", "--count",
                                         head + "..." + same).split())) if head and same else None)
    index = git("ls-files", "-v", "--stage", "-z")
    modes = {p: os.stat(p).st_mode & stat.S_IXUSR for p, h in hashes.items() if h is not None}
    view["extra"] = flow_status()
    stamp = [os.stat(".git").st_ino, view, hashes, modes, index]
    view["version"] = hashlib.sha256(json.dumps(stamp).encode()).hexdigest()
    return view, hashes


def verify_index(paths, partial=False):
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
        if partial:
            require(os.path.isfile(path) and not os.path.islink(path)
                    and bool(os.stat(path).st_mode & stat.S_IXUSR) == (mode == "100755"),
                    "部分提交要求工作文件存在且执行权限一致")
            continue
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


def prove_fast_forward(via, ref, head):
    remote = git("ls-remote", "--refs", via, ref, timeout=30)
    if not remote:
        return
    old, _, target = remote.partition("\t")
    require(target == ref and re.fullmatch("[0-9a-f]{40}", old), "请检查远端引用")
    if old == head:
        return
    reason = "无法验证快进，请先获取远端并合并最新提交"
    chain = git("rev-list", "--ancestry-path", "--parents", "--reverse", "--topo-order",
                old + ".." + head, error=reason)
    sizes = subprocess.run(["git", "cat-file", "--batch-check=%(objectname) %(objectsize)"],
                           input="".join(row[:40] + "\n" for row in chain.splitlines()),
                           text=True, capture_output=True, timeout=25)
    require(sizes.returncode == 0, reason)
    weights = {oid: int(size) + 44 for oid, size in (line.split() for line in sizes.stdout.splitlines())}
    distance = {old: 0}
    route = {}
    for row in chain.splitlines():
        commit, *parents = row.split()
        parent = min((p for p in parents if p in distance), key=distance.get, default=None)
        if parent:
            distance[commit] = distance[parent] + weights[commit]
            route[commit] = parent
    require(head in route, reason)
    proof = bytearray()
    current = head
    with subprocess.Popen(["git", "cat-file", "--batch"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as batch:
        try:
            while current != old:
                batch.stdin.write(current.encode() + b"\n")
                batch.stdin.flush()
                info = batch.stdout.readline().split()
                require(len(info) == 3 and info[1] == b"commit", reason)
                size = int(info[2])
                require(len(proof) + size + 44 <= 16 * 1024 * 1024, "提交历史过大，请分批推送")
                raw = batch.stdout.read(size)
                require(batch.stdout.read(1) == b"\n", reason)
                current = route[current]
                proof.extend(size.to_bytes(4, "big") + raw + current.encode())
        finally:
            batch.stdin.close()
    conn = http.client.HTTPConnection("127.0.0.1", int(os.environ["NONOCLAW_GITHUB_API"]), timeout=30)
    try:
        path = via.split("/", 3)[3]
        conn.request("POST", "/" + path + "/nonoclaw-ancestor/" + old, body=proof)
        require(conn.getresponse().status == 200, reason)
    finally:
        conn.close()


def push(view):
    sha = view["head"]
    require(sha and view["remote"], "请先提交并配置 origin")
    remote = validate_remote(view["remote"])
    ref = "refs/heads/" + view["branch"]
    require(checked_origin() == remote
            and git("config", "--bool", "--get", "remote.origin.mirror", optional=True) != "true",
            "origin 地址不一致或启用了镜像推送，请在 VM 内检查")
    via = transport_url(remote)
    os.environ["GIT_ALLOW_PROTOCOL"] = "http" if via != remote else ("file" if remote.startswith("/") else "https:ssh")
    target = via if via != remote else "origin"
    if via != remote:
        prove_fast_forward(via, ref, sha)
    git("-c", "push.followTags=false", "push", "--no-force", "--recurse-submodules=no",
        target, sha + ":" + ref, timeout=100,
        error="推送未确认，请检查宿主机 gh 登录、网络及远端分支是否领先。请勿重复提交")
    result = git("ls-remote", "--refs", target, ref, timeout=30,
                 error="已执行推送，无法核实远端，请检查网络和远端历史")
    require(result == sha + "\t" + ref, "远端提交号未确认，请检查分支历史")
    if target != "origin":
        git("update-ref", "refs/remotes/origin/" + view["branch"], sha)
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
    require(not view["extra"].get("flow") or
            (kind == "advanced" and action["op"].startswith("flow_")), "请先完成或取消冲突处理")
    if any(f.get("gitlink") for f in view["files"]):
        require(kind == "advanced" and action["op"].startswith(("repo_", "flow_abort")),
                "请先在 VM 核对子模块状态")
    if kind == "advanced":
        op, args = action["op"], action.get("args") or {}
        require(isinstance(args, dict), "无效操作参数")
        handler = {"diff": diff_action, "repo": repo_action, "github": github_action,
                   "flow": flow_action, "stash": stash_action}.get(op.partition("_")[0])
        require(handler, "未知操作")
        message, extra = handler(op, args, view)
        return message, {op.partition("_")[0]: extra}
    if kind == "fetch":
        return fetch_origin(view)
    if kind in ("create", "switch", "merge", "advance"):
        return change_branch(action, view)
    if kind == "connect":
        require(not view["remote"], "已有 origin，不能覆盖")
        git("remote", "add", "origin", validate_remote(action["remote"]))
        return "已绑定 origin"
    if kind == "push":
        if os.environ.get("NONOCLAW_GITHUB_API"):
            require((action["branch"], action["sha"], action["remote"]) ==
                    (view["branch"], view["head"], view["remote"]), "请刷新后重新确认推送目标")
        return push(view)
    staged = {f["path"] for f in view["files"] if f["x"] not in (" ", "?")}
    paths = sorted(staged) if kind == "commit" else action["paths"]
    require(paths and all(p in hashes for p in paths), "请选择有效的变更文件")
    if kind == "commit" and not action.get("partial"):
        require(all(f["y"] == " " for f in view["files"] if f["path"] in staged),
                "暂存后文件又有变化，请重新暂存后提交")
    if kind != "unstage":
        # Host verifies only these literal paths against a fresh scan, including deletions.
        print(json.dumps(dict(check={p: hashes[p] for p in paths})), flush=True)
        require(sys.stdin.buffer.readline() == b"ok\n", "同步校验失败")
    require(inspect_repo()[0]["version"] == view["version"], "校验期间仓库发生变化，请刷新")
    if kind == "commit":
        verify_index(paths, action.get("partial"))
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
            message = logged_execute(action)
    else:
        message = logged_execute(action)
    extra = {}
    if isinstance(message, tuple):
        message, extra = message
    if "preview" in extra:
        return dict(ok=True, message=message, preview=extra["preview"], view=None)
    try:
        view, _ = inspect_repo()
        for key in ("github", "repo", "diff"):
            if key in extra:
                view["extra"][key] = extra[key]
        view["extra"]["history"] = journal_rows()
    except Exception:
        view = None
        message += "。暂时无法读取最新状态，请刷新检查"
    return dict(ok=True, message=message, view=view)


try:
    response = main()
except (UnicodeError, OSError, subprocess.SubprocessError, sqlite3.Error):
    response = dict(ok=False, message="VM 文件或网络异常，请刷新核对结果后再操作", view=None)
except (KeyError, TypeError, IndexError):
    response = dict(ok=False, message="参数或仓库状态异常，请重新检查", view=None)
except ValueError as exc:
    response = dict(ok=False, message=str(exc), view=None)
print(json.dumps(response))
