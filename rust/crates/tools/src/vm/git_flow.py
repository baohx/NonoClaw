"""Guest-local operation receipts, stashes and disposable integration worktree."""
import sqlite3
import time
import uuid

FLOW_DIR = ".git/nonoclaw-integration"
FLOW_FILE = ".git/nonoclaw-integration.json"


def journal():
    path = ".git/nonoclaw-operations.sqlite"
    require(not os.path.islink(path) and not os.path.islink(".git"), "记录路径异常")
    db = sqlite3.connect(path)
    db.execute("""CREATE TABLE IF NOT EXISTS operations (
        id TEXT PRIMARY KEY, op TEXT, started INTEGER, status TEXT, before_sha TEXT, after_sha TEXT)""")
    return db


def journal_rows():
    with journal() as db:
        db.row_factory = sqlite3.Row
        return [dict(r) for r in db.execute("SELECT * FROM operations ORDER BY rowid DESC LIMIT 30")]


def logged_execute(action):
    if action["kind"] in ("inspect", "publish_preview") or action.get("preview"):
        return execute(action)
    if action["kind"] in ("init", "import"):
        result = execute(action)
        head = git("rev-parse", "-q", "--verify", "HEAD", optional=True)
        with journal() as db:
            db.execute("INSERT INTO operations VALUES (?,?,?,'ok','',?)",
                       (str(uuid.uuid4()), action["kind"], int(time.time()), head))
        return result
    op = action.get("op", action["kind"])
    require(re.fullmatch("[a-z_]{1,40}", op), "无效操作")
    request = action.get("request_id", str(uuid.uuid4()))
    require(re.fullmatch("[a-f0-9-]{36}", request), "无效请求编号")
    before = inspect_repo()[0]["head"]
    db = journal()
    with db:
        inserted = db.execute("INSERT OR IGNORE INTO operations VALUES (?,?,?,'pending',?,NULL)",
                              (request, op, int(time.time()), before))
        require(inserted.rowcount, "此请求已受理，请查看操作记录并核对结果，勿重复操作")
    status = "unconfirmed"
    try:
        result = execute(action)
        status = "ok"
        return result
    finally:
        head = git("rev-parse", "-q", "--verify", "HEAD", optional=True)
        with db:
            db.execute("UPDATE operations SET status=?,after_sha=? WHERE id=?", (status, head, request))


def work(*args, **kwargs):
    return git("-C", FLOW_DIR, "-c", "rebase.updateRefs=false", "-c", "rerere.enabled=false",
               "-c", "rebase.autoStash=false", "-c", "core.hooksPath=/dev/null", *args, **kwargs)


def conflict_rows():
    rows = {}
    for row in work("ls-files", "-u", "-z").split("\0"):
        if row:
            info, path = row.split("\t", 1)
            mode, oid, stage = info.split()
            rows.setdefault(path, {})[stage] = (mode, oid)
    return rows


def flow_status():
    stashes = [s for s in git("stash", "list", "-50", "--format=%H").splitlines() if s]
    extra = {"stashes": stashes}
    if not os.path.exists(FLOW_FILE):
        return extra
    require(not os.path.islink(FLOW_FILE), "操作记录路径异常")
    state = json.loads(Path(FLOW_FILE).read_text())
    flow = extra["flow"] = {**state, "phase": "interrupted"}
    if not os.path.isdir(FLOW_DIR):
        return extra
    require(not os.path.islink(FLOW_DIR) and work("rev-parse", "--show-toplevel") == os.path.abspath(FLOW_DIR)
            and Path(work("rev-parse", "--path-format=absolute", "--git-common-dir")) == Path.cwd()/".git",
            "临时工作树异常")
    flow["result"] = work("rev-parse", "HEAD")
    rows = conflict_rows()
    flow["index"] = hashlib.sha256(work("ls-files", "--stage", "-z").encode()).hexdigest()
    if rows:
        path, stages = next(iter(rows.items()))
        flow.update(phase="conflict", count=len(rows), path=path)
        if all(mode in ("100644", "100755") and int(work("cat-file", "-s", oid)) <= 30000
               for mode, oid in stages.values()):
            texts = {}
            for stage, (_, oid) in stages.items():
                raw = subprocess.check_output(["git", "cat-file", "blob", oid], timeout=10)
                if b"\0" in raw:
                    break
                try:
                    texts[stage] = raw.decode()
                except UnicodeError:
                    break
            else:
                flow["texts"] = texts
    elif os.path.exists(work("rev-parse", "--absolute-git-dir") + (
            "/MERGE_HEAD" if state["mode"] == "merge" else "/rebase-merge")):
        flow.update(phase="continue")
    elif state.get("started") and not work("status", "--porcelain"):
        flow.update(phase="ready")
    return extra


def store_flow(state):
    with tempfile.NamedTemporaryFile("w", dir=".git", delete=False) as f:
        json.dump(state, f)
    os.replace(f.name, FLOW_FILE)


def finish_flow():
    if os.path.isdir(FLOW_DIR):
        work("rev-parse", "--git-dir")
        git("worktree", "remove", "--force", FLOW_DIR)
    Path(FLOW_FILE).unlink()


