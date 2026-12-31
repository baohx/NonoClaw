"""Executed inside the guest, following git_import.py. JSON over pinned SSH."""
import contextlib
import fcntl
import hashlib
import json
import sys
from pathlib import Path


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
                    "refs/heads/", "refs/remotes/").splitlines():
        ref, sha, sym = line.split("\t", 2)
        if not sym:
            refs[ref] = sha
    return refs


def selected_remote(view, action, push=False):
    name = action.get("remoteName") or action.get("remote_name") or "origin"
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,99}", name), "远端名称无效")
    descriptor = next((item for item in view.get("remotes", []) if item["name"] == name), None)
    require(descriptor and descriptor.get("valid"), f"远端 {name} 不存在或地址无效")
    remote = validate_remote(descriptor["pushUrl"] if push else descriptor["url"])
    checked = checked_remote(name, push=push)
    require(checked == remote, f"请先核对 {name} 获取和推送地址")
    return name, remote


def fetch_origin(view, action, timeout=100):
    name, remote = selected_remote(view, action)
    via = transport_url(remote)
    os.environ["GIT_ALLOW_PROTOCOL"] = "http" if via != remote else ("file" if remote.startswith("/") else "https:ssh")
    target = via if via != remote else name
    fetch_env = None
    if via == remote and remote.startswith("https://github.com/") and git("remote", "get-url", name) != remote:
        # A previous session's global bridge include can outlive the bridge.
        # Verify the repository-local URL before ignoring that stale include.
        fetch_env = literal_remote_env()
        require(literal_remote(name) == remote, "VM Git 配置重写了远端地址")
        target = remote
    git("-c", "fetch.pruneTags=false", "fetch", "--atomic", "--no-tags", "--no-prune-tags",
        "--no-recurse-submodules", "--no-write-fetch-head", "--prune", "--refmap=",
        target, "+refs/heads/*:refs/remotes/" + name + "/*", timeout=timeout, env=fetch_env,
        error="获取失败，请检查远端认证配置、网络和远端权限")
    return f"已获取 {name} 最新分支，工作文件未修改"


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
    require(sys.stdin.buffer.readline() == b"ok\n", "文件校验未通过")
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
        if ref.startswith("refs/heads/"):
            branch = ref.removeprefix("refs/heads/")
        else:
            match = re.fullmatch(r"refs/remotes/([A-Za-z0-9][A-Za-z0-9_.-]{0,99})/(.+)", ref)
            require(match is not None, "远端分支引用无效")
            branch = match[2]
        require(not branch.startswith("-") and branch != "HEAD", "不支持该分支名")
        if kind == "track":
            require(ref.startswith("refs/remotes/") and branch == view["branch"],
                    "只能把当前本地分支设置为同名远端的跟踪分支")
            remote_ref = ref.removeprefix("refs/remotes/")
            git("branch", "--set-upstream-to=" + remote_ref, "--", branch,
                error="设置跟踪远端失败，请检查 VM 中的分支配置")
            return f"已将本地 {branch} 设置为跟踪 {remote_ref}"
    tree = git("rev-parse", target + "^{tree}")
    identity = []
    if kind in ("merge", "advance"):
        ahead, behind = map(int, git("rev-list", "--left-right", "--count", old + "..." + target).split())
        if not behind:
            return "当前分支已包含目标提交"
        if kind == "advance":
            require(ref == "refs/remotes/" + view["trackingRemote"] + "/" + view["branch"] and not ahead,
                    "分支已分叉或目标不同，请检查后选择合并")
        if ahead:
            tree = git("merge-tree", "--write-tree", "--allow-unrelated-histories", old, target,
                       error="无法自动合并，存在冲突或没有共同历史。原分支未变，请在 VM 处理")
            for key in ("name", "email"):
                value = action[key].strip() or view[key]
                require(value and len(value) <= 256 and not any(c in value for c in "\n\r<>\0"),
                        "创建合并提交需要作者姓名和邮箱")
                identity += ["-c", "user." + key + "=" + value]
    plan = checkout_plan(old, tree)
    authorize_checkout(view, plan)
    if kind in ("merge", "advance"):
        git(*identity, "-c", "merge.autoStash=false", "merge", "--allow-unrelated-histories", "--no-edit", "--no-overwrite-ignore",
            "--no-autostash", "--ff" if identity else "--ff-only", target, timeout=90,
            error="合并未完成，请检查 VM 中的分支、签名或合并状态")
        branch = view["branch"]
    elif kind == "create":
        git("switch", "--no-overwrite-ignore", "-c", branch, old)
    elif ref.startswith("refs/remotes/"):
        require("refs/heads/" + branch not in view["refs"],
                f"远端分支 {ref} 对应的本地分支 {branch} 已存在，请选择本地分支后切换，或合并远端更新")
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
        # Git cannot track empty directories. `status --untracked-files=all`
        # still reports one as `?? name/`, and treating that synthetic row as
        # a file makes the whole inspection fail with the misleading
        # "submodule or directory" error. Ignore only a real, non-symlink
        # empty directory. Symlinks and populated directories remain subject
        # to the checks below.
        target = Path(path)
        if target.is_dir() and not target.is_symlink():
            require(not any(target.iterdir()), "暂不支持子模块或目录，请在 VM 中检查")
            continue
        files.append(dict(path=path, x=item[0], y=item[1]))
        if Path(path).is_dir() and git("ls-files", "--stage", "-z", "--", path).startswith("160000 "):
            hashes[path] = None
            files[-1]["gitlink"] = True
        else:
            hashes[path] = fingerprint(path)
    remotes = remote_descriptors()
    tracking_remote = git("config", "--get", "branch." + branch[11:] + ".remote", optional=True) or "origin"
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,99}", tracking_remote):
        tracking_remote = "origin"
    remote = ""
    if "origin" in git("remote").splitlines():
        try:
            remote = checked_origin(push=True)
        except ValueError:
            remote = "不支持的 origin 地址"
    view = dict(files=files, branch=branch[11:], head=head, remote=remote,
                remotes=remotes,
                name=git("config", "--get", "user.name", optional=True),
                email=git("config", "--get", "user.email", optional=True))
    view["refs"] = branch_info()
    same = view["refs"].get("refs/remotes/" + tracking_remote + "/" + view["branch"])
    view["distance"] = (list(map(int, git("rev-list", "--left-right", "--count",
                                         head + "..." + same).split())) if head and same else None)
    view["trackingRemote"] = tracking_remote
    index = git("ls-files", "-v", "--stage", "-z")
    modes = {p: os.stat(p).st_mode & stat.S_IXUSR for p, h in hashes.items() if h is not None}
    view["extra"] = flow_status()
    if any(item["name"] == "origin" and item["provider"] == "cursor" and item["valid"]
           for item in remotes):
        view["extra"]["cursorOrigin"] = True
    if remote == "不支持的 origin 地址":
        # Display-only. Never pass a Cursor URL to the GitHub transport.
        url = git("config", "--get-all", "remote.origin.url", optional=True)
        push = git("config", "--get-all", "remote.origin.pushurl", optional=True)
        if (re.fullmatch(r"https://origin\.cursor\.com/[A-Za-z0-9][A-Za-z0-9_-]{0,99}/[A-Za-z0-9_.-]{1,100}",
                         url.removesuffix(".git"))
                and url.removesuffix(".git").split("/")[-1] not in (".", "..")
                and (not push or push.removesuffix(".git") == url.removesuffix(".git"))):
            view["extra"]["cursorOrigin"] = True
            candidates = github_remote_candidates(view["branch"])
            if len(candidates) == 1:
                view["extra"]["githubRemote"] = {
                    "name": candidates[0]["name"], "url": candidates[0]["url"]
                }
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
    proof = ancestry_proof(old, head)
    conn = http.client.HTTPConnection("127.0.0.1", int(os.environ["NONOCLAW_GITHUB_API"]), timeout=30)
    try:
        path = via.split("/", 3)[3]
        conn.request("POST", "/" + path + "/nonoclaw-ancestor/" + old, body=proof)
        require(conn.getresponse().status == 200, "远端快进校验失败，请先获取并核对最新提交")
    finally:
        conn.close()


