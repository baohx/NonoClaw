import ctypes
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time

ROOT = Path.cwd()
SKIP = {".git", "release", ".nonoclaw", "node_modules", "target", ".cache", "coverage", ".next", ".code-review-graph"}
DEADLINE = time.monotonic() + 155
ENV = {k: os.environ[k] for k in ("HOME", "PATH", "LANG", "http_proxy", "https_proxy", "all_proxy", "no_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY") if k in os.environ}
ENV.update(ELECTRON_SKIP_BINARY_DOWNLOAD="1", NPM_CONFIG_USERCONFIG="/dev/null",
           CARGO_HTTP_TIMEOUT="15", CARGO_NET_RETRY="1",
           CARGO_NET_GIT_FETCH_WITH_CLI="true", GIT_ALLOW_PROTOCOL="")


class Pending(Exception):
    pass


def run(command, cwd, **env):
    if not shutil.which(command[0], path=ENV["PATH"]):
        raise Pending("VM 未安装 " + command[0])
    # Never send command output (possibly registry credentials) to the host.
    with subprocess.Popen(command, cwd=cwd, env=dict(ENV, **env), stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                          start_new_session=True) as child:
        try:
            return child.wait(timeout=min(90, DEADLINE - time.monotonic()))
        except subprocess.TimeoutExpired:
            os.killpg(child.pid, signal.SIGKILL)
            raise Pending(command[0] + " 超时，请检查 VM 网络")


def read(path):
    if path.resolve() != path or not path.is_file() or path.stat().st_size > 32 * 1024 * 1024:
        raise Pending("依赖清单不是普通文件或超过 32 MiB")
    return path.read_bytes()


def npm_inputs(folder):
    files = {name: read(folder / name) for name in ("package.json", "package-lock.json")}
    packages = json.loads(files["package-lock.json"]).get("packages")
    if not isinstance(packages, dict) or "" not in packages:
        raise Pending("请使用 npm lockfile v2 或 v3")
    for key, package in packages.items():
        parts = Path(key).parts
        if Path(key).is_absolute() or ".." in parts or (key and str(Path(key)) != key):
            raise Pending("锁文件包含项目外路径")
        if not key:
            continue
        if "node_modules" not in parts:
            if SKIP.intersection(parts):
                raise Pending("本地依赖位于排除目录")
            name = key + "/package.json"
            files[name] = read(folder / name)
        elif package.get("link"):
            if (package.get("resolved") not in packages or not package["resolved"]
                    or "node_modules" in Path(package["resolved"]).parts):
                raise Pending("本地依赖不在项目内")
        elif not (package.get("resolved", "").startswith("https://registry.npmjs.org/")
                  and package.get("integrity")):
            raise Pending("请在 VM 手动处理非 npm 公共源或缺少校验值的依赖")
    # npm workspaces with their own nested tree cannot be published by one
    # atomic swap of the root node_modules directory.
    if json.loads(files["package.json"]).get("workspaces"):
        raise Pending("请在 VM 手动安装 npm workspaces 依赖")
    return files


def fingerprint(files):
    digest = hashlib.sha256()
    for name, data in sorted(files.items()):
        digest.update(name.encode() + b"\0" + hashlib.sha256(data).digest())
    return digest.hexdigest()


def installed_stamp(modules, signature):
    lock = modules / ".package-lock.json"
    installed = read(lock) if lock.exists() else b""
    return signature + hashlib.sha256(installed).hexdigest(), installed


def npm_current(folder, signature, marker):
    if not marker.is_file():
        return False
    stamp, installed = installed_stamp(marker.parent, signature)
    if read(marker).decode() != stamp:
        return False
    if not installed:
        return not any(item != marker for item in marker.parent.iterdir())
    for key, package in json.loads(installed)["packages"].items():
        path = folder / key
        if package.get("link"):
            if not path.is_symlink() or path.resolve() != folder / package["resolved"]:
                return False
        elif not (path / "package.json").is_file():
            return False
        elif json.loads(read(path / "package.json")).get("version") != package.get("version"):
            return False
    return True


def install_npm(folder):
    inputs = npm_inputs(folder)
    target = folder / "node_modules"
    previous = target.lstat() if os.path.lexists(target) else None
    if previous and not stat.S_ISDIR(previous.st_mode):
        raise Pending("node_modules 不是普通目录")
    marker = ".nonoclaw-install"
    signature = fingerprint(inputs)
    if previous and npm_current(folder, signature, target / marker):
        return False
    # Build outside the synchronized tree. npm ci may clear its own node_modules
    # before it learns that a package cannot be downloaded.
    with tempfile.TemporaryDirectory(dir=ROOT.parent, prefix=".nc-deps-") as temp:
        staging = Path(temp)
        for name, data in inputs.items():
            dest = staging / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
        if run(["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund", "--include=dev",
                "--git=/bin/false", "--prefer-offline", "--fetch-retries=1",
                "--fetch-retry-mintimeout=1000", "--fetch-timeout=15000"], staging,
               NPM_CONFIG_GLOBALCONFIG=str(staging / ".empty-npmrc")):
            raise Pending("npm ci 失败，请检查锁文件、VM 网络与磁盘")
        new = staging / "node_modules"
        new.mkdir(exist_ok=True)
        (new / marker).write_text(installed_stamp(new, signature)[0])
        if inputs != npm_inputs(folder) or (target.lstat() if os.path.lexists(target) else None) != previous:
            raise Pending("安装期间依赖发生变化，请重新对齐")
        # Linux renameat2 exchanges both trees atomically. A failed swap leaves
        # the old installation in place. RENAME_NOREPLACE protects first install.
        rename = ctypes.CDLL(None, use_errno=True).renameat2
        if rename(-100, os.fsencode(new), -100, os.fsencode(target), 2 if previous else 1):
            raise Pending("无法原子替换 node_modules，请检查 VM 文件系统")
    return True


