"""GitLab merge request operations inside the guest."""
import http.client
from urllib.parse import quote, urlsplit


def gitlab_token(remote):
    token = os.environ.get("GITLAB_TOKEN") or os.environ.get("GITLAB_PRIVATE_TOKEN")
    if not token:
        credentials = credential_fill(remote)
        token = credentials.get("password") if credentials else None
    require(token and re.fullmatch(r"[!-~]+", token),
            "请在 VM 环境配置 GITLAB_TOKEN 或使用 VM credential helper")
    return token


def gitlab_action(op, args, view):
    remote_name = args.get("remoteName") or "origin"
    descriptor = next((item for item in view.get("remotes", []) if item["name"] == remote_name), None)
    require(descriptor and descriptor.get("valid"), "请先检查 GitLab 远端")
    remote = validate_remote(descriptor["url"])
    require(checked_remote(remote_name) == remote, "GitLab 远端地址已变化，请重新检查")
    provider = descriptor.get("provider") or remote_provider(remote)
    require(provider == "gitlab", "当前 origin 不是 GitLab 远端")
    parts = re.match(r"(?:https://|ssh://git@|git@)([^/:]+)(?:/|:)(.+)", remote)
    require(parts, "GitLab 远端地址无效")
    host, project = parts.groups()
    project = project.removesuffix(".git").strip("/")
    require(project and not any(part in (".", "..") for part in project.split("/")), "GitLab 项目路径无效")
    token = gitlab_token(remote)
    conn = http.client.HTTPSConnection(host, timeout=30)
    headers = {"PRIVATE-TOKEN": token, "Content-Type": "application/json", "User-Agent": "NonoClaw-VM"}
    encoded = quote(project, safe="")

    def api(path, method="GET", data=None):
        body = json.dumps(data, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode() if data is not None else None
        try:
            conn.request(method, "/api/v4/projects/" + encoded + path, body, headers)
            response = conn.getresponse()
            raw = response.read(4 * 1024 * 1024)
            if not 200 <= response.status < 300:
                reason = {401: "请检查 VM 中的 GitLab Token", 403: "GitLab 拒绝访问，请检查项目权限", 404: "请检查 GitLab 项目路径和权限", 409: "提交已变化，请刷新"}
                raise ValueError(f"GitLab HTTP {response.status} · {reason.get(response.status, '请在 GitLab 核对结果后再操作')}")
            return json.loads(raw)
        except (OSError, http.client.HTTPException, json.JSONDecodeError, UnicodeError):
            raise ValueError("GitLab 响应异常，请核对远端结果，避免重复操作") from None

    def mr(item):
        return dict(number=item["iid"], title=item.get("title", "")[:256], author=item.get("author", {}).get("username", "")[:128],
                    head=item.get("source_branch", ""), base=item.get("target_branch", ""), sha=item.get("sha", ""),
                    baseSha=item.get("diff_refs", {}).get("base_sha", ""), draft=bool(item.get("draft")), state=item.get("state", ""),
                    webUrl=item.get("web_url", ""))

    try:
        if op == "gitlab_list":
            page = args.get("page", 1)
            require(type(page) is int and 1 <= page <= 10000, "无效页码")
            items = api(f"/merge_requests?state=opened&per_page=20&page={page}")
            return "已读取开放中的 GitLab MR", dict(repo=project, page=page, items=list(map(mr, items)))
        if op == "gitlab_create":
            base = args.get("base", "").strip()
            title = args.get("title", "").strip()
            body = args.get("body", "")
            require(args.get("confirm") is True and base and title and len(title) <= 256 and len(body) <= 12000,
                    "请填写 MR 目标分支、标题和说明")
            require(args.get("sha") == view["head"] and "refs/remotes/" + remote_name + "/" + base in view["refs"],
                    "请先获取目标分支并确认当前提交")
            created = api("/merge_requests", "POST", dict(source_branch=view["branch"], target_branch=base, title=title, description=body, remove_source_branch=False))
            return f"已创建 GitLab MR !{created['iid']}", dict(repo=project, mr=mr(created))
        number = args.get("number")
        require(type(number) is int and number > 0, "无效 MR 编号")
        info = api(f"/merge_requests/{number}")
        item = mr(info)
        detail = dict(repo=project, mr=item, body=(info.get("description") or "")[:8000],
                      files=info.get("changes_count"), additions=None, deletions=None)
        if op == "gitlab_detail":
            return f"已读取 GitLab MR !{number}", detail
        require(op == "gitlab_merge" and args.get("confirm") is True and item["state"] == "opened"
                and args.get("sha") == item["sha"], "请刷新并核对 MR 的最新提交")
        merged = api(f"/merge_requests/{number}/merge", "PUT", dict(sha=item["sha"], merge_when_pipeline_succeeds=False, should_remove_source_branch=False))
        require(merged.get("state") == "merged", "尚未合并，请检查 GitLab 分支保护和流水线")
        return f"GitLab MR !{number} 已合并至 {item['base']}", dict(repo=project, mr=mr(merged))
    finally:
        conn.close()
