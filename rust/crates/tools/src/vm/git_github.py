"""GitHub operations inside the guest. Never forward credentials to the panel."""
import http.client
from urllib.parse import quote


def github_token():
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if not token and shutil.which("gh"):
        result = subprocess.run(["gh", "auth", "token", "--hostname", "github.com"],
                                cwd="/", stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, timeout=10)
        if result.returncode == 0:
            token = result.stdout.decode().strip()
    require(token and re.fullmatch(r"[!-~]+", token),
            "请先在 VM 内使用 gh auth login 登录 github.com，或在 VM 服务环境配置 GH_TOKEN")
    return token


def github_request(token, path, method="GET", data=None):
    headers = {"Accept": "application/vnd.github+json", "Content-Type": "application/json",
               "User-Agent": "NonoClaw-VM"}
    if token is None:
        port = os.environ["NONOCLAW_GITHUB_API"]
        require(re.fullmatch(r"[0-9]{1,5}", port) and 0 < int(port) <= 65535,
                "宿主机 GitHub 连接配置无效")
        conn = http.client.HTTPConnection("127.0.0.1", int(port), timeout=30)
    else:
        headers["Authorization"] = "Bearer " + token
        conn = http.client.HTTPSConnection("api.github.com", timeout=20)
    try:
        body = json.dumps(data, ensure_ascii=False, sort_keys=True,
                          separators=(",", ":")).encode() if data is not None else None
        conn.request(method, path, body, headers)
        response = conn.getresponse()
        if not 200 <= response.status < 300:
            reason = {401: "请检查后端 GitHub 登录或 App 授权" if token is None else "请在 VM 重新登录", 403: "请检查权限、分支保护或速率限制",
                      404: "请检查仓库、分支和访问权限", 405: "请检查合并条件与检查结果",
                      409: "提交已变更，请刷新", 422: "请检查参数、重复 PR 或自审限制"}
            raise ValueError(f"GitHub HTTP {response.status} · " +
                             reason.get(response.status, "请在 GitHub 核对结果后再操作"))
        return json.loads(response.read(4 * 1024 * 1024))
    except (OSError, http.client.HTTPException, json.JSONDecodeError, UnicodeError):
        raise ValueError("GitHub 响应异常，请核对远端结果，避免重复操作") from None
    finally:
        conn.close()


def github_pr(pr):
    return dict(number=pr["number"], title=pr["title"][:256], author=pr["user"]["login"],
                head=pr["head"]["label"], base=pr["base"]["ref"], sha=pr["head"]["sha"],
                baseSha=pr["base"]["sha"], draft=pr["draft"], state=pr["state"])


def github_action(op, args, view):
    remote = validate_remote(view["remote"])
    require(not remote.startswith("/") and checked_origin() == remote,
            "请配置一致的 GitHub origin 地址")
    repo = re.split(r"github\.com[:/]", remote)[1].removesuffix(".git")
    token = None if "NONOCLAW_GITHUB_API" in os.environ else github_token()

    def api(path, method="GET", data=None):
        return github_request(token, "/repos/" + repo + path, method, data)

    def text(key, limit, required=True):
        value = args.get(key, "")
        require(isinstance(value, str) and len(value) <= limit and (not required or value.strip()),
                f"请检查 {key}（最多 {limit} 字符）")
        return value.strip()

    if op == "github_list":
        page = args.get("page", 1)
        require(type(page) is int and 1 <= page <= 10000, "无效页码")
        pulls = api(f"/pulls?state=open&per_page=20&page={page}")
        return "已读取开放中的 PR", dict(repo=repo, page=page, items=list(map(github_pr, pulls)))
    if op == "github_create":
        base = text("base", 255)
        branch = view["branch"]
        if token is None:
            require(args.get("branch") == branch and args.get("sha") == view["head"],
                    "源分支或提交已变更，请刷新确认")
        require(args.get("confirm") is True and branch and view["head"] and branch != base
                and "refs/remotes/origin/" + base in view["refs"], "请确认源分支并获取目标分支")
        require(api("/git/ref/heads/" + quote(branch))["object"]["sha"] == view["head"],
                "当前分支与 GitHub 不一致，请先核对并推送")
        created = api("/pulls", "POST", dict(head=branch, base=base, title=text("title", 256),
                                            body=text("body", 12000, False), draft=args.get("draft") is not False))
        return f"已创建 PR #{created['number']}", dict(repo=repo, pr=github_pr(created))
    number = args.get("number")
    require(type(number) is int and number > 0, "无效 PR 编号")
    path = f"/pulls/{number}"
    info = api(path)
    pr = github_pr(info)
    detail = dict(repo=repo, pr=pr, body=(info.get("body") or "")[:8000],
                  files=info.get("changed_files"), additions=info.get("additions"), deletions=info.get("deletions"))
    if op == "github_detail":
        return f"已读取 PR #{number}", detail
    require(args.get("confirm") is True and pr["state"] == "open"
            and args.get("sha") == pr["sha"] and args.get("baseSha") == pr["baseSha"]
            and args.get("base") == pr["base"], "请刷新并核对 PR 的最新提交与目标分支")
    if op == "github_review":
        event = args.get("event")
        require(event in ("APPROVE", "REQUEST_CHANGES", "COMMENT"), "请选择审查结论")
        body = text("body", 12000, event != "APPROVE")
        api(path + "/reviews", "POST", dict(event=event, commit_id=pr["sha"], body=body))
        return f"已提交 PR #{number} 审查", detail
    require(op == "github_merge" and not pr["draft"], "请先在 GitHub 将草稿标记为可合并")
    method = args.get("method")
    require(method in ("merge", "squash", "rebase"), "请选择合并方式")
    merged = api(path + "/merge", "PUT", dict(sha=pr["sha"], merge_method=method))
    require(merged.get("merged") is True, "尚未合并，请在 GitHub 检查分支保护与检查结果")
    return f"PR #{number} 已合并至 {pr['base']}。请获取远端，再切换到目标分支并快进。", dict(repo=repo)
