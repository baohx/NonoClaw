"""Boot a disposable QEMU guest against a loopback GitHub App and Smart HTTP server."""
import base64
import json
import os
import secrets
import shutil
import subprocess
import tempfile
import threading
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

RUST = Path(__file__).resolve().parents[2] / "rust"


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def decode(part):
    return base64.urlsafe_b64decode(part + "=" * (-len(part) % 4))


def basic(token):
    return "Basic " + base64.b64encode(f"x-access-token:{token}".encode()).decode()


def verify_signature(public, jwt):
    header, payload, signature = jwt.split(".")
    with tempfile.NamedTemporaryFile(dir=public.parent) as sig:
        sig.write(decode(signature))
        sig.flush()
        subprocess.run(["openssl", "dgst", "-sha256", "-verify", public,
                        "-signature", sig.name], input=f"{header}.{payload}".encode(),
                       check=True, capture_output=True)
    check(json.loads(decode(header))["alg"] == "RS256", "wrong algorithm")
    claims = json.loads(decode(payload))
    now = time.time()
    check(str(claims["iss"]) == "123" and claims["iat"] <= now < claims["exp"] <= now + 600,
          "invalid app ID or JWT lifetime")


class Github(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path, _, query = self.path.partition("?")
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        auth = self.headers.get("Authorization", "")
        if path == "/app/installations/456/access_tokens" and self.command == "POST":
            self.issue(auth, json.loads(body))
            return
        if not path.startswith("/org/example.git/"):
            return self.send_error(404)
        scope = "write" if "git-receive-pack" in self.path else "read"
        actual, expires = self.server.tokens.get(auth, ("", 0))
        if scope != actual or expires <= time.time():
            return self.send_error(401)

        if scope == "write" and self.command == "GET" and not self.server.revoked:
            self.server.revoked = True
            del self.server.tokens[auth]
            return self.send_error(401)
        env = dict(self.server.git_env, GIT_PROJECT_ROOT=str(self.server.root),
                   GIT_HTTP_EXPORT_ALL="1", REMOTE_USER="app", PATH_INFO=path,
                   QUERY_STRING=query, REQUEST_METHOD=self.command,
                   CONTENT_TYPE=self.headers.get("Content-Type", ""),
                   CONTENT_LENGTH=str(len(body)))
        if protocol := self.headers.get("Git-Protocol"):
            env["HTTP_GIT_PROTOCOL"] = protocol
        raw = subprocess.check_output(["git", "http-backend"], env=env, input=body)
        headers, data = raw.split(b"\r\n\r\n", 1)
        self.send_response(200)
        for header in headers.decode().splitlines():
            self.send_header(*header.split(": ", 1))
        self.end_headers()
        self.wfile.write(data)

    do_POST = do_GET

    def issue(self, auth, request):
        check(auth.startswith("Bearer "), "missing app JWT")
        jwt = auth[7:]
        self.server.sensitive.append(jwt)
        verify_signature(self.server.root / "public.pem", jwt)
        permissions = request["permissions"]
        scope = permissions["contents"]
        check(request["repositories"] == ["example"] and scope in ("read", "write")
              and permissions == {"contents": scope}, "unexpected scope")
        token = secrets.token_urlsafe(32)
        self.server.sensitive.extend([token, basic(token)])
        first_read = scope == "read" and not any(s == "read" for s, _ in self.server.tokens.values())
        expiry = time.time() + (2 if first_read else 3600)
        self.server.tokens[basic(token)] = scope, expiry
        response = dict(token=token, expires_at=datetime.fromtimestamp(expiry, timezone.utc).isoformat(),
                        permissions=permissions, repository_selection="selected",
                        repositories=[{"full_name": "Org/Example"}])
        data = json.dumps(response).encode()
        self.send_response(201)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def exercise(root, server):
    server.root = root
    server.tokens = {}
    server.revoked = False
    server.git_env = dict(HOME=str(root), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1")
    key = root / "private.pem"
    subprocess.run(["openssl", "genrsa", "-traditional", "-out", key, "2048"], check=True)
    key.chmod(0o600)
    subprocess.run(["openssl", "rsa", "-in", key, "-pubout", "-out", root / "public.pem"],
                   check=True, capture_output=True)
    server.sensitive = [key.read_text().splitlines()[1]]

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=root, env=server.git_env,
                                       text=True).strip()

    git("init", "-q", "-b", "main", "source")
    (root / "source/seed").write_text("seed\n")
    git("-C", "source", "add", "seed")
    git("-C", "source", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
        "commit", "-qm", "seed")
    git("-C", "source", "switch", "-qc", "upstream")
    (root / "source/incoming").write_text("remote update\n")
    git("-C", "source", "add", "incoming")
    git("-C", "source", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
        "commit", "-qm", "upstream change")
    git("-C", "source", "switch", "-q", "main")
    git("clone", "-q", "--bare", "source", "org/example.git")
    project = root / "project"
    git("init", "-q", "-b", "main", "project")
    git("-C", "project", "remote", "add", "origin", "https://github.com/Org/Example.git")
    home = Path.home()
    data = root / ".nonoclaw"
    data.mkdir()
    env = dict(server.git_env,
               CARGO_HOME=os.environ.get("CARGO_HOME", str(home / ".cargo")),
               RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(home / ".rustup")),
               NONOCLAW_HOME=str(data),
               NONOCLAW_VM_DIR=str(Path(os.environ.get("NONOCLAW_VM_DIR", home / ".nonoclaw/vm")).resolve()),
               NONOCLAW_VM_GITHUB_AUTH="app", NONOCLAW_GITHUB_APP_ID="123",
               NONOCLAW_GITHUB_APP_INSTALLATION_ID="456", NONOCLAW_GITHUB_APP_PRIVATE_KEY=str(key),
               NONOCLAW_GITHUB_APP_PROJECT=str(project), NONOCLAW_GITHUB_APP_REPOSITORY="Org/Example",
               NONOCLAW_GITHUB_APP_PUSH_BRANCH="bot/test",
               NONOCLAW_TEST_GITHUB_URL=f"http://127.0.0.1:{server.server_port}")
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        result = subprocess.run(["cargo", "test", "--offline", "-p", "nonoclaw-tools", "--lib",
                                 "cloud_github_vm", "--", "--ignored", "--nocapture"],
                                env=env, cwd=RUST, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True)
    finally:
        server.shutdown()
        worker.join()
    check(not any(s in result.stdout for s in server.sensitive), "secret leaked into test output")
    print(result.stdout, flush=True)
    check(result.returncode == 0 and "test result: ok. 1 passed" in result.stdout, "VM test failed")
    scopes = [s for s, _ in server.tokens.values()]
    check(server.revoked and scopes.count("read") >= 2 and "write" in scopes, "missing renewal or write grant")
    bare = ("--git-dir=org/example.git",)
    check(git(*bare, "rev-parse", "main") == git("-C", "source", "rev-parse", "HEAD"),
          "main changed")
    check(git(*bare, "rev-list", "--left-right", "--count", "upstream...bot/test").split() == ["0", "2"],
          "expected two commits on bot/test after upstream")
    check(git(*bare, "show", "bot/test:incoming") == "remote update", "missing pulled file")
    print("Verified RS256, read renewal, 401 recovery, pull, scoped writes, two commits on bot/test, unchanged main.")


if __name__ == "__main__":
    folder = Path(tempfile.mkdtemp(prefix="nc-app-", dir=Path.home()))
    print(f"Isolated VM home: {folder}", flush=True)
    try:
        with ThreadingHTTPServer(("127.0.0.1", 0), Github) as fixture:
            exercise(folder, fixture)
    finally:
        data_dir = folder / ".nonoclaw"
        if any(data_dir.rglob("qemu.pid")) or any(
            json.loads(file.read_text()).get("state") != "Stopped"
            for file in data_dir.glob("projects/*/vm/*/state.json")
        ):
            print(f"VM shutdown unconfirmed, keeping {folder}")
        else:
            shutil.rmtree(folder)