def push(view, action, first=False):
    sha = view["head"]
    require(sha, "请先提交")
    name, remote = selected_remote(view, action, push=True)
    ref = "refs/heads/" + view["branch"]
    require(git("config", "--bool", "--get", f"remote.{name}.mirror", optional=True) != "true",
            "远端地址不一致或启用了镜像推送，请在 VM 内检查")
    via = transport_url(remote)
    os.environ["GIT_ALLOW_PROTOCOL"] = "http" if via != remote else ("file" if remote.startswith("/") else "https:ssh")
    push_env = None
    target = via if via != remote else name
    if via == remote and remote.startswith("https://github.com/") and git("remote", "get-url", name) != remote:
        # Push to the literal URL when a stale global bridge rule is present.
        push_env = literal_remote_env()
        target = remote
    if first:
        require(via != remote and publish_preflight(view) == remote
                and git("ls-remote", "--get-url", via) == via,
                "首次发布需要通过 VM GitHub 授权通道，请检查 origin 和地址重写规则")
        require(not git("ls-remote", via, timeout=30, error="无法确认远端为空，已停止发布"),
                "远端已有引用，请重新检查仓库后再推送")
    elif via != remote:
        prove_fast_forward(via, ref, sha)
    git("-c", "push.followTags=false", "push", "--no-force", "--recurse-submodules=no",
        target, sha + ":" + ref, timeout=100, env=push_env,
        error="推送未确认，请检查远端认证配置、网络及远端分支是否领先。请勿重复提交")
    result = git("ls-remote", "--refs", target, ref, timeout=30, env=push_env,
                 error="已执行推送，无法核实远端，请检查网络和远端历史")
    require(result == sha + "\t" + ref, "远端提交号未确认，请检查分支历史")
    if target != name:
        git("update-ref", f"refs/remotes/{name}/" + view["branch"], sha)
    if name == "origin" and not git("config", "--get", "branch." + view["branch"] + ".remote", optional=True):
        git("branch", "--set-upstream-to=" + name + "/" + view["branch"], "--", view["branch"],
            error="远端已核实，未能设置上游，请在 VM 里检查跟踪分支")
    return f"已核实 {name}/{view['branch']} · {sha}"


