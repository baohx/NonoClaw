"""Patch bytes are always generated inside the guest. Clients select a digest."""


def diff_read(path, staged, untracked):
    args = ["git", "--literal-pathspecs", "-c", "core.quotePath=true", "diff",
            "--no-ext-diff", "--no-textconv", "--no-color", "--no-renames",
            "--src-prefix=a/", "--dst-prefix=b/", "--no-relative", "--unified=3",
            "--output-indicator-new=+", "--output-indicator-old=-", "--output-indicator-context= "]
    args += ["--no-index", "--", "/dev/null", path] if untracked else [
        *(["--cached"] if staged else []), "--", path]
    with subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        data = proc.stdout.read(256 * 1024 + 1)
        if len(data) > 256 * 1024:
            proc.kill()
            raise ValueError("差异超过 256 KiB，请在 VM 查看")
        require(proc.wait(timeout=10) in ((0, 1) if untracked else (0,)), "无法生成差异")
    parts = re.split(b"(?m)(?=^@@ )", data)
    require(len(parts) <= 501, "区块过多，请在 VM 查看")
    return parts[0], parts[1:]


def diff_backups():
    root = Path(".git/nonoclaw-restore")
    require(not root.is_symlink(), "备份目录异常")
    root.mkdir(mode=0o700, exist_ok=True)
    return root


def diff_list():
    entries = sorted((p for p in diff_backups().iterdir() if re.fullmatch("[0-9a-f]{32}", p.name)
                      and p.is_file() and not p.is_symlink()), key=lambda p: p.stat().st_mtime_ns, reverse=True)
    backups = []
    for entry in entries[:50]:
        with entry.open("rb") as stream:
            meta = json.loads(stream.readline(32768))
        backups.append(dict(id=entry.name, path=meta["path"], time=int(entry.stat().st_mtime)))
    return dict(backups=backups)


def diff_guard(path, checkout, view):
    if checkout:
        lock = os.open(".", os.O_DIRECTORY)
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    old = fingerprint(path)
    if checkout:
        require(old, "文件已不存在")
        mode = "100755" if os.stat(path).st_mode & stat.S_IXUSR else "100644"
        request = dict(checkout={path: [old, mode, mode]})
    else:
        request = dict(check={path: old})
    print(json.dumps(request), flush=True)
    require(sys.stdin.buffer.readline() == b"ok\n", "宿主机未确认文件基线")
    require(inspect_repo()[0]["version"] == view["version"] and fingerprint(path) == old,
            "校验期间文件已变化，请刷新")
    return old


def diff_recover(args, view):
    key = args["id"]
    require(re.fullmatch("[0-9a-f]{32}", key), "备份编号无效")
    entry = diff_backups() / key
    require(not entry.is_symlink() and entry.is_file(), "找不到备份")
    data = entry.read_bytes()
    require(hashlib.sha256(data).hexdigest()[:32] == key, "备份校验失败")
    header, _, original = data.partition(b"\n")
    meta = json.loads(header)
    path = meta["path"]
    require(not os.path.isabs(path) and not set(path.split("/")) & {"", ".", "..", ".git"},
            "备份文件路径异常")
    require(meta["branch"] == view["branch"] and meta["head"] == view["head"]
            and meta["after"] == diff_guard(path, True, view),
            "还原后分支或文件已改变，拒绝覆盖")
    diff_replace(path, original, meta["after"])
    return "已撤销还原", {}


def diff_replace(path, data, old):
    with tempfile.NamedTemporaryFile(dir=".git", delete=False) as stream:
        try:
            stream.write(data)
            stream.flush()
            os.fchmod(stream.fileno(), os.stat(path).st_mode & 0o777)
            require(fingerprint(path) == old, "文件已改变，拒绝覆盖")
            os.replace(stream.name, path)
        finally:
            Path(stream.name).unlink(missing_ok=True)


def diff_action(op, args, view):
    if op == "diff_backups":
        return "显示最近 50 条还原记录", diff_list()
    if op == "diff_recover":
        return diff_recover(args, view)
    require(op in ("diff_preview", "diff_stage", "diff_unstage", "diff_restore"), "未知差异操作")
    path, staged = args["path"], args["staged"]
    row = next((f for f in view["files"] if f["path"] == path), None)
    require(row and type(staged) is bool, "请重新选择变更")
    status = row["x" if staged else "y"]
    require(status != " " and not (staged and status == "?"), "所选区域没有变更")
    old = diff_guard(path, op == "diff_restore", view)
    prefix, chunks = diff_read(path, staged, status == "?")
    editable = status == "M" and b"\nold mode " not in prefix
    hunks = [dict(id=hashlib.sha256(prefix + chunk).hexdigest(), patch=chunk.decode()) for chunk in chunks]
    if op == "diff_preview":
        return "已读取 VM 差异", dict(path=path, staged=staged, header=prefix.decode(), hunks=hunks,
                                     editable=editable and bool(chunks))
    require(editable and staged == (op == "diff_unstage"), "不支持此分块操作")
    patch = next((prefix + c for c, h in zip(chunks, hunks) if h["id"] == args["id"]), None)
    require(patch, "区块已改变，请重新预览")
    cmd = ["git", "apply", "--whitespace=nowarn"]
    if op == "diff_restore":
        require(os.stat(path).st_size <= 8 * 1024 * 1024, "还原仅支持 8 MiB 以内文件")
        original = Path(path).read_bytes()
        require(hashlib.sha256(original).hexdigest() == old, "文件已改变")
        # Apply to a private copy. Publish only once a verified undo record exists.
        with tempfile.TemporaryDirectory(dir=".git") as tmp:
            target = Path(tmp, path)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(original)
            result = subprocess.run(cmd + ["--reverse"], cwd=tmp, input=patch,
                                    stderr=subprocess.DEVNULL, timeout=15)
            require(result.returncode == 0, "无法还原，请重新预览")
            updated = target.read_bytes()
        meta = dict(path=path, branch=view["branch"], head=view["head"],
                    after=hashlib.sha256(updated).hexdigest())
        record = json.dumps(meta).encode() + b"\n" + original
        entry = diff_backups() / hashlib.sha256(record).hexdigest()[:32]
        with tempfile.NamedTemporaryFile(dir=entry.parent, delete=False) as backup:
            backup.write(record)
            backup.flush()
            os.fsync(backup.fileno())
            os.replace(backup.name, entry)
        diff_replace(path, updated, old)
        return "已备份并还原此块", diff_list()
    result = subprocess.run(cmd + ["--cached"] + (["--reverse"] if staged else []), input=patch,
                            stderr=subprocess.DEVNULL, timeout=15)
    require(result.returncode == 0, "暂存区已改变，请重新预览")
    return ("已撤销此块暂存" if staged else "已暂存此块"), {}
