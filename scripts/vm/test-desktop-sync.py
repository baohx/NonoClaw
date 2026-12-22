"""Opt-in Linux test. Requires QEMU/KVM, built VM assets and a NonoClaw binary."""
import fcntl
import json
import os
import selectors
import shlex
import socket
import subprocess
import tempfile
import time
from pathlib import Path

# Minimal guest editor. Save through the live X11 desktop with Ctrl+S.
EDITOR = """
import gi
gi.require_version("Gtk","3.0")
from gi.repository import Gtk,Gdk
w=Gtk.Window(title="VerifySync")
entry=Gtk.Entry()
w.add(entry)
def key(w,e):
 if e.keyval==Gdk.KEY_s and e.state&Gdk.ModifierType.CONTROL_MASK:
  open("gui","w").write(entry.get_text())
  Gtk.main_quit()
w.connect("key-press-event",key)
w.show_all()
Gtk.main()
"""


def wait(check, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.5)
    raise TimeoutError(check)


def verify(home, binary, port):
    data = home / ".nonoclaw"
    data.mkdir()
    project = home / "sync-test"
    project.mkdir()
    (data / "settings.json").write_text(json.dumps({
        "vm": {"defaultExecution": "vm", "backend": "qemu", "workspaceMode": "isolated"}
    }))
    for name in ["gui", "both", "gone", "delconf", "reverse", "last", "safe", "removed", "legacy", "preflight", ".env"]:
        (project / name).write_text("base")
    # Only the fixture uses host Git. Check automatic import without an origin
    # and ensure the host's uncommitted work is not replaced by the Git tree.
    subprocess.run(["git", "init", "-qb", "fixture"], cwd=project, check=True)
    subprocess.run(["git", "add", "gui"], cwd=project, check=True)
    subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                    "-c", "commit.gpgsign=false", "commit", "-qm", "base"], cwd=project, check=True)
    expected = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=project, text=True).strip()
    (project / "gui").write_text("pending")
    assets = os.environ.get("NONOCLAW_VM_DIR", str(Path.home() / ".nonoclaw/vm"))
    env = dict(os.environ, HOME=str(home), NONOCLAW_HOME=str(data),
               NONOCLAW_VM_DIR=assets, ANTHROPIC_API_KEY="test")
    server = subprocess.Popen([binary, "--serve-http", f"127.0.0.1:{port}", "--no-open"],
                              cwd=project, env=dict(env, NONOCLAW_DESKTOP_PIPE="1"),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        wait(lambda: any(data.glob("projects/*/vm/default/sync-v2.json")), 180)
        manifest = next(data.glob("projects/*/vm/default/sync-v2.json"))
        instance = manifest.parent
        state = json.loads((instance / "state.json").read_text())
        assert state["backend"] == "Qemu" and state["started_project"] == str(project)

        def guest(command):
            return subprocess.check_output([
                "ssh", "-i", str(Path(assets) / "ssh_key"), "-o", "StrictHostKeyChecking=yes",
                "-o", f"UserKnownHostsFile={instance}/known_hosts", "-p", str(state["ssh_port"]),
                "root@127.0.0.1", "export DISPLAY=:99; cd /workspace/sync-test || exit 1; " + command
            ], text=True, timeout=20).strip()

        alignment = instance / "host-alignment.json"
        wait(alignment.exists)
        status = json.loads(alignment.read_text())
        assert status["ok"] and status["head"] == expected and status["branch"] == "fixture", status
        assert guest("git rev-parse HEAD") == expected
        assert guest("git branch --show-current") == "fixture"
        assert guest("test ! -e .env && cat gui") == "pending"
        assert guest("git show HEAD:gui") == "base"
        print("Automatic alignment preserved uncommitted work", flush=True)
        guest("nohup python3 -c " + shlex.quote(EDITOR) + " >/tmp/term.log 2>&1 </dev/null &")
        wait(lambda: guest("xdotool search --name VerifySync || true"))
        guest("w=$(xdotool search --name VerifySync | head -1); "
              "xdotool windowactivate --sync $w && xdotool type gui-save && xdotool key ctrl+s")
        wait(lambda: (project / "gui").read_text() == "gui-save")
        print("GUI save passed", flush=True)
        # Stage both sides between watcher passes, including a legacy conflict
        # whose host hash still matches the base. The VM must not win that case.
        with (instance / "sync.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            previous = json.loads(manifest.read_text())
            previous["conflicts"]["legacy"] = "old-record"
            manifest.write_text(json.dumps(previous))
            (project / "both").write_text("host")
            (project / "removed").unlink()
            (project / "delconf").write_text("local")
            (project / "reverse").write_text("local")
            guest("printf VM >both; rm delconf gone; printf new >'new file'; mkdir node_modules; "
                  "printf stale >legacy; printf modified >removed; "
                  "echo skipped >node_modules/a; rm safe; ln -s /etc/passwd safe")

        def recovered():
            return {json.loads(info.read_text())["path"]: info.parent
                    for info in instance.glob("conflicts/*/info.json")}

        wait(lambda: (project / "new file").exists() and not (project / "gone").exists()
             and len(recovered()) == 4 and not json.loads(manifest.read_text())["conflicts"])
        assert (project / "both").read_text() == "host"
        assert (project / "delconf").read_text() == "local"
        assert (project / "legacy").read_text() == "base"
        assert not (project / "removed").exists()
        assert guest("test ! -e removed && cat both reverse delconf legacy") == "hostlocallocalbase"
        assert (project / "safe").read_text() == "base"
        assert not (project / "node_modules").exists()
        files = recovered()
        assert (files["both"] / "guest").read_text() == "VM"
        assert (files["both"] / "host").read_text() == "host"
        assert (files["removed"] / "guest").read_text() == "modified"
        assert not (files["delconf"] / "guest").exists()
        assert (files["legacy"] / "guest").read_text() == "stale"

        # A foreground tool must not depend on the next background scan.
        with (instance / "sync.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            (project / "preflight").write_text("new-host")
            guest("printf old-guest >preflight")
            request = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                  "params": {"name": "Bash", "arguments": {"command": "cat preflight"}}})
            client = subprocess.Popen([binary, "--mcp-serve"], cwd=project, env=env,
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            client.stdin.write(request + "\n")
            client.stdin.flush()
            time.sleep(0.3)
            assert client.poll() is None
        response, _ = client.communicate(timeout=45)
        result = json.loads(response)["result"]
        assert not result["isError"] and "new-host" in result["content"][0]["text"], result
        assert (recovered()["preflight"] / "guest").read_text() == "old-guest"
        print("Host wins, old conflicts, recovery and tool preflight passed", flush=True)
        guest("printf resolved >both")
        wait(lambda: (project / "both").read_text() == "resolved")
        # Break only this test VM's manifest. The desktop must remain usable
        # after the backend refuses to quit, and retry must flush the last save.
        with (instance / "sync.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            saved = manifest.read_bytes()
            manifest.write_bytes(b"{")
            guest("printf final >last")
        try:
            server.stdin.write(b"quit\n")
            server.stdin.flush()
            with selectors.DefaultSelector() as ready:
                ready.register(server.stdout, selectors.EVENT_READ)
                output = b""
                while b"NONOCLAW_SYNC_FAILED" not in output:
                    assert ready.select(timeout=40), "no failure response"
                    chunk = os.read(server.stdout.fileno(), 4096)
                    assert chunk, "backend closed before reporting the failed sync"
                    output += chunk
            assert server.poll() is None
            assert (instance / "sync-pending").exists()
            assert guest("cat last") == "final"
        finally:
            manifest.write_bytes(saved)
        print("Failed quit retained the live VM and pending marker", flush=True)
    finally:
        server.terminate()
        assert server.wait(timeout=155) == 0
    assert (project / "last").read_text() == "final"
    assert json.loads((instance / "state.json").read_text())["state"] == "Stopped"
    print("Conflict recovery, independent changes and shutdown flush passed")


if __name__ == "__main__":
    exe = Path(os.environ.get("NONOCLAW_BIN", "rust/target/debug/nonoclaw")).resolve()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    with tempfile.TemporaryDirectory(dir=Path.home()) as tmp:
        verify(Path(tmp), exe, port)