def flow_action(op, args, view):
    flow = view["extra"].get("flow")
    os.environ["GIT_EDITOR"] = "true"
    if op in ("flow_merge", "flow_rebase"):
        require(all(not row or row.startswith("H ") for row in git("ls-files", "-v", "-z").split("\0")),
                "索引隐藏改动或启用了稀疏检出")
        ref = args["target"]
        require(not flow and view["head"] and not view["files"] and ref in view["refs"]
                and not os.path.lexists(FLOW_DIR), "请先清理工作区并选择有效分支")
        require(view["name"] and view["email"], "请在 VM 配置 Git 作者姓名和邮箱")
        target = view["refs"][ref]
        require(git("merge-base", view["head"], target), "缺少共同历史")
        mode = op[5:]
        if mode == "rebase":
            require(not git("rev-list", "--merges", target+"..HEAD"), "变基会展开合并提交，请改用合并")
        state = dict(mode=mode, base=view["head"], branch=view["branch"], target=target, ref=ref)
        git("-c", "core.hooksPath=/dev/null", "worktree", "add", "--detach", FLOW_DIR, view["head"])
        store_flow(state)
        cmd = ["merge", "--no-edit", "--ff", target] if mode == "merge" else ["rebase", "--merge", target]
        work(*cmd, optional=True, timeout=90)
        if not conflict_rows():
            require(work("merge-base", "--is-ancestor", target, "HEAD") == "", "集成未完成")
        store_flow(dict(state, started=True))
        return "已在独立工作树预演，请核对结果", {}
    require(flow, "没有待处理的操作")
    if op == "flow_abort":
        finish_flow()
        return "已取消预演，原分支保留", {}
    if op == "flow_resolve":
        require(flow["phase"] == "conflict" and flow.get("texts") and args["path"] == flow["path"],
                "当前冲突不支持文本编辑")
        path, choice = flow["path"], args["choice"]
        require(choice in ("2", "3", "manual"), "无效选择")
        if choice == "manual":
            file = Path(FLOW_DIR, path)
            require(file.resolve() == Path.cwd()/file and file.is_file() and not file.is_symlink()
                    and isinstance(args["text"], str) and "\0" not in args["text"], "无法写入冲突文件")
            file.write_text(args["text"])
        elif choice not in flow["texts"]:
            work("rm", "--", path)
            return "已选择删除", {}
        else:
            work("checkout", "--ours" if choice == "2" else "--theirs", "--", path)
        work("add", "--", path)
        return "已保存冲突处理结果", {}
    if op == "flow_continue":
        require(flow["phase"] == "continue", "请先解决所有冲突")
        if flow["mode"] == "merge":
            work("commit", "--no-edit")
        else:
            work("rebase", "--continue", optional=True, timeout=90)
        return "已继续预演，请核对结果", {}
    require(op == "flow_apply" and flow["phase"] == "ready" and view["head"] == flow["base"]
            and view["branch"] == flow["branch"] and not view["files"]
            and view["refs"].get(flow["ref"]) == flow["target"], "原分支或目标有变化，请取消并重新预演")
    target = flow["result"]
    git("merge-base", "--is-ancestor", flow["target"], target)
    authorize_checkout(view, checkout_plan(view["head"], target))
    backup = "refs/nonoclaw/backups/" + uuid.uuid4().hex
    git("update-ref", backup, view["head"])
    if flow["mode"] == "rebase":
        git("reset", "--keep", target)
    else:
        git("merge", "--ff-only", "--no-autostash", "--no-overwrite-ignore", target)
    require(git("rev-parse", "HEAD") == target, "请核对 VM 历史")
    finish_flow()
    return "已应用，原提交保留在 " + backup, {}


def stash_action(op, args, view):
    require(view["head"], "首次提交后才能使用储藏")
    if op == "stash_save":
        require(view["files"] and view["name"] and view["email"], "请确认有变更且已配置 VM Git 作者")
        plan = {}
        for f in view["files"]:
            path = f["path"]
            old = fingerprint(path)
            before = "000000" if old is None else ("100755" if os.stat(path).st_mode & 64 else "100644")
            row = git("ls-tree", "-z", "HEAD", "--", path)
            after = row[:6] or "000000"
            require(after in ("000000","100644","100755"), "储藏包含特殊文件")
            plan[path] = [old, before, after]
        authorize_checkout(view, plan)
        # A literal pathspec for a staged deletion can create a stash then fail
        # to clean the index. The plan covers the entire visible working tree.
        # --literal-pathspecs also interferes with stash's internal clean on Git 2.53.
        subprocess.run(["git", "-c", "core.fsmonitor=false", "stash", "push", "-u", "-m", "NonoClaw"],
                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       timeout=90, check=True)
        require(not git("status", "--porcelain"), "储藏后仍有改动，请核对记录")
        return "已储藏，含未跟踪的非忽略文件", {}
    sha = args["sha"]
    require(sha in view["extra"]["stashes"], "储藏已变更")
    if op == "stash_drop":
        idx = view["extra"]["stashes"].index(sha)
        ref = "stash@{%s}" % idx
        require(git("rev-parse", ref) == sha, "储藏序号已变更")
        git("update-ref", "refs/nonoclaw/backups/"+sha, sha)
        git("stash", "drop", ref)
        return "已移出储藏，备份在 refs/nonoclaw/backups/" + sha, {}
    require(op == "stash_apply" and not view["files"] and git("rev-parse", sha+"^1") == view["head"],
            "请回到储藏时的提交并确保工作区干净")
    plan = checkout_plan(view["head"], sha)
    parents = git("show", "-s", "--format=%P", sha).split()
    if len(parents) == 3:
        empty = subprocess.check_output(["git", "mktree"], input=b"").decode().strip()
        untracked = checkout_plan(empty, parents[2])
        require(plan.keys().isdisjoint(untracked), "储藏路径重叠")
        plan.update(untracked)
    authorize_checkout(view, plan)
    git("stash", "apply", "--index", sha)
    return "已恢复，储藏记录保留", {}
