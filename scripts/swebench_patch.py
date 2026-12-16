"""Collect the evaluated patch in a local or Docker SWE-bench checkout."""
import subprocess
import tempfile


# A scratch index lets Git see new files without staging them in the checkout.
# Ignore benchmark artifacts even in projects without Python ignore rules.
_DIFF = r"""
set -eu
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export GIT_INDEX_FILE="$tmp/index"
base=$1
shift
git read-tree "$base"
git add -N -- . "$@" ':(exclude).aider*' ':(exclude)_issue_prompt.md' ':(exclude).nonoclaw' \
    ':(exclude)*.py[co]' ':(exclude,glob)**/__pycache__/**' ':(exclude,glob)**/.pytest_cache/**' \
    ':(exclude,glob)**/*.egg-info/**' ':(exclude,glob).coverage' ':(exclude,glob).venv'
git diff --binary "$base" -- . "$@"
"""


def _test_paths(test_patch):
    # Let Git decode quoted paths, spaces and additions outside the caller's repo.
    if not test_patch.strip():
        return []
    with tempfile.TemporaryDirectory() as tmp:
        stats = subprocess.run(['git', 'apply', '--numstat', '-z'], input=test_patch,
                               cwd=tmp, text=True, stdout=subprocess.PIPE, check=True).stdout
    return [row.split('\t', 2)[2] for row in stats.split('\0') if row]


def collect_patch(repo, base, test_patch, *, container=None):
    exclusions = [f':(exclude,literal){path}' for path in _test_paths(test_patch)]
    cmd = ['bash', '-c', _DIFF, 'swebench-patch', base, *exclusions]
    if container:
        cmd = ['docker', 'exec', '-w', '/testbed', '-e', 'GIT_CONFIG_COUNT=1',
               '-e', 'GIT_CONFIG_KEY_0=core.fileMode', '-e', 'GIT_CONFIG_VALUE_0=false',
               container, *cmd]
    return subprocess.run(cmd, cwd=repo, check=True, stdout=subprocess.PIPE,
                          timeout=120).stdout.decode('utf-8')
