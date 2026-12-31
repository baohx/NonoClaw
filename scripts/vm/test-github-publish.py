"""Run a first publication from an isolated QEMU guest. No real GitHub writes."""
import base64
import json
import os
from pathlib import Path
import runpy
import secrets
import shutil
import subprocess
import tempfile
import threading
from http.server import ThreadingHTTPServer

HERE = Path(__file__).resolve().parent
GitHttp = runpy.run_path(str(HERE / "test-github-transport.py"))["GitHttp"]


class Github(GitHttp):
    def reply(self, code, data):
        self.send_response(code)
        self.send_header("X-OAuth-Scopes", "repo")
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(data).encode())

    def do_GET(self):
        server = self.server
        auth = self.headers.get("Authorization")
        if self.path.startswith("/org/example.git/"):
            if auth != server.basic:
                return self.send_error(401)
            if self.path.endswith("/git-receive-pack"):
                server.pushes += 1
                if server.pushes == 1:
                    return self.send_error(503)
            return super().do_GET()
        if auth != "Bearer " + server.secret:
            return self.send_error(401)
        path = self.path.split("?")[0].lower()
        if path == "/user":
            return self.reply(200, dict(login="Org", type="User"))
        if path == "/user/repos":
            if self.command == "GET":
                return self.reply(200, [server.meta] if server.repo.exists() else [])
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            server.creations.append(data)
            if data != dict(name="Example", description="test", private=True, auto_init=False):
                return self.send_error(422)
            if server.repo.exists():
                return self.send_error(422)
            subprocess.run(["git", "init", "-q", "--bare", "-b", "main", server.repo],
                           check=True, env=server.env)
            return self.reply(201, server.meta)
        if path == "/repos/org/example":
            return self.reply(200, server.meta) if server.repo.exists() else self.reply(404, {})
        if path in ("/repos/org/example/branches", "/repos/org/example/tags"):
            refs = "refs/heads" if path.endswith("/branches") else "refs/tags"
            names = subprocess.check_output(["git", "-C", server.repo, "for-each-ref",
                                              "--format=%(refname)", refs], env=server.env)
            return self.reply(200, [{"name": n.decode()} for n in names.splitlines()])
        self.send_error(404)

    do_POST = do_GET


def exercise(home, server):
    data = home / ".nonoclaw"
    data.mkdir()
    (home / "Example").mkdir()
    server.env = dict(HOME=str(home), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1")
    server.secret = secrets.token_hex(24)
    server.basic = "Basic " + base64.b64encode(("x-access-token:" + server.secret).encode()).decode()
    server.repo = home / "org/example.git"
    server.meta = dict(full_name="Org/Example", id=19, private=True, archived=False, permissions={"push": True})
    server.creations, server.requests, server.pushes = [], [], 0
    cli = home / "gh"
    cli.write_text("#!/bin/sh\ncase \"$1\" in\nauth) echo " + server.secret + ";;\napi) echo Org;;\n*) exit 1;;\nesac\n")
    cli.chmod(0o700)
    url = f"http://127.0.0.1:{server.server_port}"
    env = dict(server.env, CARGO_HOME=str(Path.home() / ".cargo"), RUSTUP_HOME=str(Path.home() / ".rustup"),
               NONOCLAW_HOME=str(data), NONOCLAW_VM_DIR=os.environ.get("NONOCLAW_VM_DIR", str(Path.home() / ".nonoclaw/vm")),
               NONOCLAW_VM_GITHUB_AUTH="gh", NONOCLAW_TEST_GITHUB_API_URL=url, NONOCLAW_TEST_GITHUB_URL=url)
    env["PATH"] = str(home) + os.pathsep + env["PATH"]
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        proc = subprocess.run(["cargo", "test", "--locked", "--offline", "-p", "nonoclaw-tools", "--lib",
                               "-j", "2", "first_publish_qemu", "--", "--ignored", "--nocapture"],
                              cwd=HERE.parents[1] / "rust", env=env, text=True,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    finally:
        server.shutdown()
        worker.join()
    assert server.secret not in proc.stdout and server.basic not in proc.stdout
    print(proc.stdout, flush=True)
    assert proc.returncode == 0 and "1 passed" in proc.stdout
    # Only the interrupted first push and the successful retry send a pack.
    # Reconfirming the same SHA must leave the remote untouched.
    assert len(server.creations) == 1, len(server.creations)
    assert server.pushes == 2, server.pushes
    git = ["git", "-C", server.repo]
    sha = subprocess.check_output(git + ["rev-parse", "main"], env=server.env, text=True).strip()
    assert "verified main " + sha in proc.stdout
    assert subprocess.check_output(git + ["ls-tree", "--name-only", "main"], env=server.env) == b"file\n"
    assert not (home / "Example/.git").exists()
    print("Verified one private creation, interrupted push, retry, upstream, SHA and committed files.")


if __name__ == "__main__":
    root = Path(tempfile.mkdtemp(prefix="nc-publish-", dir=Path.home()))
    print("Isolated VM home", root, flush=True)
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Github) as fixture:
            exercise(root, fixture)
    finally:
        data_dir = root / ".nonoclaw"
        if any(data_dir.rglob("qemu.pid")) or any(
                json.loads(file.read_text()).get("state") != "Stopped"
                for file in data_dir.glob("projects/*/vm/*/state.json")):
            print("VM shutdown unconfirmed, keeping", root)
        else:
            shutil.rmtree(root)
