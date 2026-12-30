"""Native Git transfers. Preview on a private index, then re-plan before writing."""

INCOMING_REF = "refs/nonoclaw/incoming"


def incoming_stamp(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def incoming_tree(base, patch):
    if not patch:
        return git("rev-parse", base + "^{tree}")
    with tempfile.TemporaryDirectory(dir=".git") as tmp:
        env = dict(os.environ, GIT_INDEX_FILE=os.path.abspath(tmp + "/index"))
        git("-c", "core.hooksPath=/dev/null", "read-tree", base, env=env)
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


def incoming_rows(old, new, allow_metadata_deletes=False):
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
        path_parts = path.split("/")
        metadata_delete = allow_metadata_deletes and after == "000000" and ".nonoclaw" in path_parts
        require(len(rows) < 4096 and not any(p in ("", ".", "..", ".git")
                                            for p in path_parts)
                and (".nonoclaw" not in path_parts or metadata_delete)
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
        return MISSING
    mode = "100755" if os.stat(path).st_mode & stat.S_IXUSR else "100644"
    return mode, git("hash-object", "--path=" + path, "--", path)


def incoming_merge(path, base, local, remote, target):
    if local == base or local == remote:
        return remote
    if remote == base:
        return local
    if any(mode == "000000" for mode, _ in (base, local, remote)):
        return None  # Different additions or deletion against an edit.

    # Regular files have only one independent mode bit, the executable bit.
    mode = remote[0] if local[0] == base[0] else local[0]
    if local[1] in (base[1], remote[1]):
        return mode, remote[1]
    if remote[1] == base[1]:
        return mode, local[1]

    with tempfile.TemporaryDirectory(dir=".git") as tmp:
        env = dict(os.environ, GIT_INDEX_FILE=os.path.abspath(tmp + "/index"))
        git("-c", "core.hooksPath=/dev/null", "read-tree", target, env=env)
        for flags in ([], ["--cached"]):
            driver = git("check-attr", "-z", *flags, "merge", "--", path, env=env).split("\0")[2]
            if driver == "unspecified":
                driver = git("config", "--get", "merge.default", optional=True) or "text"
            if driver not in ("set", "text"):
                return None
        inputs = []
        for _, oid in (local, base, remote):
            if int(git("cat-file", "-s", oid)) > 8 * 1024 * 1024:
                return None
            data = subprocess.check_output(["git", "cat-file", "blob", oid], timeout=25)
            if b"\0" in data:
                return None
            path = Path(tmp) / str(len(inputs))
            path.write_bytes(data)
            inputs.append(path)
        merged = Path(tmp) / "merged"
        with merged.open("wb") as out:
            result = subprocess.run(["git", "merge-file", "-p", *inputs], stdout=out,
                                    stderr=subprocess.DEVNULL, timeout=25)
        if result.returncode:
            return None
        return mode, git("hash-object", "-w", "--no-filters", "--", str(merged))


MISSING = ("000000", "0" * 40)


def incoming_intent(paths):
    if not paths:
        return set()
    # Porcelain reports a removed intent-to-add as a plain worktree deletion.
    def additions(flag):
        return set(git("diff", "--cached", "--no-renames", "--diff-filter=A", "--name-only",
                       "-z", flag, "HEAD", "--", *paths).split("\0"))
    return additions("--ita-visible-in-index") - additions("--ita-invisible-in-index")


def incoming_staged():
    staged = {}
    for row in git("ls-files", "-v", "--stage", "-z").split("\0"):
        if row:
            info, path = row.split("\t", 1)
            flag, mode, oid, stage = info.split()
            require(flag == "H" and stage == "0", "暂不支持稀疏检出或隐藏改动的索引")
            staged[path] = (mode, oid)
    return staged


def incoming_collisions(staged, paths):
    directories = set()
    for path in staged:
        while "/" in path:
            path = path.rsplit("/", 1)[0]
            directories.add(path)
    return {p for p in paths if p in directories or any(str(a) in staged for a in Path(p).parents)}


def incoming_index(entries, env):
    data = "".join(f"{mode} {oid}\t{path}\0" for path, (mode, oid) in entries.items())
    subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "update-index", "-z", "--index-info"],
                   input=data.encode(), env=env, check=True, timeout=30, stderr=subprocess.DEVNULL)


def incoming_overlay(base, entries):
    with tempfile.TemporaryDirectory(dir=".git") as tmp:
        env = dict(os.environ, GIT_INDEX_FILE=os.path.abspath(tmp + "/index"))
        git("-c", "core.hooksPath=/dev/null", "read-tree", base, env=env)
        incoming_index(entries, env)
        return git("write-tree", env=env)