def publish_preflight(view):
    require(view["head"], "请先在 VM 中提交")
    require(git("rev-parse", "--is-shallow-repository") == "false"
            and not git("for-each-ref", "--format=%(refname)", "refs/replace/")
            and not os.path.lexists(".git/info/grafts")
            and not git("config", "--get-regexp", r"^(extensions\.partialclone|remote\..*\.promisor)$",
                        optional=True), "首次发布需要完整历史，请先检查浅克隆、部分克隆或替换对象")
    key = "branch." + view["branch"] + "."
    upstream = git("config", "--null", "--get-all", key + "remote", optional=True)
    merge = git("config", "--null", "--get-all", key + "merge", optional=True)
    require((upstream, merge) in (("", ""), ("origin\0", "refs/heads/" + view["branch"] + "\0")),
            "当前分支已有其他上游或跟踪配置不完整，请先在 VM 核对")
    origin = view["remote"]
    if not origin:
        require("origin" not in git("remote").splitlines(), "请先检查 VM origin 配置")
        return ""
    require(origin.startswith(("https://github.com/", "git@github.com:"))
            and git("config", "--null", "--get-all", "remote.origin.url") == origin + "\0"
            and git("config", "--null", "--get-all", "remote.origin.pushurl", optional=True)
            in ("", origin + "\0")
            and checked_origin() == checked_origin(push=True) == origin
            and git("config", "--bool", "--get", "remote.origin.mirror", optional=True) != "true",
            "首次发布仅支持唯一且获取与推送地址一致的 GitHub origin")
    return origin


