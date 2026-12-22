"""Configure only non-secret defaults. The include vanishes on guest reboot."""
import json
import os
import subprocess
import sys
import tempfile

settings = json.loads(sys.argv[1])
target = "/run/nonoclaw-github.gitconfig"


def git(*args, optional=False):
    proc = subprocess.run(["git", *args], cwd="/", capture_output=True, text=True)
    if not (optional and proc.returncode == 1):
        proc.check_returncode()
    return proc.stdout.rstrip("\n")


# Preserve existing global and repository-local settings, even across upgrades.
if target not in git("config", "--global", "--get-all", "include.path", optional=True).splitlines():
    git("config", "--global", "--add", "include.path", target)
with tempfile.NamedTemporaryFile(dir="/run", delete=False) as tmp:
    pass
try:
    for field in ("name", "email"):
        key = "user." + field
        if settings[field] and not git("config", "--global", "--no-includes", "--get", key, optional=True):
            git("config", "--file", tmp.name, key, settings[field])

    git("config", "--file", tmp.name, "nonoclaw.githubAuth", settings["githubAuth"])
    if settings.get("pushBranch"):
        git("config", "--file", tmp.name, "nonoclaw.pushBranch", settings["pushBranch"])
    names = set(settings["names"])
    prefixes = ("https://github.com/", "git@github.com:")
    root = settings["root"]
    origin = None
    if os.path.isdir(root + "/.git"):
        origin = git("-C", root, "config", "--get", "remote.origin.url", optional=True)
        for prefix in prefixes:
            raw = origin.removeprefix(prefix).removesuffix(".git")
            if raw.lower() == settings["repo"]:
                names.add(raw)
    for name in names:
        for prefix in prefixes:
            git("config", "--file", tmp.name, "--add",
                "url." + settings["base"] + ".git.insteadOf", prefix + name + ".git")
            if origin == prefix + name:
                # Extensionless names are prefixes of unrelated repositories.
                # Activate that rule only inside a repository with this exact origin.
                rule = target + ".origin"
                git("config", "--file", rule, "--replace-all",
                    "url." + settings["base"] + ".insteadOf", origin)
                git("config", "--file", tmp.name, "includeIf.hasconfig:remote.*.url:" + origin + ".path", rule)
    os.replace(tmp.name, target)
finally:
    if os.path.exists(tmp.name):
        os.unlink(tmp.name)