def incoming_snapshot(layers):
    # Keep all four sets of blobs reachable through the existing recovery ref.
    lines = [f"040000 tree {incoming_overlay('--empty', entries)}\t{name}\n"
             for name, entries in layers.items()]
    return subprocess.check_output(["git", "mktree"], input="".join(lines).encode(),
                                   timeout=30).decode().strip()


def incoming_layers(point):
    layers = {name: {} for name in ("index", "work", "next_index", "next_work", "raw", "next_raw")}
    for row in git("ls-tree", "-r", "-z", point).split("\0"):
        if row:
            info, path = row.split("\t", 1)
            name, path = path.split("/", 1)
            mode, kind, oid = info.split()
            require(kind == "blob" and mode in ("100644", "100755"), "恢复点文件类型无效")
            layers[name][path] = (mode, oid)
    return layers


def incoming_raw(path, mode, store=False):
    if mode == "000000":
        return MISSING
    return mode, git("hash-object", *(["-w"] if store else []), "--no-filters", "--", path)


def incoming_bytes(tree, work, raw, result, tracked):
    # Ask Git to materialize the target using its own attributes and filters.
    with tempfile.TemporaryDirectory(dir=".git") as tmp:
        root = os.path.abspath(tmp + "/checkout")
        os.mkdir(root)
        env = dict(os.environ, GIT_INDEX_FILE=os.path.abspath(tmp + "/index"),
                   GIT_DIR=os.path.abspath(".git"), GIT_WORK_TREE=root)
        git("-C", root, "-c", "core.hooksPath=/dev/null", "read-tree", tree, env=env)
        paths = [p for p, v in result.items() if v != work[p] and v != MISSING]
        # Git uses target attributes for tracked paths, falling back to local
        # untracked attribute files in directories without a tracked rule.
        for parent in {a for p in paths for a in Path(p).parents}:
            attr = parent / ".gitattributes"
            if str(attr) not in tracked and attr.is_file() and not attr.is_symlink():
                dest = Path(root) / attr
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(attr, dest)
        if paths:
            git("-C", root, "checkout-index", "--", *paths, env=env)
        return {p: raw[p] if v == work[p] else incoming_raw(str(Path(root) / p), v[0], True)
                for p, v in result.items()}


def incoming_restore_bytes(raw, work, expected):
    for path, value in raw.items():
        if value == MISSING or incoming_raw(path, value[0]) == value:
            continue
        require(incoming_file(path) == work[path] and incoming_raw(path, value[0]) == expected[path],
                "恢复时文件已变化")
        with tempfile.TemporaryDirectory(dir=".git") as folder, open(folder + "/raw", "wb") as tmp:
            subprocess.run(["git", "cat-file", "blob", value[1]], stdout=tmp, check=True, timeout=30)
            os.fchmod(tmp.fileno(), stat.S_IMODE(os.stat(path).st_mode))
            os.replace(tmp.name, path)


def incoming_checkout(old, new, index, expected, expected_index, raw):
    # Lock the real index, but check out the working layer via a private index.
    lock = Path(".git/index.lock")
    with tempfile.TemporaryDirectory(dir=".git") as tmp:
        env = dict(os.environ, GIT_INDEX_FILE=os.path.abspath(tmp + "/index"))
        lock.touch(mode=0o600, exist_ok=False)
        try:
            staged = incoming_staged()
            require(not incoming_collisions(staged, index) and not incoming_intent(index) and
                    all(staged.get(p, MISSING) == v for p, v in expected_index.items()),
                    "暂存区已变化，请重新预览")
            require(all(incoming_file(p) == v and incoming_raw(p, v[0]) == raw[p]
                        for p, v in expected.items()),
                    "文件已变化，请重新预览")
            shutil.copyfile(".git/index", tmp + "/index")
            incoming_index(index, env)
            os.replace(tmp + "/index", lock)
            git("-c", "core.hooksPath=/dev/null", "read-tree", old, env=env)
            git("-c", "core.hooksPath=/dev/null", "update-index", "-q", "--refresh", env=env)
            git("-c", "core.hooksPath=/dev/null", "read-tree", "-u", "-m", old, new, env=env,
                 error="工作树有冲突，已停止更新")
            os.replace(lock, ".git/index")
        except BaseException:
            lock.unlink(missing_ok=True)
            raise


def incoming_backup(view, target, tree, changes, layered):
    # A single ref keeps both versions reachable even after reflog expiration.
    env = dict(os.environ, GIT_AUTHOR_NAME="NonoClaw", GIT_COMMITTER_NAME="NonoClaw",
               GIT_AUTHOR_EMAIL="vm@localhost", GIT_COMMITTER_EMAIL="vm@localhost")
    parents = ["-p", view["head"]]
    if target != view["head"]:
        parents += ["-p", target]
    record = json.dumps(dict(branch=view["branch"], after=target, changes=changes, layered=layered))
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
        return point, point, old, True, None
    require(git("rev-parse", point + "^2") == view["head"], "恢复点无效")
    return point, view["head"], old, False, incoming_layers(point) if record.get("layered") else None


