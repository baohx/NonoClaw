import ctypes
import fcntl
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import uuid

GIT = Path(".git")
ZERO = "0" * 40
ENV = dict(PATH="/usr/bin:/bin", LC_ALL="C", GIT_CONFIG_GLOBAL="/dev/null",
           GIT_CONFIG_NOSYSTEM="1", GIT_NO_REPLACE_OBJECTS="1", GIT_ALLOW_PROTOCOL="",
           GIT_NO_LAZY_FETCH="1", GIT_TERMINAL_PROMPT="0", GIT_OPTIONAL_LOCKS="0")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def git(*args, data=None, stream=None, index=None, optional=False, output=None, error="无法验证 VM Git 状态"):
    env = ENV if index is None else dict(ENV, GIT_INDEX_FILE=str(index.absolute()))
    result = subprocess.run(
        ["git", "--literal-pathspecs", "-c", "core.hooksPath=/dev/null",
         "-c", "core.fsmonitor=false", *args],
        input=data, stdin=stream if data is None else None,
        stdout=output if output is not None else subprocess.PIPE,
        stderr=subprocess.DEVNULL, timeout=90, env=env)
    if optional and result.returncode == 1:
        return b""
    require(result.returncode == 0, error)
    return result.stdout.rstrip(b"\n") if output is None else b""


def repository(url):
    cursor = url.startswith("https://origin.cursor.com/")
    prefix = r"https://origin\.cursor\.com/" if cursor else r"(?:https://github\.com/|git@github\.com:)"
    owner = r"[A-Za-z0-9][A-Za-z0-9_-]{0,99}" if cursor else r"[A-Za-z0-9][A-Za-z0-9-]{0,38}"
    match = re.fullmatch(prefix + f"({owner})/" + r"([A-Za-z0-9_.-]{1,100})", url.removesuffix(".git"))
    require(match and match[2] not in (".", ".."),
            "仅支持不含凭据的 GitHub 或 Cursor Origin 仓库地址")
    slug = match[1] + "/" + match[2]
    return ("origin.cursor.com", slug) if cursor else ("github.com", slug.lower())


def restore_documents(request, result):
    # Publish only an entirely absent directory. Never overlay VM edits or
    # staged changes, run checkout filters, or copy the host's private state.
    docs = request.get("documents")
    if not docs or os.path.lexists(".nonoclaw"):
        return result
    head = request["head"]
    if git("diff", "--cached", "--name-only", "--no-ext-diff", "--no-textconv",
           head, "--", ".nonoclaw"):
        return result
    with tempfile.TemporaryDirectory(dir=GIT) as tmp:
        folder = Path(tmp) / "documents"
        for relative in docs:
            require(re.fullmatch(r"NONOCLAW\.md|artifacts/[A-Za-z0-9][A-Za-z0-9_-]*/(?:intent|plan|spec)\.md",
                                 relative), "无效的项目文档路径")
            path = ".nonoclaw/" + relative
            entry = git("ls-tree", "-z", head, "--", path)
            require(entry.startswith(b"100644 blob "), "项目文档不是普通文件")
            oid = entry.split(b"\t", 1)[0].split()[2].decode()
            dest = folder / relative
            dest.parent.mkdir(parents=True, exist_ok=True)
            with dest.open("xb") as stream:
                git("cat-file", "blob", oid, output=stream, error="无法读取项目文档")
        if ctypes.CDLL(None).renameat2(-100, os.fsencode(folder), -100, b".nonoclaw", 1) == 0:
            result["message"] += f"，已补齐 {len(docs)} 份已跟踪的项目文档"
        else:
            require(os.path.lexists(".nonoclaw"), "无法写入项目文档，请检查 VM 工作区")
    return result


def ref_tip(ref):
    require(not git("symbolic-ref", "--quiet", "--no-recurse", ref, optional=True),
            "不支持以符号引用作为本地分支")
    return git("rev-parse", "--verify", "--quiet", ref, optional=True).decode()


