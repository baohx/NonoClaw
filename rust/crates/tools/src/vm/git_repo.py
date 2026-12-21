"""Guest-only worktrees. Never populate a gitlink in the synchronized checkout."""


def repo_root():
    key = hashlib.sha256(os.fsencode(os.getcwd())).hexdigest()[:20]
    root = Path.home() / ".nonoclaw-worktrees" / key
    require(root.resolve() == root and Path.cwd() not in root.parents,
            "工作树目录必须位于同步项目之外")
    return root


def repo_trees():
    result = []
    root = repo_root()
    for record in git("worktree", "list", "--porcelain", "-z").split("\0\0"):
        if not record:
            continue
        fields = dict(item.partition(" ")[::2] for item in record.split("\0"))
        path = Path(fields["worktree"])
        branch = fields.get("branch", "").removeprefix("refs/heads/")
        managed = (path.parent == root and path.name.startswith("nc-")
                   and path.resolve() == path and path.is_dir()
                   and "locked" not in fields and "prunable" not in fields)
        result.append(dict(path=str(path), head=fields.get("HEAD", ""), branch=branch,
                           managed=managed, main=path == Path.cwd()))
    return result


def repo_modules(path):
    modules = []
    for row in git("-C", path, "ls-files", "--stage", "-z").split("\0"):
        if not row.startswith("160000 "):
            continue
        fields, name = row.split("\t", 1)
        require(len(modules) < 200, "子模块过多，请在 VM 内检查")
        target = Path(path) / name
        head = ""
        if target.resolve() == target and (target / ".git").is_file():
            head = git("-C", str(target), "rev-parse", "--verify", "--quiet", "HEAD", optional=True)
        modules.append(dict(path=name, sha=fields.split()[1], head=head))
    return modules


def repo_clean(path):
    metadata = Path(git("-C", path, "rev-parse", "--absolute-git-dir"))
    require(not any((metadata / name).exists() for name in
                    ("MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-apply",
                     "rebase-merge", "sequencer", "BISECT_LOG")), "请先完成工作树中的 Git 操作")
    require(not git("-C", path, "status", "--porcelain=v1", "-z", "--ignored",
                    "--untracked-files=all", "--ignore-submodules=all")
            and not any(s and not s.startswith("H ") for s in
                        git("-C", path, "ls-files", "-v", "-z").split("\0")),
            "工作树含改动、忽略文件或隐藏索引项，请在 VM 检查")


def repo_update(path, module):
    repo_clean(path)
    name = module["path"]
    target = Path(path) / name
    require(target.resolve() == target and not name.startswith("-") and
            all(p not in ("", ".", "..", ".git") for p in name.split("/")),
            "不支持的子模块路径")
    cfg = ["-C", path, "config", "--no-includes", "--blob", "HEAD:.gitmodules", "-z"]
    mappings = git(*cfg, "--get-regexp", r"^submodule\..*\.path$").split("\0")
    keys = [s.partition("\n")[0][:-5] for s in mappings if s.partition("\n")[2] == name]
    require(len(keys) == 1 and re.fullmatch(r"submodule\.[A-Za-z0-9_][A-Za-z0-9_./-]*", keys[0])
            and ".." not in keys[0].split("/"), "子模块配置无效")
    key = keys[0] + ".url"
    url = validate_remote(git(*cfg, "--get-all", key).removesuffix("\0"))
    require(git("-C", path, "ls-remote", "--get-url", url) == url,
            "VM 配置重写了子模块地址")
    if module["head"]:
        repo_clean(str(target))
        require(git("-C", str(target), "remote", "get-url", "--all", "origin") == url
                and git("-C", str(target), "rev-parse", "--show-toplevel") == str(target),
                "现有子模块与目标仓库不符")
        require(not git("-C", str(target), "symbolic-ref", "--quiet", "HEAD", optional=True)
                and not git("-C", str(target), "rev-list", "-1", "HEAD", "--not", "--remotes"),
                "子模块存在分支或未推送提交，请在 VM 中处理")
    else:
        require(not target.exists() or (target.is_dir() and not any(target.iterdir())),
                "子模块目录非空，已取消")
        metadata = Path(git("-C", path, "rev-parse", "--absolute-git-dir")) / "modules" / keys[0][10:]
        require(not metadata.exists() and metadata.resolve() == metadata, "已有子模块元数据，请在 VM 中检查")
    os.environ["GIT_ALLOW_PROTOCOL"] = "file" if url.startswith("/") else "https:ssh"
    git("-C", path, "-c", key + "=" + url, "-c", "core.hooksPath=/dev/null",
        "-c", "submodule.recurse=false", "submodule", "update", "--init", "--checkout",
        "--", name, timeout=100, error="子模块更新失败，请核对 VM 网络、凭证及目录状态")
    require(git("-C", str(target), "rev-parse", "HEAD") == module["sha"], "子模块提交未确认")


def repo_action(op, args, view):
    trees = repo_trees()
    path = args.get("path", os.getcwd())
    message = "已读取 VM 工作树与子模块"
    if op == "repo_create":
        ref = args.get("ref")
        if ref:
            require(ref.startswith("refs/heads/") and ref in view["refs"], "请选择本地分支")
            branch = ref[11:]
            add = ["--"]
            start = branch
        else:
            branch = args["branch"]
            require(view["head"] and "refs/heads/" + branch not in view["refs"], "请先提交或换一个新分支名")
            git("check-ref-format", "refs/heads/" + branch, error="分支名无效")
            add = ["-b", branch, "--"]
            start = view["head"]
        require(branch not in [tree["branch"] for tree in trees] and not branch.startswith("-")
                and branch != "HEAD", "分支已占用或名称不支持")
        root = repo_root()
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        path = tempfile.mkdtemp(prefix="nc-", dir=root)
        try:
            git("-c", "submodule.recurse=false", "worktree", "add", *add, path, start,
                error="工作树创建失败，请检查分支和磁盘空间")
        except Exception:
            if os.path.isdir(path) and not os.listdir(path):
                os.rmdir(path)
            raise
        message = "已在 VM 创建独立工作树"
        trees = repo_trees()
    tree = next((t for t in trees if t["path"] == path), None)
    require(tree and (tree["main"] or tree["managed"]), "请选择本项目受管工作树")
    if op in ("repo_remove", "repo_update"):
        require(tree["managed"] and tree["head"] == args["head"] and
                git("-C", path, "rev-parse", "--show-toplevel") == path and
                git("-C", path, "rev-parse", "--path-format=absolute", "--git-common-dir")
                == str(Path.cwd() / ".git"), "工作树已变化，请重新检查")
        if op == "repo_remove":
            require(tree["branch"], "请先在 VM 为游离提交建立分支")
            repo_clean(path)
            require(not (Path(git("-C", path, "rev-parse", "--absolute-git-dir")) / "modules").exists(),
                    "工作树包含子模块元数据，请在 VM 中手动检查")
            git("worktree", "remove", "--", path,
                error="无法移除，请在 VM 中核对子模块及未保存改动")
            message, path, trees = "已移除工作树，保留分支", os.getcwd(), repo_trees()
        else:
            module = next((m for m in repo_modules(path) if m == args["module"]), None)
            require(module, "子模块状态已变化，请重新检查")
            repo_update(path, module)
            message = "已按工作树索引检出子模块"
    else:
        require(op in ("repo_list", "repo_create"), "不支持的仓库操作")
    return message, dict(trees=trees, selected=path, modules=repo_modules(path))