# Match the sensitive paths in sensitive.rs, including names that were deleted
# or reused with the same blob ID. Never include a flagged name in the error.
SENSITIVE_PATH = re.compile(
    rb"(?:^|/)(?:\.(?:ssh|aws|azure|gcloud|kube|docker|gnupg|password-store|config/gcloud)(?:/|$)"
    rb"|\.env[^/]*$|(?:id_rsa|id_dsa|id_ecdsa|id_ed25519|credentials(?:\.json)?|dockerconfigjson"
    rb"|\.(?:netrc|npmrc|pypirc|pgpass|git-credentials))$)|\.(?:pem|key|p12|pfx|jks|keystore)$", re.I)
PUBLISH_SECRET = re.compile(
    rb"-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY-----"
    rb"|\b(?:gh[pousr]_[A-Za-z0-9]{16}|github_pat_[A-Za-z0-9_]{16}|sk-[A-Za-z0-9_-]{16}"
    rb"|xox[baprs]-[A-Za-z0-9-]{8}|AIza[0-9A-Za-z_-]{25}|(?:AKIA|ASIA)[0-9A-Z]{16}"
    rb"|ya29\.[A-Za-z0-9_-]{20}|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10}"
    rb"|Bearer[ \t]+[A-Za-z0-9._~+/=-]{12}|[a-z]{2,10}://[^:\s/@]{1,128}:[^@\s/]{1,256}@)")
PUBLISH_ASSIGNMENT = re.compile(
    rb"""\b(?:password|passwd|secret|client_secret|api[_-]?key|token|secret_key|access[_-]?token)"""
    rb"""["']?[ \t]*[:=][ \t]*(?:["'][\w./+=-]{8,}["']|([\w./+=-]{8,})(?=[ \t\r\n]|$))""", re.I)
SOURCE_SUFFIXES = (b".py", b".pyi", b".pyw", b".js", b".jsx", b".ts", b".tsx",
                   b".mjs", b".cjs", b".mts", b".cts", b".rs", b".go", b".java",
                   b".c", b".h", b".cc", b".cpp", b".cxx", b".hh", b".hpp", b".hxx",
                   b".cs", b".kt", b".kts", b".swift")


def contains_secret(data, source=False):
    if PUBLISH_SECRET.search(data):
        return True
    for match in PUBLISH_ASSIGNMENT.finditer(data):
        # Only unquoted variable references in code may be expressions.
        if not source or not re.fullmatch(rb"[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*", match[1] or b""):
            return True
    return False


