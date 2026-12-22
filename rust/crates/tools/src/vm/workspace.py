"""One file-tool request, appended to the helpers in sync_guest.py."""
import subprocess


# Keep these search exclusions in step with sensitive::sensitive_name. Direct
# paths are checked in Rust, but search can discover other files recursively.
PRIVATE_GLOBS = [
    "!**/{.git,.ssh,.aws,.azure,.gcloud,.kube,.docker,.gnupg,.password-store}/**",
    "!**/.config/gcloud/**",
    "!**/{.env*,.nonoclaw-sync-*,id_rsa,id_dsa,id_ecdsa,id_ed25519,credentials,credentials.json}",
    "!**/{.netrc,.npmrc,.pypirc,.pgpass,dockerconfigjson,*.pem,*.key,*.p12,*.pfx,*.jks,*.keystore}",
]


def checked_path(q):
    p = os.path.abspath(q["base" if q["op"] in ("glob", "grep") else "path"])
    root = q.get("root", WORKSPACE)
    check(os.path.commonpath([p, root]) == root, "path outside VM workspace")
    if q.get("native"):
        check(os.path.dirname(root) == WORKSPACE, "invalid workspace root")
        check(os.path.realpath(p) == p, "symlinks in native workspace paths are not supported")
        check(os.path.join(root, q["relative"]).rstrip("/") == p, "invalid project path")
    return p


def snapshot(q):
    # The guest is authoritative. Capture its version for compare-and-swap,
    # without a host-side manifest, and never follow a replaced directory.
    parts = q["relative"].split("/")
    check(all(part not in ("", ".", "..", ".git") for part in parts), "invalid file path")
    with ExitStack() as dirs:
        workspace, _ = dirs.enter_context(directory(WORKSPACE))
        parent, _ = dirs.enter_context(directory(os.path.basename(q["root"]), workspace))
        try:
            for name in parts[:-1]:
                parent, _ = dirs.enter_context(directory(name, parent))
            digest, data, mode = version(parent, parts[-1], q["op"] != "write")
        except FileNotFoundError:
            if q["op"] != "write":
                raise
            digest, data, mode = None, None, 0o644
    check(q.get("expected_hash", digest) == digest, "file changed since it was read")
    q.update(expected_hash=digest, mode=mode)
    return data


def publish(q, p, data):
    if "root" in q:
        mode = q.get("mode")
        if mode is None:
            mode = os.stat(p, follow_symlinks=False).st_mode if os.path.exists(p) else 0o644
        request(dict(op="apply", root=q["root"], exclude=q["exclude"], path=q["relative"],
                     expected=q["expected_hash"], data=base64.b64encode(data).decode(), mode=mode))
    else:
        os.makedirs(os.path.dirname(p), exist_ok=True)
        tmp = os.path.join(os.path.dirname(p), ".nonoclaw-tmp-" + uuid.uuid4().hex)
        with open(tmp, "xb") as stream:
            stream.write(data)
        os.replace(tmp, p)
    return dict(ok=True, hash=hashlib.sha256(data).hexdigest(), bytes=len(data), path=p)


def search(q, p):
    listing = q["op"] == "glob"
    args = ["rg", "--no-config", "--no-follow"]
    if listing:
        check(os.path.isdir(p), "not a directory: " + p)
        args.extend(["--files", "--null", "--hidden", "--no-ignore", "--glob", q["pattern"]])
    else:
        args.extend(q["args"])
    if q.get("native"):
        for glob in PRIVATE_GLOBS:
            args.extend(["--iglob", glob])
    # Match globs against the requested base rather than /root (SSH's cwd).
    directory_search = os.path.isdir(p)
    base = "." if directory_search else p
    args.extend(["--", base] if listing else ["--", q["pattern"], base])
    result = subprocess.run(args, cwd=p if directory_search else None,
                            capture_output=True, timeout=120)
    if result.returncode not in (0, 1):
        raise RuntimeError(result.stderr.decode("utf8", "replace").strip() or "rg failed")
    if not listing:
        data = result.stdout.decode("utf8", "replace")
        if directory_search:
            data = "".join(p + line[1:] if line.startswith("./") else line
                           for line in data.splitlines(keepends=True))
        return dict(ok=True, code=result.returncode, data=data)
    paths = [os.path.normpath(os.path.join(p, s.decode("utf8")))
             for s in result.stdout.split(b"\0") if s]
    return dict(ok=True, paths=sorted(paths, key=os.path.getmtime, reverse=True))