def check_repo(origin, target):
    require(GIT.is_dir() and not GIT.is_symlink(), "仅支持独立 VM 仓库")
    for path in ("config", "HEAD", "index", "packed-refs", "objects", "refs", "logs", "nonoclaw-align", "info"):
        require(not (GIT / path).is_symlink(), "Git 元数据存在符号链接")
    for name in ("objects", "refs", "logs"):
        for root, dirs, files in os.walk(GIT / name):
            require(not any(os.path.islink(os.path.join(root, p)) for p in dirs + files),
                    "Git 元数据存在符号链接")
    require(not any(os.path.lexists(GIT / name) for name in (
        "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-apply", "rebase-merge",
        "sequencer", "BISECT_LOG", "nonoclaw-integration", "nonoclaw-integration.json",
        "commondir", "objects/info/alternates", "info/grafts", "HEAD.lock", "packed-refs.lock", "config.lock")),
        "VM Git 正在操作或使用特殊对象库，请处理后再对齐")
    require(git("rev-parse", "--show-toplevel") == os.getcwdb()
            and git("rev-parse", "--show-object-format") == b"sha1"
            and not git("rev-parse", "--shared-index-path")
            and git("config", "--bool", "--get", "core.sparsecheckout", optional=True) != b"true"
            and not git("config", "--get-regexp", r"^(extensions\.refstorage|remote\..*\.promisor)$", optional=True),
            "暂不支持此 VM 仓库布局、稀疏检出或部分克隆")
    require(git("rev-parse", "--is-shallow-repository") == b"false",
            "VM 是浅克隆，请先在 VM 补全历史再对齐")
    for key in ("remote.origin.url", "remote.origin.pushurl"):
        raw = git("config", "--null", "--get-all", key, optional=True)
        if raw:
            require(raw.count(b"\0") == 1 and raw.endswith(b"\0") and origin
                    and repository(raw[:-1].decode()) == repository(origin),
                    "VM origin 与宿主机不一致或存在重复配置，未修改分支")
    worktrees = git("worktree", "list", "--porcelain", "-z").split(b"\0\0")
    require(all(b"branch " + target.encode() not in w.split(b"\0") for w in worktrees[1:]),
            "目标分支在其他 VM 工作树中使用")


def prepare_index(directory, old, head):
    original, scratch = directory / "index", directory / "scratch"
    live = GIT / "index"
    if live.exists():
        require(live.is_file(), "索引不是普通文件")
        original.write_bytes(live.read_bytes())
        scratch.write_bytes(original.read_bytes())
    else:
        require(not old, "VM 索引缺失，请先恢复索引")
        git("read-tree", "--empty", index=scratch)
    require(all(row.startswith(b"H ") for row in git("ls-files", "-v", "-z", index=scratch).split(b"\0") if row),
            "请先处理索引冲突、稀疏检出或隐藏的变更")
    base = old or git("mktree", data=b"").decode()
    diff = ["diff", "--cached", "--name-only", "--no-renames", "-z", "--no-ext-diff", "--no-textconv"]
    require(git(*diff, "--ita-visible-in-index", base, "--", index=scratch)
            == git(*diff, "--ita-invisible-in-index", base, "--", index=scratch),
            "请先处理 git add -N 文件")
    staged = git("write-tree", index=scratch).decode()
    candidate = directory / "candidate"
    git("read-tree", "-i", "-m", "--aggressive", base, staged, head, index=candidate,
        error="无法保留暂存区，未修改分支")
    conflicts = {s.split(b"\t", 1)[1] for s in git("ls-files", "-u", "-z", index=candidate).split(b"\0") if s}
    if conflicts:
        git("restore", "--staged", "--source=" + head, "--pathspec-from-file=-", "--pathspec-file-nul",
            data=b"\0".join(conflicts) + b"\0", index=candidate, error="暂存冲突无法自动处理")
    git("write-tree", index=candidate)
    scratch.unlink()
    return staged, candidate, len(conflicts)


def align_existing(request, old_ref, old, target, tip, head):
    stamp = time.strftime("%Y%m%dT%H%M%S") + "-" + uuid.uuid4().hex[:10]
    directory = GIT / "nonoclaw-align" / stamp
    directory.mkdir(parents=True)
    staged, candidate, count = prepare_index(directory, old, head)
    backup = f"refs/heads/nonoclaw-backup/{stamp}"
    commands = [f"create refs/nonoclaw/align/{stamp}/index {staged}"]
    if old:
        commands.append(f"create {backup}/current {old}")
    if tip:
        commands.append(f"create {backup}/target {tip}")
    commands.append(f"update {target} {head} {tip or ZERO}")
    meta = dict(current=old_ref, previous=old, target=target, previous_target=tip,
                head=head, staged=staged, conflicts=count)
    (directory / "state.json").write_text(json.dumps(meta))
    switching = old_ref != target
    head_lock = GIT / "HEAD.lock"
    locked = False
    try:
        if switching:
            with head_lock.open("x") as f:
                locked = True
                f.write(f"ref: {target}\n")
        require(git("symbolic-ref", "--no-recurse", "HEAD").decode() == old_ref
                and ref_tip(old_ref) == old, "VM 分支已变化，请重新对齐")
        git("update-ref", "--no-deref", "--stdin", data=("\n".join(commands) + "\n").encode(),
            error="无法更新 VM 分支或备份，仓库可能已变化")
        try:
            if switching:
                os.replace(head_lock, GIT / "HEAD")
                locked = False
            os.replace(candidate, GIT / "index")
        except OSError:
            if switching and not locked:
                git("symbolic-ref", "HEAD", old_ref, error=f"请检查分支并从 {directory} 恢复")
            git("update-ref", "--no-deref", target, tip or ZERO, head,
                error=f"请检查分支并从 {directory} 恢复")
            raise
    finally:
        if locked:
            head_lock.unlink(missing_ok=True)
    message = f"已对齐 {request['branch']} · {head[:10]}，原分支和索引备份 {directory}、nonoclaw-backup/{stamp}"
    if count:
        message += f"，{count} 个暂存冲突采用宿主提交，原暂存内容已备份"
    return dict(ok=True, message=message, backup=stamp)


