"""Paid Linux benchmark. Run explicitly with --live and a new output directory."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
TASKS = json.loads((HERE / "tasks.json").read_text())
BINARY = ROOT / "rust/target/debug/nonoclaw"
MODEL = "deepseek-v4-flash"


def sandbox(work, home):
    return [
        "bwrap", "--die-with-parent", "--new-session", "--unshare-pid",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
        "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
        "--bind", work, "/work", "--bind", home, "/home/demo", "--chdir", "/work",
        "--clearenv", "--setenv", "HOME", "/home/demo", "--setenv", "LANG", "C.UTF-8",
        "--setenv", "PATH", "/usr/bin:/bin",
    ]


def run(task, profile, cap, output, model):
    with tempfile.TemporaryDirectory() as tmp:
        work = output / "work"
        home = Path(tmp)
        for name in ("target", "companion"):
            path = work / task[name]
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / task[name], path)
        config = dict(models=[model], maxTokens=4096, dreamEnabled=False,
                      vm={"defaultExecution": "host"}, proxyMode="off")
        if profile == "lean":
            config.update(promptProfile="lean", autoSelectMcpTopK=15)
        else:
            config.update(tokenMode="ultra")
        settings = home / ".nonoclaw/settings.json"
        settings.parent.mkdir()
        settings.write_text(json.dumps(config))
        command = sandbox(work, home) + ["--ro-bind", BINARY, "/nonoclaw"]
        for path in ["/etc/ssl", "/etc/hosts", "/etc/nsswitch.conf", "/etc/resolv.conf"]:
            command.extend(["--ro-bind", path, path])
        command.extend(["/nonoclaw", "-p", "--output-format", "json",
                        "--permission-mode", "accept-edits", "--max-turns", str(cap), task["prompt"]])
        started = time.time()
        clock = time.monotonic()
        try:
            proc = subprocess.run(command, capture_output=True, timeout=150)
            data, status = proc.stdout, proc.returncode
        except subprocess.TimeoutExpired as exc:
            data, status = exc.stdout or b"", 124
        seconds = round(time.monotonic() - clock, 2)
    result, tools, models, stop, denied = {}, [], set(), "Incomplete", 0
    for line in data.splitlines():
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if row.get("type") == "result":
            result = row
        event = row.get("envelope", {}).get("event", {})
        kind = event.get("kind")
        if kind == "model_resolved":
            models.add(event["actual_model"])
        elif kind == "tool_queued":
            tools.append(event["tool_name"])
        elif kind == "run_finished":
            stop = event["reason"].split()[0]
        elif kind == "permission_resolved" and event["decision"] == "denied":
            denied += 1
    return dict(task=task["name"], profile=profile, cap=cap, timestamp=started, seconds=seconds,
                status=status, stop=stop, turns=result.get("turns"), usage=result.get("usage"),
                models=sorted(models), tools=tools, denied=denied)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--live", action="store_true", required=True)
    args = parser.parse_args()
    settings = json.loads((Path.home() / ".nonoclaw/settings.json").read_text())
    model = next(m for m in settings["models"] if m["name"] == MODEL)
    if model["baseUrl"].rstrip("/") != "https://api.deepseek.com/anthropic":
        parser.error("Expected the official DeepSeek Anthropic endpoint")
    key = model["apiKey"]
    if key.startswith("$"):
        ref = key.strip("${}")
        key = os.getenv(ref) or settings["env"][ref]
    model.update(apiKey=key, default=True)
    if not shutil.which("bwrap") or not BINARY.is_file():
        parser.error("Build the debug CLI and install bubblewrap first")
    args.output.mkdir(mode=0o700)
    for cap, tasks in [(8, TASKS), (16, TASKS[3:])]:
        for i, task in enumerate(tasks):
            profiles = ["ultra", "lean"]
            if i % 2:
                profiles.reverse()
            for profile in profiles:
                out = args.output.resolve() / f"{cap}-{task['name']}-{profile}"
                row = run(task, profile, cap, out, model)
                (out / "metrics.json").write_text(json.dumps(row))
                print(row, flush=True)
                if row["models"] != [MODEL] or not row["usage"]:
                    raise SystemExit("Incomplete run; inspect metrics before continuing")
                time.sleep(2)


if __name__ == "__main__":
    main()
