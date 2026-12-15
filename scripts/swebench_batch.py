#!/usr/bin/env python3
"""
SWE-bench batch runner for NonoClaw — with isolated uv venvs per repo.

Each repo gets its own venv (correct Python version), deps installed once,
then each task runs: agent → patch → evaluate tests in the venv.

Usage:
  python3 swebench_batch.py <task_id> [task_id2 ...] [--model MODEL] [--timeout SECS]
"""
import json, subprocess, sys, os, time, shutil, shlex, re

CYAN='\033[0;36m'; GREEN='\033[0;32m'; RED='\033[0;31m'; YELLOW='\033[1;33m'; NC='\033[0m'
def log(m, c=''): print(f"{c}{m}{NC}", flush=True)

# ── Config ──
MODEL = 'deepseek-v4-pro'
AGENT_TIMEOUT = 300
MAX_TURNS = 20

# Python version per repo (SWE-bench official defaults)
REPO_PYVER = {
    'pylint-dev/pylint': '3.9',
    'psf/requests': '3.9',
    'pallets/flask': '3.9',
    'pydata/xarray': '3.10',
    'mwaskom/seaborn': '3.9',
    'pytest-dev/pytest': '3.9',
    'sphinx-doc/sphinx': '3.9',
    'django/django': '3.10',
    'sympy/sympy': '3.9',
}

# Extra pip packages per repo (beyond editable install)
REPO_EXTRAS = {
    'pydata/xarray': ['pytest<8', 'numpy<2'],
    'pylint-dev/pylint': ['pytest<8', 'pytest-cov', 'astroid==2.5.6'],
    'psf/requests': ['pytest<8', 'pytest-httpbin'],
    'pallets/flask': ['pytest<8', 'werkzeug>=2.3,<3.0', 'itsdangerous>=2.1,<3.0'],
    'mwaskom/seaborn': ['pytest<8', 'statsmodels', 'matplotlib'],
    # setuptools<60: pytest 4.x addini API breaks with setuptools>=60's typeguard pytest plugin
    'pytest-dev/pytest': ['pytest<8', 'setuptools<60'],
    'sphinx-doc/sphinx': ['pytest<8'],
    'django/django': ['pytest<8'],
    'sympy/sympy': ['pytest<8'],
}

# Parse args
TASK_IDS = []
i = 1
while i < len(sys.argv):
    a = sys.argv[i]
    if a == '--model' and i+1 < len(sys.argv):
        MODEL = sys.argv[i+1]; i += 2
    elif a == '--timeout' and i+1 < len(sys.argv):
        AGENT_TIMEOUT = int(sys.argv[i+1]); i += 2
    elif a == '--max-turns' and i+1 < len(sys.argv):
        MAX_TURNS = int(sys.argv[i+1]); i += 2
    elif a.startswith('--'):
        i += 1
    else:
        TASK_IDS.append(a); i += 1

if not TASK_IDS:
    print("Usage: swebench_batch.py <task_id>... [--model M] [--timeout S]")
    sys.exit(1)

WORK_ROOT = os.environ.get('SWEBENCH_WORK_ROOT', os.path.expanduser('~/swebench-work'))
TASK_ROOT = os.environ.get('SWEBENCH_TASK_ROOT', os.path.expanduser('~/swebench-tasks'))
# Per-task results live OUTSIDE work_dir — `git clean -fd` inside the repo
# checkout must never delete result files.
RESULT_ROOT = f"{WORK_ROOT}/_results"
os.makedirs(RESULT_ROOT, exist_ok=True)

results = []

def save_result(r):
    results.append(r)
    json.dump(r, open(f"{RESULT_ROOT}/{r['task']}.json", 'w'), indent=2)

def sh(cmd, cwd=None, timeout=300):
    try:
        return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return None

# venv cache: repo -> (venv_path, python_path)
venv_cache = {}

def get_venv(repo, work_dir, task_id):
    """Create/reuse a uv venv per task (isolated deps per base commit)."""
    pyver = REPO_PYVER.get(repo, '3.9')
    # Per-task venv: different base commits need different dependency sets
    venv_dir = f"{WORK_ROOT}/venvs/{task_id}"
    py = f"{venv_dir}/bin/python"

    if not os.path.exists(py):
        log(f"  Creating venv (Python {pyver}) for {task_id}...", YELLOW)
        r = sh(['uv', 'venv', '--python', pyver, venv_dir], timeout=120)
        if not r:
            log(f"  ⚠️ venv creation failed", RED)
            return None
        # bootstrap pip
        sh([py, '-m', 'ensurepip'], timeout=60)
        # install the repo editable + extras
        install_cmd = [py, '-m', 'pip', 'install', '--quiet', '-e', '.']
        for extra in REPO_EXTRAS.get(repo, []):
            install_cmd.append(extra)
        r = sh(install_cmd, cwd=work_dir, timeout=600)
        if r and r.returncode != 0:
            log(f"  ⚠️ dep install had issues (continuing anyway)", YELLOW)

    return (venv_dir, py)

