"""VM-only repository setup. Publish just the metadata, never check out files."""
import ctypes
import os
import re
import shutil
import stat
import subprocess
import tempfile
from urllib.parse import urlsplit


def remote_provider(url):
    if url.startswith("/root/"):
        return "generic"
    match = re.match(r"(?:https://|ssh://git@)([^/]+)/|git@([^:]+):", url)
    if not match:
        return None
    host = (match.group(1) or match.group(2)).lower()
    if host == "github.com":
        return "github"
    if host == "gitlab.com" or host.startswith("gitlab."):
        return "gitlab"
    if host == "origin.cursor.com":
        return "cursor"
    return "generic"


def credential_fill(url):
    if not url.startswith(("https://", "http://")):
        return None
    parsed = urlsplit(url)
    if parsed.username or parsed.password or not parsed.hostname:
        return None
    payload = f"protocol={parsed.scheme}\nhost={parsed.hostname}\npath={parsed.path.lstrip('/')}\n\n".encode()
    env = dict(os.environ, GIT_TERMINAL_PROMPT="0", GCM_INTERACTIVE="Never")
    try:
        result = subprocess.run(["git", "credential", "fill"], input=payload,
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                timeout=3, env=env)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if result.returncode:
        return None
    values = {}
    for line in result.stdout.decode("utf-8", "ignore").splitlines():
        key, sep, value = line.partition("=")
        if sep and key in ("username", "password") and value:
            values[key] = value
    return values if values.get("password") else None


def _validate_network_remote(url):
    if len(url) > 4096 or any(c.isspace() or ord(c) < 32 for c in url):
        raise ValueError("远端地址不能包含空白或控制字符")
    if "?" in url or "#" in url:
        raise ValueError("远端地址不能包含查询参数或片段")
    match = re.fullmatch(r"https://([^/@:]+)(/.+)", url) or re.fullmatch(r"ssh://git@([^/@:]+)(/.+)", url)
    if not match:
        match = re.fullmatch(r"git@([^:]+):(.+)", url)
    if not match:
        raise ValueError("请使用不含凭据的 HTTPS 或 SSH Git 远端地址")
    host, path = match.groups()
    if not re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?", host) or ".." in host:
        raise ValueError("远端主机名无效")
    host = host.lower()
    if ((host.startswith("github.com.") or host.endswith(".github.com")) and host != "github.com") \
            or ((host.startswith("gitlab.com.") or host.endswith(".gitlab.com")) and host != "gitlab.com"):
        raise ValueError("远端主机名疑似仿冒官方域名")
    parts = path.lstrip("/").removesuffix(".git").split("/")
    if not parts or len(parts) > 64 or any(
        not re.fullmatch(r"[A-Za-z0-9_.~@+-]{1,200}", part) or part in (".", "..")
        for part in parts
    ):
        raise ValueError("远端仓库路径无效")
    provider = remote_provider(url)
    if provider in ("github", "gitlab", "cursor") and len(parts) < 2:
        raise ValueError("远端仓库路径需要包含命名空间和仓库名")


def validate_remote(url):
    if re.fullmatch(r"/root/[A-Za-z0-9_][A-Za-z0-9_.-]*\.git", url):
        if os.path.realpath(url) == url and os.path.isdir(url):
            try:
                bare = subprocess.run(
                    ["git", "--git-dir=" + url, "rev-parse", "--is-bare-repository"],
                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    timeout=5, env={k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
                )
                if bare.returncode == 0 and bare.stdout.strip() == b"true":
                    return url
            except (OSError, subprocess.TimeoutExpired):
                pass
        raise ValueError("VM 本地远端必须是 /root 下已有的裸仓库")
    _validate_network_remote(url)
    return url


def transport_url(remote):
    port = os.environ.get("NONOCLAW_GITHUB_API")
    if not port or remote.startswith("/"):
        return remote
    validate_remote(remote)
    if remote_provider(remote) != "github":
        return remote
    repo = re.split(r"github\.com[:/]", remote)[1].removesuffix(".git").lower()
    return f"http://127.0.0.1:{int(port)}/{repo}.git"


def checked_origin(push=False):
    key = "remote.origin.pushurl" if push else "remote.origin.url"
    raw = git("config", "--get-all", key, optional=True) if push else git("config", "--get-all", key)
    if push and not raw:
        raw = git("config", "--get-all", "remote.origin.url")
    validate_remote(raw)
    actual = git("remote", "get-url", *(["--push"] if push else []), "--all", "origin")
    if raw != actual:
        require(remote_provider(raw) == "github" and actual == transport_url(raw),
                "VM Git 配置重写了远端地址")
    return raw


def checked_remote(name, push=False):
    """Read one safe GitHub remote without following Git config rewrites."""
    require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,99}", name)
            and name not in (".", ".."), "远端名称无效")
    key = f"remote.{name}.{'pushurl' if push else 'url'}"
    raw = git("config", "--get-all", key, optional=True)
    if push and not raw:
        raw = git("config", "--get-all", f"remote.{name}.url", optional=True)
    validate_remote(raw)
    actual = git("remote", "get-url", *( ["--push"] if push else []), "--all", name)
    if raw != actual:
        require(remote_provider(raw) == "github" and actual == transport_url(raw),
                "VM Git 配置重写了远端地址")
    return raw


