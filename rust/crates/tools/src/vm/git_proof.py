"""Shared by the panel and the cloud broker's independent ancestry check."""
import subprocess


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def git(*args, optional=False, timeout=25, env=None, error="Git 操作失败，请检查 VM 仓库状态"):
    result = subprocess.run(
        ["git", "--no-pager", "--no-optional-locks", "--literal-pathspecs",
         "-c", "core.fsmonitor=false", "-c", "http.followRedirects=false", *args],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        timeout=timeout, env=env)
    if optional and result.returncode == 1:
        return ""
    require(result.returncode == 0, error)
    return result.stdout.decode().rstrip("\n")


def ancestry_proof(old, head):
    reason = "无法验证快进，请先获取远端并合并最新提交"
    chain = git("rev-list", "--ancestry-path", "--parents", "--reverse", "--topo-order",
                old + ".." + head, error=reason)
    sizes = subprocess.run(["git", "cat-file", "--batch-check=%(objectname) %(objectsize)"],
                           input="".join(row[:40] + "\n" for row in chain.splitlines()),
                           text=True, capture_output=True, timeout=25)
    require(sizes.returncode == 0, reason)
    weights = {oid: int(size) + 44 for oid, size in (line.split() for line in sizes.stdout.splitlines())}
    distance = {old: 0}
    route = {}
    for row in chain.splitlines():
        commit, *parents = row.split()
        parent = min((p for p in parents if p in distance), key=distance.get, default=None)
        if parent:
            distance[commit] = distance[parent] + weights[commit]
            route[commit] = parent
    require(head in route, reason)
    proof = bytearray()
    current = head
    with subprocess.Popen(["git", "cat-file", "--batch"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as batch:
        try:
            while current != old:
                batch.stdin.write(current.encode() + b"\n")
                batch.stdin.flush()
                info = batch.stdout.readline().split()
                require(len(info) == 3 and info[1] == b"commit", reason)
                size = int(info[2])
                require(len(proof) + size + 44 <= 16 * 1024 * 1024, "提交历史过大，请分批推送")
                raw = batch.stdout.read(size)
                require(batch.stdout.read(1) == b"\n", reason)
                current = route[current]
                proof.extend(size.to_bytes(4, "big") + raw + current.encode())
        finally:
            batch.stdin.close()
    return proof