def cargo_manifests(folder):
    import tomllib
    if not shutil.which("cargo", path=ENV["PATH"]):
        raise Pending("VM 未安装 cargo")
    root = folder / "Cargo.toml"
    original = read(root)
    # Let Cargo expand workspace globs and excludes without resolving or fetching dependencies.
    metadata = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--offline", "--locked", "--format-version", "1",
         "--manifest-path", str(root)], cwd="/", env=ENV, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=30)
    if metadata.returncode:
        raise Pending("无法离线读取 Cargo 工作区，请检查清单")
    info = json.loads(metadata.stdout)
    if Path(info["workspace_root"]) != folder:
        raise Pending("Cargo 锁文件不在工作区根目录")
    members = {Path(pkg["manifest_path"]) for pkg in info["packages"]}
    pending = [folder] + [member.parent for member in members]
    files = {}
    while pending:
        base = pending.pop()
        directory = base.resolve()
        if (not directory.is_relative_to(folder) or Path(os.path.abspath(base)) != directory
                or SKIP.intersection(directory.relative_to(folder).parts)):
            raise Pending("Cargo 成员或路径依赖位于工作区外、排除目录或符号链接中")
        path = directory / "Cargo.toml"
        if path in files:
            continue
        files[path] = original if path == root else read(path)
        manifest = tomllib.loads(files[path].decode())
        tables = [manifest, manifest.get("workspace", {}), *manifest.get("target", {}).values()]
        sources = manifest.get("patch", {})
        if sources.keys() - {"crates-io"}:
            raise Pending("请在 VM 手动处理自定义 Cargo 补丁源")
        groups = [sources.get("crates-io", {}), manifest.get("replace", {})]
        for table in tables:
            for section in ("dependencies", "build-dependencies", "dev-dependencies",
                            "build_dependencies", "dev_dependencies"):
                groups.append(table.get(section, {}))
        for group in groups:
            for dep in group.values():
                if not isinstance(dep, dict):
                    continue
                if dep.get("workspace") and path not in members:
                    raise Pending("请在 VM 手动处理跨工作区继承的 Cargo 依赖")
                if ("git" in dep or "registry-index" in dep
                        or dep.get("registry", "crates-io") != "crates-io"):
                    raise Pending("请在 VM 手动获取 Git 或自定义源的 Cargo 依赖")
                if "path" in dep:
                    pending.append(directory / dep["path"])
    return files


def fetch_cargo(folder):
    import tomllib
    lock = folder / "Cargo.lock"
    manifest = folder / "Cargo.toml"
    locked = read(lock)
    packages = tomllib.loads(locked.decode()).get("package", [])
    if any(p.get("source") not in (None, "registry+https://github.com/rust-lang/crates.io-index")
           for p in packages):
        raise Pending("请在 VM 手动获取 Git 或自定义源的 Cargo 依赖")
    files = cargo_manifests(folder)
    files[lock] = locked
    if any(read(path) != data for path, data in files.items()):
        raise Pending("依赖发生变化，请重新对齐")
    # Cargo searches cwd for project .cargo/config.toml, which could name
    # executable wrappers. Run outside the repository and let Cargo verify its
    # actual cache offline. A lockfile digest would miss cache eviction.
    cmd = ["cargo", "fetch", "--locked", "--manifest-path", str(manifest),
           "--target", os.uname().machine + "-unknown-linux-gnu"]
    missing = run(cmd + ["--offline"], "/") != 0
    if missing and any(read(path) != data for path, data in files.items()):
        raise Pending("依赖发生变化，请重新对齐")
    if missing and run(cmd, "/"):
        raise Pending("cargo fetch 失败，请检查锁文件、VM 网络与磁盘")
    if any(read(path) != data for path, data in files.items()):
        raise Pending("下载期间依赖发生变化，请重新对齐")
    return missing


def projects():
    for directory, dirs, files in os.walk(ROOT):
        folder = Path(directory)
        dirs[:] = sorted(name for name in dirs if name not in SKIP and
                         not name.startswith(".nonoclaw-sync-") and not (folder / name).is_symlink())
        if "package-lock.json" in files and "package.json" in files:
            yield folder, "npm", install_npm
        if "Cargo.lock" in files and "Cargo.toml" in files:
            yield folder, "Cargo", fetch_cargo


def align():
    lock = os.open(".", os.O_DIRECTORY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    notes, failures = [], []
    for folder, kind, apply in projects():
        label = f"{str(folder.relative_to(ROOT))[:90]} {kind}"
        try:
            if time.monotonic() >= DEADLINE:
                raise Pending("依赖刷新超时")
            notes.append(label + (" 已更新" if apply(folder) else " 已匹配"))
        except Pending as error:
            failures.append(f"{label} {error}")
        except Exception:
            failures.append(f"{label} 请检查依赖清单、目录权限与 VM 磁盘")
    details = (failures + notes)[:10]
    if len(failures) + len(notes) > 10:
        details.append(f"总计 {len(failures)} 项失败")
    return not failures, "；".join(details) if details else "未发现 npm 或 Cargo 锁定项目"


if __name__ == "__main__":
    try:
        json.loads(sys.stdin.buffer.readline())
        ok, message = align()
    except Exception:
        ok, message = False, "无法检查依赖，请检查 VM 工作区是否正忙"
    print(json.dumps(dict(ok=ok, message=message)))