def import_pack(pack, head):
    if pack.tell():
        pack.seek(0)
        git("index-pack", "--stdin", "--fix-thin", "--strict", stream=pack, error="Git 历史包校验失败")
    require(git("cat-file", "-t", head, error="VM 缺少目标提交") == b"commit", "目标不是 Git 提交")
    git("fsck", "--connectivity-only", "--no-dangling", "--no-reflogs", "--no-progress", head,
        error="Git 历史不完整，未修改 VM 分支")


def align(request, pack):
    branch, head, origin = request["branch"], request["head"], request.get("origin")
    target = "refs/heads/" + branch
    require(re.fullmatch("[0-9a-f]{40}", head) and branch != "HEAD" and not branch.startswith("-"),
            "无效的宿主分支或版本")
    git("check-ref-format", target, error="无效的宿主分支")
    if origin:
        repository(origin)
    lock = os.open(".", os.O_DIRECTORY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    if not os.path.lexists(GIT):
        require(not request.get("expected_head") and not request.get("expected_branch"),
                "VM 仓库已变化，请重新对齐")
        with tempfile.TemporaryDirectory(dir=Path.cwd().parent) as sibling:
            original = Path.cwd()
            os.chdir(sibling)
            git("init", "--template=", "-b", branch)
            import_pack(pack, head)
            git("read-tree", head)
            git("update-ref", target, head, ZERO)
            if origin:
                git("remote", "add", "origin", origin)
            os.chdir(original)
            rename = ctypes.CDLL(None).renameat2
            require(rename(-100, os.fsencode(Path(sibling) / GIT), -100, b".git", 1) == 0,
                    "无法发布 VM 仓库，请检查是否已有 .git")
        return restore_documents(request, dict(ok=True, message=f"已导入 {branch} · {head[:10]}，保留现有工作文件"))
    check_repo(origin, target)
    index_lock = GIT / "index.lock"
    with index_lock.open("x"):
        try:
            old_ref = git("symbolic-ref", "--no-recurse", "HEAD", error="请先在 VM 检出本地分支").decode()
            require(old_ref.startswith("refs/heads/"), "请先在 VM 检出本地分支")
            old = ref_tip(old_ref)
            require(request.get("expected_head", old) == old
                    and request.get("expected_branch", old_ref[11:]) == old_ref[11:],
                    "VM 提交或分支已变化，请重新对齐")
            tip = ref_tip(target)
            if old_ref == target and old == head:
                return restore_documents(request, dict(ok=True, message=f"Git 已对齐 {branch} · {head[:10]}"))
            import_pack(pack, head)
            return align_existing(request, old_ref, old, target, tip, head)
        finally:
            index_lock.unlink()


def main():
    request = json.loads(sys.stdin.buffer.readline(8192))
    if request.get("probe"):
        head = request["head"]
        if not os.path.lexists(GIT):
            return dict(head="", branch="", present=False)
        check_repo(request.get("origin"), "refs/heads/" + request["branch"])
        ref = git("symbolic-ref", "--no-recurse", "HEAD", error="请先在 VM 检出本地分支").decode()
        require(ref.startswith("refs/heads/"), "请先在 VM 检出本地分支")
        return dict(head=ref_tip(ref), branch=ref[11:],
                    present=bool(git("rev-parse", "--verify", "--quiet", head + "^{commit}", optional=True)))
    size = request["bytes"]
    require(0 <= size <= 512 * 1024 * 1024, "Git 历史包过大")
    with tempfile.TemporaryFile() as pack:
        while size:
            chunk = sys.stdin.buffer.read(min(size, 1024 * 1024))
            require(chunk, "Git 历史传输中断")
            pack.write(chunk)
            size -= len(chunk)
        return align(request, pack)


os.umask(0o077)
try:
    response = main()
except (BlockingIOError, FileExistsError):
    response = dict(ok=False, message="VM 工作区或 Git 正忙，请稍后重试")
except (UnicodeError, OSError, subprocess.TimeoutExpired, KeyError, TypeError):
    response = dict(ok=False, message="无法对齐 Git，请检查 VM 仓库状态与磁盘空间")
except ValueError as exc:
    response = dict(ok=False, message=str(exc))
print(json.dumps(response))
