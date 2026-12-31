"""Configure only non-secret defaults and one exact repository bridge."""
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
    prefixes = ("https://github.com/", "git@github.com:")
    root = settings["root"]
    origin = None
    if os.path.isdir(root + "/.git"):
        origin = git("-C", root, "config", "--get", "remote.origin.url", optional=True)
    # Never install broad github.com insteadOf rules. They can rewrite another
    # repository and make Git report a misleading remote-mismatch error. The
    # bridge is needed only for this project's exact literal origin.
    normalized_origin = origin.lower() if origin else ""
    exact_origins = tuple((prefix + settings["repo"] + ".git").lower() for prefix in prefixes) \
        + tuple((prefix + settings["repo"]).lower() for prefix in prefixes)
    if normalized_origin in exact_origins:
        rule = target + ".origin"
        git("config", "--file", rule, "--replace-all",
            "url." + settings["base"] + ".insteadOf", origin)
        git("config", "--file", tmp.name, "includeIf.hasconfig:remote.*.url:" + origin + ".path", rule)
    os.replace(tmp.name, target)
finally:
    if os.path.exists(tmp.name):
        os.unlink(tmp.name)