@contextlib.contextmanager
def publish_stream(*args, source=subprocess.DEVNULL):
    with subprocess.Popen(["git", *args], stdin=source, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as proc:
        try:
            yield proc.stdout
            require(proc.wait() == 0, "无法读取完整历史，请在 VM 内核实仓库")
        finally:
            if proc.poll() is None:
                proc.kill()


def publish_listing(*args):
    with publish_stream(*args) as stream:
        data = stream.read(16 * 1024 * 1024 + 1)
        require(len(data) <= 16 * 1024 * 1024, "历史清单过大，无法安全检查")
        return data


def scan_publish_objects(head, source_blobs):
    objects = publish_listing("rev-list", "--objects", "--no-object-names", head)
    commits = 0
    remaining = 256 * 1024 * 1024
    with tempfile.TemporaryFile() as ids:
        ids.write(objects)
        ids.seek(0)
        with publish_stream("cat-file", "--batch", source=ids) as stream:
            for oid in objects.splitlines():
                row = stream.readline().split()
                require(len(row) == 3 and row[0] == oid, "缺失 Git 对象，无法检查完整历史")
                size = int(row[2])
                remaining -= size
                require(0 <= size <= 32 * 1024 * 1024 and remaining >= 0,
                        "历史超过 256 MiB 或单个对象超过 32 MiB，已停止发布")
                data = stream.read(size)
                require(len(data) == size and stream.read(1) == b"\n", "读取 Git 对象失败")
                if row[1] != b"tree":
                    require(not contains_secret(data, row[1] == b"blob" and oid in source_blobs),
                            "历史含疑似密钥或凭据，请先检查提交信息及文件内容")
                commits += row[1] == b"commit"
    require(commits, "历史检查未完成")
    return commits


def historical_sources(stream, path_budget=16 * 1024 * 1024):
    # Raw -z output alternates headers and paths. Only paths consume the
    # filename budget. Keep at most one incomplete field between reads.
    source, other = set(), set()
    header = None
    partial = b""
    while chunk := stream.read(65536):
        fields = (partial + chunk).split(b"\0")
        partial = fields.pop()
        for field in fields:
            if header is None:
                header = field
                continue
            path_budget -= len(field) + 1
            require(path_budget >= 0, "历史清单过大，无法安全检查")
            require(not SENSITIVE_PATH.search(field) and not contains_secret(field),
                    "历史含敏感文件名，请先清理提交历史再发布")
            _, mode, _, oid, _ = header.split()
            header = None
            # A blob ever used as a config file must keep strict checks.
            if mode in (b"100644", b"100755") and field.lower().endswith(SOURCE_SUFFIXES):
                source.add(oid)
            else:
                other.add(oid)
        require(len(partial) <= (256 if header is None else path_budget),
                "历史清单过大，无法安全检查")
    require(not partial and header is None, "历史文件清单不完整")
    return source - other


def publish_scan(view):
    import signal
    head = view["head"]
    origin = publish_preflight(view)

    def expired(*_):
        raise ValueError("历史检查超时，已停止发布")

    signal.signal(signal.SIGALRM, expired)
    signal.alarm(90)
    try:
        with publish_stream("log", "--full-history", "--root", "--diff-merges=first-parent",
                            "--no-show-signature", "--no-notes", "--no-color",
                            "--no-ext-diff", "--no-textconv", "--no-renames", "--raw",
                            "--no-abbrev", "--format=", "-z", head) as stream:
            sources = historical_sources(stream)
        commits = scan_publish_objects(head, sources)
        files = publish_listing("ls-tree", "-rz", "--name-only", head).split(b"\0")[:-1]
        return dict(commits=commits, fileCount=len(files), files=[p.decode() for p in files[:100]],
                    origin=origin)
    finally:
        signal.alarm(0)


def execute(action):
    kind = action["kind"]
    if kind in ("init", "import"):
        return import_repo(action)
    view, hashes = inspect_repo()
    if kind == "inspect":
        return "VM 仓库检查完成"
    require(view["version"] == action["version"], "文件、暂存区或分支已变化，请刷新仓库状态")
    require(not view["extra"].get("flow") or
            (kind == "advanced" and action["op"].startswith("flow_")), "请先完成或取消冲突处理")
    if any(f.get("gitlink") for f in view["files"]):
        require(kind == "advanced" and action["op"].startswith(("repo_", "flow_abort")),
                "请先在 VM 核对子模块状态")
    if kind == "incoming":
        return incoming_execute(action, view)
    if kind == "publish_preview":
        return "已检查 VM 提交历史", {"publishScan": publish_scan(view)}
    if kind == "advanced":
        op, args = action["op"], action.get("args") or {}
        require(isinstance(args, dict), "无效操作参数")
        handler = {"diff": diff_action, "repo": repo_action, "github": github_action,
                   "gitlab": gitlab_action, "flow": flow_action, "stash": stash_action}.get(op.partition("_")[0])
        require(handler, "未知操作")
        message, extra = handler(op, args, view)
        return message, {op.partition("_")[0]: extra}
    if kind == "fetch":
        return fetch_origin(view, action, 12 if action.get("background") else 100)
    if kind in ("create", "switch", "track", "merge", "advance"):
        return change_branch(action, view)
    if kind == "connect":
        target = validate_remote(action["remote"])
        name = action.get("name") or "origin"
        require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,99}", name)
                and name not in (".", ".."), "远端名称无效")
        if view["remote"] == "不支持的 origin 地址" and view["extra"].get("cursorOrigin"):
            candidates = github_remote_candidates(view["branch"])
            match = [item for item in candidates if item["url"] == target]
            require(len(match) == 1, "请先检查并选择唯一的 GitHub 远端")
            require("cursor" not in git("remote").splitlines(),
                    "已有 cursor 远端，请先在 VM 中核对")
            git("remote", "rename", "origin", "cursor")
            git("remote", "rename", match[0]["name"], "origin")
            require(checked_origin() == target and checked_origin(push=True) == target,
                    "GitHub origin 切换未确认")
            return "已将 GitHub 远端设为 origin，原 Cursor 远端保留为 cursor"
        if name in git("remote").splitlines():
            require(checked_remote(name) == target, "已有同名远端且地址不同，请换一个名称")
            return f"远端 {name} 已存在，地址未变化"
        git("remote", "add", name, target)
        provider = action.get("provider") or remote_provider(target)
        if provider in ("github", "gitlab", "cursor", "generic"):
            git("config", f"remote.{name}.nonoclawProvider", provider)
        return f"已添加远端 {name} · {remote_provider(target)}"
    if kind == "push":
        if os.environ.get("NONOCLAW_GITHUB_API"):
            require((action["branch"], action["sha"], action["remote"]) ==
                    (view["branch"], view["head"], view["remote"]), "请刷新后重新确认推送目标")
        return push(view, action, action.get("first", False))
    staged = {f["path"] for f in view["files"] if f["x"] not in (" ", "?")}
    paths = sorted(staged) if kind == "commit" else action["paths"]
    require(paths and all(p in hashes for p in paths), "请选择有效的变更文件")
    if kind == "commit" and not action.get("partial"):
        require(all(f["y"] == " " for f in view["files"] if f["path"] in staged),
                "暂存后文件又有变化，请重新暂存后提交")
    if kind != "unstage":
        # Validate the selected paths. Hybrid workspaces also compare the host hashes.
        print(json.dumps(dict(check={p: hashes[p] for p in paths})), flush=True)
        require(sys.stdin.buffer.readline() == b"ok\n", "文件校验未通过")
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
    if action["kind"] == "publish_preview":
        os.environ.update(GIT_ALLOW_PROTOCOL="", GIT_NO_LAZY_FETCH="1")
    if action["kind"] == "incoming":
        if "host" in action:
            size = action["host"]["size"]
            require(0 <= size <= 128 * 1024 * 1024, "文件包过大")
            action["data"] = sys.stdin.buffer.read(size)
            require(len(action["data"]) == size, "传输中断")
        action["preview"] = not action["expected"]
        action["op"] = "incoming_" + action["source"]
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
        if "incoming" in extra:
            require(view["version"] == extra["version"], "预览期间仓库已变化，请重试")
            return dict(ok=True, message=message, preview=extra["incoming"], view=view)
        if "publishScan" in extra:
            if view["version"] != action["version"]:
                return dict(ok=False, message="检查期间仓库已变化，请重新检查", view=view)
            view["extra"]["publishScan"] = extra["publishScan"]
            return dict(ok=True, message=message, view=view)
        for key in ("github", "gitlab", "repo", "diff"):
            if key in extra:
                view["extra"][key] = extra[key]
        view["extra"]["history"] = journal_rows()
    except Exception:
        if "publishScan" in extra:
            return dict(ok=False, message="无法核实最新仓库状态，请重新检查", view=None)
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
