"""Native Git transfers. Preview on a private index, then re-plan before writing."""

INCOMING_REF = "refs/nonoclaw/incoming"


def incoming_stamp(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def incoming_tree(base, patch):
    if not patch:
        return git("rev-parse", base + "^{tree}")
    with tempfile.TemporaryDirectory(dir=".git") as tmp:
        env = dict(os.environ, GIT_INDEX_FILE=os.path.abspath(tmp + "/index"))
        git("read-tree", base, env=env)
        result = subprocess.run(["git", "apply", "--cached", "--binary", "--whitespace=nowarn", "-"],
                                env=env, input=patch, capture_output=True, timeout=60)
        require(not result.returncode, "无法在原始提交上重建补丁，请先导入宿主机提交")
        return git("write-tree", env=env)


def incoming_diff(old, new, paths, binary=False):
    if not paths:
        return b""
    args = ["--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", "--no-color",
            "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", "--full-index"]
    if binary:
        args.append("--binary")
    limit = 128 * 1024 * 1024 if binary else 128 * 1024
    with subprocess.Popen(["git", *args, old, new, "--", *paths], stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        data = proc.stdout.read(limit + 1)
        if len(data) > limit:
            proc.kill()
            require(not binary, "补丁过大，已停止")
            return data[:limit] + "\n… 差异预览已截断".encode()
        require(proc.wait(timeout=30) == 0, "生成差异失败")
        return data


def incoming_rows(old, new):
    raw = git("diff-tree", "-r", "--raw", "--no-abbrev", "--no-renames", "-z", old, new)
    rows = {}
    parts = iter(raw.split("\0"))
    for row in parts:
        if not row:
            continue
        path = next(parts)
        before, after, a, b, _ = row[1:].split()
        require({before, after} <= {"000000", "100644", "100755"},
                "不支持导入符号链接或子模块")
        require(len(rows) < 4096 and not any(p in ("", ".", "..", ".git", ".nonoclaw")
                                            for p in path.split("/"))
                and not any(ord(c) < 32 for c in path), "路径异常或变更文件过多")
        rows[path] = ((before, a), (after, b))
    if rows:
        require(sum(len(p.encode()) + 1 for p in rows) < 96000, "变更路径总长度超出限制")
        print(json.dumps(dict(check=dict.fromkeys(rows))), flush=True)
        require(sys.stdin.buffer.readline() == b"ok\n", "路径校验失败")
    return rows


def incoming_file(path):
    digest = fingerprint(path)
    if digest is None:
        return ("000000", "0" * 40)
    mode = "100755" if os.stat(path).st_mode & stat.S_IXUSR else "100644"
    return mode, git("hash-object", "--path=" + path, "--", path)


def incoming_backup(view, target, tree, changes):
    # A single ref keeps both versions reachable even after reflog expiration.
    env = dict(os.environ, GIT_AUTHOR_NAME="NonoClaw", GIT_COMMITTER_NAME="NonoClaw",
               GIT_AUTHOR_EMAIL="vm@localhost", GIT_COMMITTER_EMAIL="vm@localhost")
    parents = ["-p", view["head"]]
    if target != view["head"]:
        parents += ["-p", target]
    record = json.dumps(dict(branch=view["branch"], after=target, changes=changes))
    point = git("commit-tree", tree, *parents, "-m", record, env=env)
    return point


def incoming_restore(view):
    point = git("rev-parse", "-q", "--verify", INCOMING_REF, optional=True)
    require(point, "没有可回滚的更新或导入")
    record = json.loads(git("show", "-s", "--format=%B", point))
    require(record["branch"] == view["branch"] and record["after"] == view["head"],
            "分支或提交已变化，已阻止回滚")
    old = git("rev-parse", point + "^1")
    if record["changes"]:
        require(old == view["head"], "恢复点与当前提交不匹配")
        return point, point, old, True
    require(git("rev-parse", point + "^2") == view["head"], "恢复点无效")
    return point, view["head"], old, False


def incoming_execute(action, view):
    source, head = action["source"], view["head"]
    require(head, "请先初始化 VM 仓库并创建提交")
    lock = os.open(".", os.O_DIRECTORY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    undo = source == "rollback"
    changes = source == "changes"
    require(all(not s or s.startswith("H ") for s in git("ls-files", "-v", "-z").split("\0")),
            "暂不支持稀疏检出或隐藏改动的索引")
    conflicts, commits = [], []
    point = ""
    old = head
    label = view["branch"]
    if undo:
        point, old, target, changes = incoming_restore(view)
        label = "回滚 " + label
    elif source == "remote":
        require(action["remote"] == view["remote"], "远端已变化，请刷新")
        fetch_origin(view)
        view, _ = inspect_repo()
        require(view["head"] == head and view["branch"] == label, "获取期间分支已变化")
        target = view["refs"].get("refs/remotes/origin/" + label)
        require(target, "远端没有同名分支")
        label = "origin/" + label
    else:
        meta = action["host"]
        remote = checked_origin()
        require(remote == view["remote"] and not remote.startswith("/") and
                re.split(r"github\.com[:/]", remote)[-1].removesuffix(".git").lower() == meta["origin"],
                "宿主机和 VM 仓库不一致")
        label = "宿主机 " + meta["branch"]
        target = meta["head"]
        require(re.fullmatch("[0-9a-f]{40}", target), "宿主机提交无效")
        if changes:
            old = target
            git("merge-base", "--is-ancestor", old, head, error="请先导入宿主机提交，或处理分叉")
            target = incoming_tree(old, action["data"])
        elif action["data"]:
            with tempfile.NamedTemporaryFile(dir=".git") as bundle:
                bundle.write(action["data"])
                bundle.flush()
                git("bundle", "verify", bundle.name, error="提交包校验失败")
                git("bundle", "unbundle", bundle.name, timeout=90, error="无法解包提交")
    if not changes:
        ahead, behind = map(int, git("rev-list", "--left-right", "--count", head + "..." + target).split())
        if not undo and not behind:
            target = head
        elif not undo and ahead:
            conflicts.append("分支已分叉，请预演合并并处理分歧")
        commit_range = target + ".." + head if undo else head + ".." + target
        commits = git("log", "-100", "--format=%h %s", commit_range).splitlines()
    rows = incoming_rows(old, target)
    dirty = {f["path"]: f for f in view["files"]}
    files, skipped = [], 0
    for path, (before, after) in rows.items():
        if any(parent.is_symlink() or (parent.exists() and not parent.is_dir())
               for parent in Path(path).parents) or Path(path).is_dir():
            conflicts.append(path)
            continue
        current = incoming_file(path)
        if changes and not undo and current == after:
            skipped += 1
            continue
        # Never overwrite a staged change, a later edit, or an ignored file.
        change = dirty.get(path)
        if current != before or (change and not (undo and changes and change["x"] in (" ", "?"))):
            conflicts.append(path)
        else:
            files.append(path)
    can_apply = bool(files if changes else target != head) and (
        not conflicts or (changes and not undo))
    token = incoming_stamp([source, view["version"], label, old, target, point, files, conflicts])
    summary = f"{label} · {len(files)} 个文件 · 跳过 {skipped} 个相同文件"
    if not changes and target == head:
        summary = label + " · 当前分支已包含所有提交"
    if not action["expected"]:
        diff = incoming_diff(old, target, list(rows)).decode("utf-8", "replace")
        preview = dict(token=token, summary=summary, files=files, conflicts=conflicts,
                       commits=commits, diff=diff, canApply=can_apply)
        return summary, dict(incoming=json.dumps(preview, ensure_ascii=False), version=view["version"])

    require(token == action["expected"], "来源或 VM 已变化，请重新预览")
    require(can_apply, "没有可安全应用的变更")
    patch = incoming_diff(old, target, files, True) if changes else None
    tree = incoming_tree(head, patch) if changes and not undo else git("rev-parse", target + "^{tree}")
    require(inspect_repo()[0]["version"] == view["version"] and
            all(incoming_file(p) == rows[p][0] for p in files), "确认期间文件已变化，请重新预览")
    if changes:
        check = subprocess.run(["git", "apply", "--check", "--binary", "--whitespace=nowarn", "-"],
                               input=patch, capture_output=True, timeout=90)
        require(check.returncode == 0, "补丁与当前文件冲突，请重新检查")
    if not undo:
        point = incoming_backup(view, head if changes else target, tree, changes)
    # Prepare locks for both refs before touching the index or worktree.
    previous = git("rev-parse", "-q", "--verify", INCOMING_REF, optional=True)
    applied = False
    try:
        with subprocess.Popen(["git", "-c", "core.hooksPath=/dev/null", "update-ref",
                               "--create-reflog", "--stdin"], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True) as txn:
            def send(command):
                txn.stdin.write(command + "\n")
                txn.stdin.flush()
                require(txn.stdout.readline().strip() == command + ": ok", "无法锁定或更新恢复点，请检查仓库")
            send("start")
            txn.stdin.write(f"{'delete' if undo else 'update'} {INCOMING_REF} {point}\n")
            if not changes:
                txn.stdin.write(f"update refs/heads/{view['branch']} {target} {head}\n")
            send("prepare")
            if changes:
                result = subprocess.run(["git", "apply", "--binary", "--whitespace=nowarn", "-"],
                                        input=patch, capture_output=True, timeout=90)
                require(result.returncode == 0, "应用补丁失败，请核对 VM 文件和恢复点")
            else:
                git("read-tree", "-u", "-m", head, target, error="工作树有冲突，已停止更新")
            applied = True
            require(all(incoming_file(p) == rows[p][1] for p in files),
                    "应用后文件与预览不一致，请检查工作树")
            send("commit")
    except (OSError, ValueError, subprocess.SubprocessError):
        if not applied:
            raise
        # The writer has exited. Check actual refs before compensating a late failure.
        active = git("rev-parse", "-q", "--verify", INCOMING_REF, optional=True)
        actual = git("rev-parse", "refs/heads/" + view["branch"])
        wanted = "" if undo else point
        if (changes and active != wanted) or (not changes and actual == head):
            if changes:
                if not all(incoming_file(p) == rows[p][1] for p in files):
                    if not undo and active == previous:
                        git("-c", "core.hooksPath=/dev/null", "update-ref", "--create-reflog",
                            INCOMING_REF, point, previous or "0" * 40)
                    raise ValueError("应用后文件内容不同，已保留恢复点，请核对工作树")
                reverse = subprocess.run(["git", "apply", "--reverse", "--binary", "--whitespace=nowarn", "-"],
                                         input=patch, capture_output=True, timeout=90)
                require(not reverse.returncode, "恢复补丁失败，请检查工作树")
            else:
                git("read-tree", "-u", "-m", target, head, error="恢复失败，请核对索引和工作树")
            if active == wanted and previous != active:
                if previous:
                    git("-c", "core.hooksPath=/dev/null", "update-ref", INCOMING_REF, previous, active or "0" * 40)
                else:
                    git("-c", "core.hooksPath=/dev/null", "update-ref", "-d", INCOMING_REF, active)
        elif not changes and actual == target and active != wanted and not undo:
            git("-c", "core.hooksPath=/dev/null", "update-ref", INCOMING_REF, point, active or "0" * 40)
        raise
    return ("已回滚" if undo else "已应用，已保存恢复点") + " · " + summary