def remote_descriptors():
    result = []
    for name in git("remote").splitlines():
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,99}", name):
            continue
        fetch = git("config", "--get-all", f"remote.{name}.url", optional=True)
        push = git("config", "--get-all", f"remote.{name}.pushurl", optional=True) or fetch
        try:
            validate_remote(fetch)
            validate_remote(push)
            provider = git("config", "--get", f"remote.{name}.nonoclawProvider", optional=True) or remote_provider(fetch)
            valid = True
        except ValueError:
            provider = "unknown"
            valid = False
        auth = ""
        if valid:
            if provider == "cursor":
                auth = "vm_token" if os.environ.get("CURSOR_GIT_TOKEN") else (
                    "vm_ssh_or_credential" if (fetch.startswith(("git@", "ssh://"))
                                                or credential_fill(fetch))
                    else "unconfigured")
            elif provider == "gitlab":
                auth = "vm_token" if (os.environ.get("GITLAB_TOKEN") or os.environ.get("GITLAB_PRIVATE_TOKEN")) else (
                    "vm_credential_helper" if credential_fill(fetch) else "unconfigured")
            else:
                auth = "github_bridge" if provider == "github" else "vm_credential_helper"
        result.append(dict(
            name=name,
            url=fetch if valid else "（地址已隐藏）",
            pushUrl=push if valid else "（地址已隐藏）",
            provider=provider or "unknown",
            auth=auth,
            valid=valid,
        ))
    return result


def github_remote_candidates(branch):
    """Find a single non-origin GitHub remote safe to promote to origin."""
    names = [name for name in git("remote").splitlines() if name and name != "origin"]
    tracked = git("config", "--get", f"branch.{branch}.remote", optional=True)
    candidates = []
    for name in names:
        try:
            url = checked_remote(name)
            push = checked_remote(name, push=True)
        except (ValueError, IndexError):
            continue
        if url != push or not url.startswith(("https://github.com/", "git@github.com:")):
            continue
        candidates.append(dict(name=name, url=url, tracked=name == tracked,
                               has_tracking=bool(git("rev-parse", "--verify", "--quiet",
                                                     "refs/remotes/" + name + "/" + branch,
                                                     optional=True))))
    preferred = [item for item in candidates if item["tracked"]]
    if len(preferred) == 1:
        return preferred
    with_tracking = [item for item in candidates if item["has_tracking"]]
    return with_tracking if len(with_tracking) == 1 else candidates if len(candidates) == 1 else []


def _copy_bundle(source, dest):
    if not re.fullmatch(r"/(?:root|tmp)/[^/\x00\r\n]+\.bundle", source):
        raise ValueError("请指定 VM 的 /tmp/ 或 /root/ 下的 .bundle 文件")
    # Pin a regular file before Git sees the path. A repository directory or
    # symlink under /tmp must never turn a bundle import into a local clone.
    fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError("请提供普通 Git bundle 文件")
        with open(dest, "xb") as out:
            shutil.copyfileobj(stream, out)