for task_id in TASK_IDS:
    task_file = f"{TASK_ROOT}/{task_id}.json"
    if not os.path.exists(task_file):
        log(f"⚠️ Missing {task_file}", RED); continue
    task = json.load(open(task_file))
    repo = task['repo']; base_commit = task['base_commit']
    # Dataset PTP occasionally contains pytest progress junk ('[100%]', '[...]').
    _clean = lambda xs: [t for t in xs if t and not t.lstrip().startswith('[')]
    ftp = _clean(task['FAIL_TO_PASS']); ptp = _clean(task['PASS_TO_PASS'])[:8]
    test_patch = task['test_patch']; golden = task['patch']

    log(f"\n{'═'*72}", CYAN)
    log(f"  {task_id}  ({repo})  model={MODEL}", CYAN)
    log(f"{'═'*72}", CYAN)

    work_dir = f"{WORK_ROOT}/{task_id}"

    # ── Setup repo ──
    log(f"[1/4] Repo setup...", YELLOW)
    if not os.path.exists(work_dir):
        mirror = os.path.expanduser(f"~/swebench-data/mirrors/{repo.replace('/', '__')}.git")
        src = mirror if os.path.isdir(mirror) else f'https://github.com/{repo}.git'
        r = sh(['git', 'clone', '--quiet', src, work_dir], timeout=600)
        if r is None or r.returncode != 0:
            log(f"  ✗ clone failed", RED)
            shutil.rmtree(work_dir, ignore_errors=True)
            save_result({'task':task_id,'resolved':False,'error':'clone'})
            continue
    else:
        sh(['git', 'fetch', '--all'], cwd=work_dir, timeout=600)
    r = sh(['git', 'checkout', '-f', base_commit], cwd=work_dir)
    if r is None or r.returncode != 0:
        log(f"  ✗ checkout {base_commit[:8]} failed", RED)
        save_result({'task':task_id,'resolved':False,'error':'checkout'})
        continue
    sh(['git', 'clean', '-fd'], cwd=work_dir)
    sh(['git', 'reset', '--hard', base_commit], cwd=work_dir)

    # ── venv + deps ──
    vp = get_venv(repo, work_dir, task_id)
    if not vp:
        save_result({'task':task_id,'resolved':False,'error':'venv'}); continue
    venv_dir, py = vp

    # ── baseline check ──
    log(f"[2/4] Baseline...", YELLOW)
    # Write test patch OUTSIDE work_dir so git clean doesn't delete it
    tp_file = f"{WORK_ROOT}/_patches/{task_id}.patch"
    os.makedirs(f"{WORK_ROOT}/_patches", exist_ok=True)
    open(tp_file,'w').write(test_patch)
    r = sh(['git','apply',tp_file], cwd=work_dir)
    if r is None or r.returncode != 0:
        sh(['git','apply','--3way',tp_file], cwd=work_dir)

    baseline_fail = True
    if ftp:
        r = sh([py,'-m','pytest',ftp[0],'-x','--tb=line','-q'], cwd=work_dir, timeout=90)
        if r and r.returncode == 0:
            baseline_fail = False
            log(f"  ⚠️ baseline test PASSED unexpectedly (env issue?)", YELLOW)

    # reset test patch
    sh(['git','checkout','-f','--','.'], cwd=work_dir)
    sh(['git','clean','-fd'], cwd=work_dir)

    # — test feedback loop (fair to both harnesses): re-apply test_patch so the
    # FAIL_TO_PASS tests exist while the agent works; the agent may run them.
    r = sh(['git','apply',tp_file], cwd=work_dir)
    if r is None or r.returncode != 0:
        sh(['git','apply','--3way',tp_file], cwd=work_dir)
    test_paths = re.findall(r'^diff --git a/\S+ b/(\S+)', test_patch, re.M)
    test_cmd = f"{shlex.quote(py)} -m pytest " + ' '.join(shlex.quote(t) for t in ftp) + ' -x --tb=short -q'

    # ── Run agent ──
    log(f"[3/4] Agent ({MODEL})...", YELLOW)
    prompt = f"""You are working on the {repo} repository (checked out in the current directory).

## Issue
{task['problem_statement']}

## Instructions
1. Read the relevant source files to understand the codebase
2. Identify the root cause of the issue
3. Implement a minimal fix in the source code (do NOT modify test files)
4. Keep the fix minimal and follow existing code conventions
5. You can verify your fix by running the tests (they are currently failing):
   `{test_cmd}`"""

    cmd = ['nonoclaw','-p','--permission-mode','bypassPermissions',
           '--max-turns',str(MAX_TURNS),'--output-format','json',
           '--model',MODEL,prompt]
    t0 = time.time()
    stdout = ''
    try:
        ap = subprocess.run(cmd, cwd=work_dir, capture_output=True, text=True, timeout=AGENT_TIMEOUT)
        stdout = ap.stdout or ''
    except subprocess.TimeoutExpired:
        pass
    at = time.time() - t0
    # Record run outcome so provider failures / max turns are visible in result JSON.
    agent_status = agent_reason = None
    agent_turns = None
    for line in stdout.splitlines():
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        if ev.get('type') == 'run_event' and ev.get('envelope', {}).get('event', {}).get('kind') == 'run_finished':
            fin = ev['envelope']['event']
            agent_status = fin.get('status')
            agent_reason = fin.get('reason')
            agent_turns = fin.get('turns')

    # restore test files to base so agent edits to test files are not part of
    # the evaluated patch (official SWE-bench: modifying tests = failure)
    for p in test_paths:
        base_has = sh(['git','cat-file','-e',f'{base_commit}:{p}'], cwd=work_dir)
        if base_has and base_has.returncode == 0:
            sh(['git','checkout',base_commit,'--',p], cwd=work_dir)
        else:
            try: os.remove(os.path.join(work_dir,p))
            except OSError: pass
    diff = sh(['git','diff',base_commit], cwd=work_dir)
    # Keep diff verbatim: stripping eats the trailing context blank line (' \n')
    # and corrupts the hunk for git apply
    agent_patch = diff.stdout if diff else ''
    log(f"  agent {at:.0f}s, patch {len(agent_patch.splitlines())} lines", GREEN if agent_patch else RED)

    # ── Evaluate ──
    log(f"[4/4] Evaluate...", YELLOW)
    # Official SWE-bench flow: save agent patch, reset all, apply test patch,
    # then re-apply agent patch. Conflict with test patch => unresolved.
    agent_patch_file = f"{WORK_ROOT}/_patches/{task_id}.agent.patch"
    open(agent_patch_file,'w').write(agent_patch)
    sh(['git','checkout','-f','--','.'], cwd=work_dir)
    sh(['git','clean','-fd'], cwd=work_dir)
    r = sh(['git','apply',tp_file], cwd=work_dir)
    if r is None or r.returncode != 0:
        sh(['git','apply','--3way',tp_file], cwd=work_dir)
    check = sh(['git','apply','--check','--reverse',tp_file], cwd=work_dir)
    if check is None or check.returncode != 0:
        log(f"  ✗ test_patch failed to apply", RED)
        save_result({'task':task_id,'resolved':False,'error':'test_patch_apply'})
        continue
    if agent_patch:
        r = sh(['git','apply','--3way',agent_patch_file], cwd=work_dir)
        if r is None or r.returncode != 0:
            log(f"  ✗ agent patch conflicts with test patch", RED)
            save_result({'task':task_id,'resolved':False,'error':'patch_conflict'})
            continue

    ftp_pass = ftp_total = len(ftp)
    for t in ftp:
        r = sh([py,'-m','pytest',t,'-x','--tb=line','-q'], cwd=work_dir, timeout=90)
        if r is None or r.returncode != 0:
            ftp_pass -= 1
            log(f"    ❌ {t}", RED)
        else:
            log(f"    ✅ {t}", GREEN)

    ptp_pass = ptp_total = len(ptp)
    for t in ptp:
        r = sh([py,'-m','pytest',t,'-x','--tb=line','-q'], cwd=work_dir, timeout=90)
        if r is None or r.returncode != 0:
            ptp_pass -= 1

    resolved = (ftp_pass == ftp_total) and (ptp_pass == ptp_total)
    result = {
        'task': task_id, 'repo': repo, 'resolved': bool(resolved),
        'agent_time_s': round(at,1),
        'agent_patch_lines': len(agent_patch.splitlines()) if agent_patch else 0,
        'golden_patch_lines': len(golden.splitlines()),
        'ftp_pass': f'{ftp_pass}/{ftp_total}', 'ptp_pass': f'{ptp_pass}/{ptp_total}',
        'baseline_fail': baseline_fail, 'pyver': REPO_PYVER.get(repo,'3.9'),
        'agent_status': agent_status, 'agent_reason': agent_reason, 'agent_turns': agent_turns,
    }
    save_result(result)
    icon = '✅ RESOLVED' if resolved else '❌ UNRESOLVED'
    log(f"  → {icon} (ftp={ftp_pass}/{ftp_total}, ptp={ptp_pass}/{ptp_total}, {at:.0f}s)", GREEN if resolved else RED)

# ── Summary ──
log(f"\n{'═'*72}", CYAN)
log(f"  SUMMARY ({MODEL})", CYAN)
log(f"{'═'*72}", CYAN)
n = sum(1 for r in results if r['resolved'])
t = len(results)
if t:
    log(f"  Resolved: {n}/{t} ({n/t*100:.0f}%)", GREEN)
for r in results:
    icon = '✅' if r['resolved'] else '❌'
    err = f" [error={r.get('error')}]" if r.get('error') else ''
    log(f"  {icon} {r['task']:40s} ftp={r.get('ftp_pass','?'):6s} ptp={r.get('ptp_pass','?'):6s} {r.get('agent_time_s',0):5.0f}s py={r.get('pyver','?')}{err}")
json.dump(results, open(f"{RESULT_ROOT}/_batch_results.json",'w'), indent=2)
log(f"\n  Saved to {RESULT_ROOT}/_batch_results.json", CYAN)