def instructions(q):
    """Read bounded native project guidance without following links or opening devices."""
    check(q.get("native") and q["relative"] == "", "requires native root")
    remaining = min(max(0, int(q["limit"])), 512 * 1024)
    files = {}
    overrides = {}

    def collect(parent, name, prefix=""):
        nonlocal remaining
        if remaining <= 0 or len(files) >= 64:
            return
        try:
            if not stat.S_ISREG(os.stat(name, dir_fd=parent, follow_symlinks=False).st_mode):
                return
            fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
            with os.fdopen(fd, "rb") as f:
                if not stat.S_ISREG(os.fstat(fd).st_mode):
                    return
                data = f.read(remaining)
            text = data.decode("utf8", "ignore")
            if text and "\0" not in text:
                files[prefix + name] = text
                remaining -= len(data)
        except OSError:
            pass

    with directory(WORKSPACE) as (workspace, _), directory(os.path.basename(q["root"]), workspace) as (project, _):
        try:
            with directory(".nonoclaw", project) as (config, _):
                project_budget = remaining
                for name in ("SYSTEM.md", "APPEND_SYSTEM.md"):
                    remaining = 128 * 1024
                    collect(config, name)
                overrides, files = files, {}
                remaining = project_budget
                for name in ("NONOCLAW.md", "NONOCLAW.local.md"):
                    collect(config, name)
                with directory("rules", config) as (rules, _):
                    for name in sorted(os.listdir(rules)):
                        if name.endswith(".md") and all(c.isalnum() or c in "_.- " for c in name):
                            collect(rules, name, "rules/")
        except (FileNotFoundError, NotADirectoryError):
            pass
    return dict(ok=True, files={**overrides, **files})


def run(q):
    check(q["version"] == 1, "unsupported VmWorkspace protocol version")
    p = checked_path(q)
    op = q["op"]
    if op == "instructions":
        return instructions(q)
    if op in ("glob", "grep"):
        return search(q, p)
    if q.get("native"):
        data = snapshot(q)
    elif op in ("read", "edit"):
        with open(p, "rb") as stream:
            data = stream.read()
    if op == "write":
        return publish(q, p, q["content"].encode())
    if op == "read":
        if b"\0" in data[:8000]:
            return dict(ok=True, binary=True, path=p)
        text = data.decode("utf8", "replace")
        lines = text.splitlines()
        start = max(0, int(q.get("offset", 1)) - 1)
        limit = min(int(q.get("limit", 2000)), 2000)
        out = []
        for i, line in enumerate(lines[start:start + limit], start + 1):
            suffix = f"…[{len(line) - 4000} chars truncated]" if len(line) > 4000 else ""
            out.append(f"{i:>6}\t{line[:4000]}{suffix}\n")
        if not text:
            out.append(f"<system-reminder>File exists but is empty: {p}</system-reminder>")
        result = dict(ok=True, data="".join(out), hash=hashlib.sha256(data).hexdigest(), path=p)
        if q.get("snapshot"):
            result["raw"] = text
        return result
    check(op == "edit", "unknown workspace operation")
    text = data.decode("utf8")
    if q.get("expected_hash"):
        check(hashlib.sha256(data).hexdigest() == q["expected_hash"], "file changed since it was read")
    new = q["new_string"]
    if "line_index" in q:
        lines = text.split("\n")
        i = int(q["line_index"])
        check(0 <= i < len(lines), "hash_line did not identify a current line")
        lines[i] = new + ("\r" if lines[i].endswith("\r") else "")
        result = "\n".join(lines)
    else:
        old = q["old_string"]
        check(old != new, "new_string must be different from old_string")
        check(old and old in text, "old_string not found")
        check(q.get("replace_all") or text.count(old) == 1, "old_string is not unique")
        result = text.replace(old, new)
    return publish(q, p, result.encode())


if __name__ == "__main__":
    try:
        print(json.dumps(run(json.load(sys.stdin))))
    except Exception as error:
        print(json.dumps(dict(ok=False, error=str(error))))