def incoming_execute(action, view):
    source, head = action["source"], view["head"]
    require(head, "请先初始化 VM 仓库并创建提交")
    lock = os.open(".", os.O_DIRECTORY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    undo = source == "rollback"
    changes = source == "changes"
    conflicts, commits = [], []
    point = ""
    old = head
    label = view["branch"]
    saved = None
    if undo:
        point, old, target, changes, saved = incoming_restore(view)
        label = "回滚 " + label
    elif source == "remote":
        require(action["remote"] == view["remote"], "远端已变化，请刷新")
        fetch_origin(view, action)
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
    diverged = False
    local_ahead = 0
    remote_ahead = 0
    if not changes:
        ahead, behind = map(int, git("rev-list", "--left-right", "--count", head + "..." + target).split())
        local_ahead, remote_ahead = ahead, behind
        if not undo and not behind:
            target = head
        elif not undo and ahead:
            diverged = True
            conflicts.append("当前 VM 分支和远端都包含独有提交，请使用“合并远端更新”")
        commit_range = target + ".." + head if undo else head + ".." + target
        commits = git("log", "-100", "--format=%h %s", commit_range).splitlines()
    # Remote/rollback checkouts may legitimately remove metadata files that
    # were committed by an earlier NonoClaw version. Host imports still reject
    # every `.nonoclaw` path so private metadata is never imported from host.
    rows = incoming_rows(old, target, allow_metadata_deletes=source in ("remote", "rollback"))
    staged = incoming_staged()
    collisions = incoming_collisions(staged, rows) | incoming_intent(rows)
    dirty = {f["path"]: f for f in view["files"]}
    files, skipped, merged = [], 0, 0
    layers = dict(index={}, work={}, next_index={}, next_work={})
    for path, (before, after) in rows.items():
        if path in collisions or any(parent.is_symlink() or (parent.exists() and not parent.is_dir())
               for parent in Path(path).parents) or Path(path).is_dir():
            conflicts.append(path)
            continue
        current = incoming_file(path)
        change = dirty.get(path)
        if changes:
            if not undo and current == after:
                skipped += 1
                continue
            if current != before or (change and not (undo and change["x"] in (" ", "?"))):
                conflicts.append(path)
                continue
        else:
            index = staged.get(path, MISSING)
            if saved:
                if (index != saved["next_index"].get(path, MISSING)
                        or current != saved["next_work"].get(path, MISSING)
                        or incoming_raw(path, current[0]) != saved["next_raw"].get(path, MISSING)):
                    conflicts.append(path)
                    continue
                next_index = saved["index"].get(path, MISSING)
                next_work = saved["work"].get(path, MISSING)
            elif index == current == before and not change:
                next_index = next_work = after
            elif current == after and index == before:
                # The worktree already has the remote version. This includes
                # a deletion performed by metadata cleanup. Advance the index
                # without treating the matching worktree as a conflict.
                next_index = next_work = after
                skipped += 1
            elif undo or not change or index[0] not in ("000000", "100644", "100755") or change["y"] == "A":
                conflicts.append(path)
                continue
            else:
                if current != MISSING:
                    require(git("hash-object", "-w", "--path=" + path, "--", path) == current[1],
                            "文件已变化，请重新预览")
                next_index = incoming_merge(path, before, index, after, target)
                next_work = next_index and incoming_merge(path, index, current, next_index, target)
                if not next_work:
                    conflicts.append(path)
                    continue
                if current == after:
                    skipped += 1
                else:
                    merged += 1
            layers["index"][path], layers["work"][path] = index, current
            layers["next_index"][path], layers["next_work"][path] = next_index, next_work
        files.append(path)
    layered = bool(saved or (not changes and (skipped or merged)))
    if layered:
        # read-tree favors tracked attributes, checkout-index can see local overrides.
        for path in dirty:
            if Path(path).name == ".gitattributes" and dirty[path]["x"] != "?" and path not in conflicts:
                if any(Path(path).parent in Path(p).parents for p in files):
                    conflicts.append(path)
    can_apply = bool(files if changes else target != head) and (
        not conflicts or (changes and not undo))
    summary = f"{label} · {len(files)} 个文件 · 跳过 {skipped} 个相同文件"
    if diverged:
        summary = f"远端领先 {remote_ahead} 个提交，本地领先 {local_ahead} 个提交 · 请合并后再更新"
    if layered and not undo:
        summary = f"{label} · {len(files)} 个文件 · 自动对齐 {skipped} 个 · 三方合并 {merged} 个"
    if not changes and target == head:
        summary = label + " · 当前分支已包含所有提交"
    start, finish = old, target
    if layered and can_apply:
        start = incoming_overlay(old, layers["work"])
        finish = incoming_overlay(target, layers["next_work"])
        layers["raw"] = {p: incoming_raw(p, prior[0], True) for p, prior in layers["work"].items()}
        checkout_raw = incoming_bytes(finish, layers["work"], layers["raw"], layers["next_work"], staged.keys() | rows.keys())
        if saved:
            layers["next_raw"] = {p: saved["raw"].get(p, MISSING) for p in files}
        else:
            layers["next_raw"] = checkout_raw
    token = incoming_stamp([source, view["version"], label, old, target, point, files, conflicts, layers])
    if not action["expected"]:
        diff = incoming_diff(start, finish, list(rows)).decode("utf-8", "replace")
        preview = dict(token=token, summary=summary, files=files, conflicts=conflicts,
                       commits=commits, diff=diff, canApply=can_apply,
                       diverged=diverged, localAhead=local_ahead, remoteAhead=remote_ahead)
        return summary, dict(incoming=json.dumps(preview, ensure_ascii=False), version=view["version"])

    require(token == action["expected"], "来源或 VM 已变化，请重新预览")
    require(can_apply, "没有可安全应用的变更")
    patch = incoming_diff(old, target, files, True) if changes else None
    tree = incoming_tree(head, patch) if changes and not undo else git("rev-parse", target + "^{tree}")
    if layered and not undo:
        tree = incoming_snapshot(layers)
    prior = layers["work"] if layered else {p: rows[p][0] for p in files}
    final = layers["next_work"] if layered else {p: rows[p][1] for p in files}
    require(inspect_repo()[0]["version"] == view["version"] and
            all(incoming_file(p) == prior[p] for p in files), "确认期间文件已变化，请重新预览")
    if changes:
        check = subprocess.run(["git", "apply", "--check", "--binary", "--whitespace=nowarn", "-"],
                               input=patch, capture_output=True, timeout=90)
        require(check.returncode == 0, "补丁与当前文件冲突，请重新检查")
    if not undo:
        point = incoming_backup(view, head if changes else target, tree, changes, layered)
    # Prepare locks for both refs before touching the index or worktree.
    previous = git("rev-parse", "-q", "--verify", INCOMING_REF, optional=True)
    applied = False
    recovery = None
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
            elif layered:
                # Pin the snapshot independently before the first worktree write.
                # A failed checkout aborts the main ref transaction.
                ref = "refs/nonoclaw/recovery/" + point
                git("-c", "core.hooksPath=/dev/null", "update-ref", ref, point)
                recovery = ref
                incoming_checkout(start, finish, layers["next_index"], prior, layers["index"], layers["raw"])
                if undo:
                    incoming_restore_bytes(layers["next_raw"], final, checkout_raw)
                require(all(incoming_raw(p, final[p][0]) == layers["next_raw"][p] for p in files),
                        "工作文件字节与预览不一致")
            else:
                git("read-tree", "-u", "-m", head, target, error="工作树有冲突，已停止更新")
            applied = True
            require(all(incoming_file(p) == final[p] for p in files),
                    "应用后文件与预览不一致，请检查工作树")
            send("commit")
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        if recovery and not applied:
            raise ValueError(f"更新中断，请核对工作树。恢复快照 {recovery}") from exc
        if not applied:
            raise
        # The writer has exited. Check actual refs before compensating a late failure.
        active = git("rev-parse", "-q", "--verify", INCOMING_REF, optional=True)
        actual = git("rev-parse", "refs/heads/" + view["branch"])
        wanted = "" if undo else point
        if (changes and active != wanted) or (not changes and actual == head):
            if changes:
                if not all(incoming_file(p) == final[p] for p in files):
                    if not undo and active == previous:
                        git("-c", "core.hooksPath=/dev/null", "update-ref", "--create-reflog",
                            INCOMING_REF, point, previous or "0" * 40)
                    raise ValueError("应用后文件内容不同，已保留恢复点，请核对工作树")
                reverse = subprocess.run(["git", "apply", "--reverse", "--binary", "--whitespace=nowarn", "-"],
                                         input=patch, capture_output=True, timeout=90)
                require(not reverse.returncode, "恢复补丁失败，请检查工作树")
            elif layered:
                incoming_checkout(finish, start, layers["index"], final, layers["next_index"], layers["next_raw"])
                reverse_raw = incoming_bytes(start, final, layers["next_raw"], prior, staged.keys() | rows.keys())
                incoming_restore_bytes(layers["raw"], prior, reverse_raw)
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
    if recovery:
        with contextlib.suppress(OSError, ValueError, subprocess.SubprocessError):
            git("-c", "core.hooksPath=/dev/null", "update-ref", "-d", recovery, point)
    return ("已回滚" if undo else "已应用，已保存恢复点") + " · " + summary
