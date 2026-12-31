"""First boot only, appended to git_import.py by the VM controller."""
import errno
import json
import sys
from pathlib import Path


def prepare(root, source, branch):
    root = Path(root)
    root.parent.mkdir(exist_ok=True)
    if root.resolve() != root or root.is_symlink():
        sys.exit(41)
    if not source:
        root.mkdir(mode=0o700, exist_ok=True)
        return

    # An interrupted host may have missed the success reply after rename.
    # Never reset, pull or remove files from an existing workspace.
    receipt = json.dumps([source, branch])
    if root.exists():
        marker = root / ".git" / "nonoclaw-clone"
        if (marker.resolve() == marker and marker.is_file()
                and marker.stat().st_size <= 4096 and marker.read_text() == receipt):
            return
        sys.exit(41)

    if source.startswith("/"):
        sys.exit(42)
    validate_remote(source)
    # The bridge is scoped to this repository. Without a login, public
    # repositories use anonymous HTTPS even for GitHub's SSH shorthand.
    provider = remote_provider(source)
    if provider == "github" and source.startswith("git@"):
        slug = re.split(r"github\.com[:/]", source)[1].removesuffix(".git")
        source_https = "https://github.com/" + slug + ".git"
    else:
        source_https = source
    via = transport_url(source_https)
    protocol = "http" if via != source_https else "https:ssh"
    env = dict(PATH=os.environ["PATH"], LC_ALL="C", GIT_TERMINAL_PROMPT="0",
               GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL=protocol)
    if via != source_https:
        env["GIT_CONFIG_GLOBAL"] = "/dev/null"

    env.update({k: os.environ[k] for k in ("http_proxy", "https_proxy", "all_proxy", "no_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY") if k in os.environ})
    with tempfile.TemporaryDirectory(dir=root.parent, prefix=".nonoclaw-clone-") as temp:
        checkout = Path(temp) / "repo"

        def run(*args):
            return subprocess.check_output(
                ["git", "-c", "core.hooksPath=/dev/null", "-c", "http.followRedirects=false",
                 "-c", "fetch.fsckObjects=true", *args],
                env=env, cwd=temp, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=180, text=True, encoding="utf-8").strip()

        options = ["--branch", branch] if branch else []
        run("clone", "--quiet", "--no-local", "--template=", "--no-recurse-submodules",
            *options, "--", via, checkout)
        origin = source_https if source.startswith("git@") and provider == "github" else source
        run("-C", checkout, "remote", "set-url", "origin", origin)
        # clone --branch also accepts a tag. Refuse detached or dangling HEAD,
        # but allow a genuinely empty upstream.
        head = run("-C", checkout, "symbolic-ref", "HEAD")
        if branch and head != "refs/heads/" + branch:
            sys.exit(42)
        if branch or run("-C", checkout, "for-each-ref", "--count=1"):
            run("-C", checkout, "rev-parse", "--verify", "HEAD^{commit}")
        with (checkout / ".git" / "nonoclaw-clone").open("x") as marker:
            marker.write(receipt)
        rename = ctypes.CDLL(None, use_errno=True).renameat2
        if rename(-100, os.fsencode(checkout), -100, os.fsencode(root), 1) != 0:
            sys.exit(41 if ctypes.get_errno() == errno.EEXIST else 44)


try:
    prepare(*json.loads(sys.argv[1]))
except subprocess.TimeoutExpired:
    sys.exit(43)
except (subprocess.CalledProcessError, ValueError):
    sys.exit(42)
except (FileExistsError, RuntimeError):
    sys.exit(41)