def import_repo(action):
    if os.path.lexists(".git"):
        raise ValueError("VM 已有仓库，已保留原有历史和暂存区")
    kind = action["kind"]
    if kind not in ("init", "import"):
        raise ValueError("不支持的仓库操作")
    branch = action.get("branch") or ""
    source = action.get("source") or ""
    remote = action.get("remote") or ""
    bundle = kind == "import" and source.startswith("/") and source.endswith(".bundle")
    if kind == "import" and not bundle:
        if remote and remote != source:
            raise ValueError("导入 GitHub 仓库时推送地址应与来源一致")
        remote = validate_remote(source)
    if remote:
        validate_remote(remote)

    # Ignore URL rewrites, templates and hooks. The guest's SSH configuration
    # and Git credential helper remain available for authenticating to GitHub.
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_TERMINAL_PROMPT="0", GIT_SSH_COMMAND="ssh -o BatchMode=yes",
               GIT_ALLOW_PROTOCOL="file" if source.startswith("/") else "https:ssh", LC_ALL="C")

    try:
        # A sibling on the same filesystem allows a single atomic rename.
        with tempfile.TemporaryDirectory(dir=os.path.dirname(os.getcwd())) as temp:
            metadata = os.path.join(temp, ".git")

            def run(*args, error="无法准备仓库，请检查分支及历史完整性"):
                result = subprocess.run(
                    ["git", "-c", "core.hooksPath=/dev/null", "-c", "http.followRedirects=false",
                     "-c", "fetch.fsckObjects=true", *args], cwd=temp, env=env,
                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    timeout=120,
                )
                if result.returncode:
                    raise ValueError(error)
                return result.stdout

            if branch:
                if branch.startswith("-") or branch == "HEAD":
                    raise ValueError("分支名无效")
                run("check-ref-format", "refs/heads/" + branch, error="分支名无效")
            if kind == "init":
                branch = branch or "main"
                run("init", "--template=", "-b", branch)
                summary = "已初始化 VM 仓库，分支 " + branch
            else:
                if bundle:
                    _copy_bundle(source, os.path.join(temp, "history.bundle"))
                    source = "./history.bundle"
                    run("bundle", "list-heads", source, error="无效的 Git bundle 文件")
                elif os.environ.get("NONOCLAW_GITHUB_API") and remote_provider(source) == "github":
                    source = transport_url(source)
                    env["GIT_ALLOW_PROTOCOL"] = "http"
                elif run("ls-remote", "--get-url", source).strip() != source.encode():
                    if remote_provider(source) == "github":
                        env["GIT_CONFIG_GLOBAL"] = "/dev/null"
                    if run("ls-remote", "--get-url", source).strip() != source.encode():
                        raise ValueError("VM Git 配置重写了远端地址，已取消迁移")
                run("clone", "--no-local", "--template=", "--mirror" if bundle else "--bare", "--",
                    source, metadata, error="无法导入，请检查完整 bundle 或GitHub 认证配置及仓库权限")
                run("config", "--remove-section", "remote.origin")
                run("config", "core.bare", "false")
                if branch:
                    run("symbolic-ref", "HEAD", "refs/heads/" + branch)
                branch = run("symbolic-ref", "--short", "HEAD",
                             error="无法确定默认分支，请手动指定").decode().strip()
                head = run("rev-parse", "--verify", "HEAD^{commit}",
                           error="找不到该分支的提交，请指定已有分支").decode().strip()
                # A full, clean index preserves partial local edits as unstaged
                # changes. No checkout/reset traverses the live workspace.
                run("read-tree", head)
                if action.get("preview") or action.get("expected"):
                    refs = run("show-ref", "--heads", "--tags")
                    changed = run("--work-tree=" + os.getcwd(), "diff", "--no-ext-diff", "--no-textconv",
                                  "--name-only", "--no-renames", "-z", head, "--")
                    stamp = hashlib.sha256(refs + branch.encode() + head.encode() + changed).hexdigest()
                    if action.get("preview"):
                        count = changed.count(b"\0")
                        return (f"预览 {branch} · {head[:12]}，共 {len(refs.splitlines())} 个分支和标签，"
                                f"{count} 个跟踪文件与工作区不同或缺失。确认后仅导入历史。", {"preview":stamp})
                    if stamp != action["expected"]:
                        raise ValueError("导入来源或变更清单有变化，请重新预览")
                summary = f"已导入 {branch} · {head[:12]}，未改动工作文件。缺失文件会显示为未暂存删除，请先核对"
            if remote:
                run("remote", "add", "origin", remote)
            rename = ctypes.CDLL(None, use_errno=True).renameat2
            if rename(-100, os.fsencode(metadata), -100, b".git", 1) != 0:
                raise ValueError("无法发布仓库，请检查是否已有 .git 或磁盘权限不足")
            return summary
    except subprocess.TimeoutExpired:
        raise ValueError("导入超时，请检查 VM 网络或改用本地 bundle") from None
    except (OSError, UnicodeError):
        raise ValueError("无法导入仓库，请检查 VM 文件路径、权限和磁盘空间") from None
