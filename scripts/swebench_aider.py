#!/usr/bin/env python3
"""
Aider baseline runner — single-pass, faithful to aider native workflow.

Mirrors swebench_batch.py (NonoClaw) exactly: fresh checkout at base_commit,
ONE autonomous session, prompt = problem statement + "make a minimal source
fix", model finds files itself (repo-map is aider's discovery, exactly as
NonoClaw's ls/Grep). No files pre-added, no test files handed over, no
chat-history reuse (all .aider* state wiped per task). Same venvs, same eval
flow as swebench_batch.py -> the only variable is the agent harness.

Usage: python3 swebench_aider.py <task_id>... [--timeout SECS]
"""
import json, subprocess, sys, os, time, glob, shutil, re, shlex

CYAN='\033[0;36m'; GREEN='\033[0;32m'; RED='\033[0;31m'; YELLOW='\033[1;33m'; NC='\033[0m'
def log(m, c=''): print(f"{c}{m}{NC}", flush=True)

AGENT_TIMEOUT = 600   # reasoning model under aider is 4-5min/task even on success
TASK_IDS = []
i = 1
while i < len(sys.argv):
    a = sys.argv[i]
    if a == '--timeout' and i+1 < len(sys.argv):
        AGENT_TIMEOUT = int(sys.argv[i+1]); i += 2
    elif a.startswith('--'):
        i += 1
    else:
        TASK_IDS.append(a); i += 1
if not TASK_IDS:
    print("Usage: swebench_aider.py <task_id>... [--timeout S]"); sys.exit(1)

WORK_ROOT = os.environ.get('SWEBENCH_WORK_ROOT', os.path.expanduser('~/swebench-work'))
TASK_ROOT = os.environ.get('SWEBENCH_TASK_ROOT', os.path.expanduser('~/swebench-tasks'))
# All outputs (per-task JSON, aider logs, agent patches) live OUTSIDE work_dir
# so `git clean -fdq` inside the checkout can never delete them.
RES_ROOT  = os.environ.get('AIDER_RES_ROOT', os.path.expanduser('~/aider-work'))
os.makedirs(RES_ROOT, exist_ok=True)

MODEL = 'openai/deepseek-v4-pro'
API_BASE = 'https://api.deepseek.com/v1'

results = []

def save_result(r):
    results.append(r)
    json.dump(r, open(f"{RES_ROOT}/{r['task']}_result.json", 'w'), indent=2)

def sh(cmd, cwd=None, timeout=300, env=None):
    try:
        return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                              timeout=timeout, env=env)
    except subprocess.TimeoutExpired:
        return None

def wipe_aider_state(work_dir):
    for p in glob.glob(f"{work_dir}/.aider*"):
        if os.path.isdir(p):
            shutil.rmtree(p, ignore_errors=True)
        else:
            try: os.remove(p)
            except OSError: pass

def run_aider(work_dir, task_id, prompt_file, timeout=AGENT_TIMEOUT, test_cmd=None):
    # --no-gitignore: aider must NOT append `.aider*` to the repo's .gitignore
    # (that edit would land inside `git diff base_commit` and pollute the
    # agent patch — observed on psf__requests-5414).
    cmd = ['aider','--model',MODEL,'--openai-api-base',API_BASE,
           '--yes-always','--exit','--map-tokens','1000','--dark-mode',
           '--no-show-model-warnings','--no-gitignore']
    if test_cmd:
        cmd += ['--test-cmd', test_cmd, '--auto-test']
    cmd += ['--message-file', prompt_file]
    env = dict(os.environ)
    env['OPENAI_API_KEY'] = os.environ.get('DEEPSEEK_API_KEY','')
    # litellm/httpx rejects `socks://` ALL_PROXY; HTTPS_PROXY (http scheme) works.
    for k in ('ALL_PROXY','all_proxy'):
        env.pop(k, None)
    # Full aider log goes straight to RES_ROOT (outside work_dir).
    log_path = f"{RES_ROOT}/{task_id}.aider.log"
    t0 = time.time()
    try:
        with open(log_path,'w') as fout:
            r = subprocess.run(cmd, cwd=work_dir, stdout=fout, stderr=subprocess.STDOUT,
                               timeout=timeout, env=env)
        toks = []
        try:
            txt = open(log_path).read()
            toks = re.findall(r'Tokens:\s*([\d.]+k?)\s+sent,\s*([\d.]+k?)\s+received', txt)
        except OSError:
            pass
        return r, time.time()-t0, toks
    except subprocess.TimeoutExpired:
        return None, time.time()-t0, []

for task_id in TASK_IDS:
    task_file = f"{TASK_ROOT}/{task_id}.json"
    if not os.path.exists(task_file):
        log(f"⚠️ Missing {task_file}", RED); continue
    task = json.load(open(task_file))
    repo = task['repo']; base_commit = task['base_commit']
    _clean = lambda xs: [t for t in xs if t and not t.lstrip().startswith('[')]
    ftp = _clean(task['FAIL_TO_PASS']); ptp = _clean(task['PASS_TO_PASS'])[:8]
    test_patch = task['test_patch']

    work_dir = f"{WORK_ROOT}/{task_id}"
    py = f"{WORK_ROOT}/venvs/{task_id}/bin/python"
    if not os.path.exists(work_dir) or not os.path.exists(py):
        log(f"⚠️ {task_id}: missing work_dir/venv, skipping", RED); continue

    log(f"\n{'═'*72}", CYAN)
    log(f"  {task_id}  ({repo})  harness=aider-single-pass", CYAN)
    log(f"{'═'*72}", CYAN)

    sh(['git','reset','--hard','-q',base_commit], cwd=work_dir)
    sh(['git','clean','-fdq'], cwd=work_dir)
    wipe_aider_state(work_dir)

    # — test feedback loop (fair to both harnesses): apply test_patch so the
    # FAIL_TO_PASS tests exist while aider works; --auto-test runs them after
    # each edit and feeds failures back into the chat.
    tp_file = f"{WORK_ROOT}/_patches/{task_id}.patch"
    os.makedirs(f"{WORK_ROOT}/_patches", exist_ok=True)
    open(tp_file,'w').write(test_patch)
    r_tp = sh(['git','apply',tp_file], cwd=work_dir)
    if r_tp is None or r_tp.returncode != 0:
        sh(['git','apply','--3way',tp_file], cwd=work_dir)
    test_paths = re.findall(r'^diff --git a/\S+ b/(\S+)', test_patch, re.M)
    test_cmd = f"{shlex.quote(py)} -m pytest " + ' '.join(shlex.quote(t) for t in ftp) + ' -x --tb=short -q'

    prompt = (f"You are working on the {repo} repository (checked out in the current directory).\n\n"
              f"## Issue\n{task['problem_statement']}\n\n"
              f"Implement a minimal fix in the source code. Do NOT modify test files. "
              f"Keep the change minimal and match existing code style.\n\n"
              f"Failing tests are already in the repo; run them to verify your fix:\n"
              f"`{test_cmd}`")
    prompt_file = f"{work_dir}/_issue_prompt.md"
    open(prompt_file,'w').write(prompt)

    r, at, toks = run_aider(work_dir, task_id, prompt_file, test_cmd=test_cmd)
    if r is None:
        save_result({'task':task_id,'repo':repo,'harness':'aider-single-pass',
                     'model':'deepseek-v4-pro','resolved':False,'error':'timeout',
                     'agent_time_s':round(at,1),'agent_patch_lines':0,
                     'ftp_pass':'?','ptp_pass':'?'})
        log(f"  ✗ aider TIMEOUT {at:.0f}s", RED); continue
    log(f"  aider rc={r.returncode}, {at:.0f}s, tokens: {toks}", GREEN if r.returncode==0 else YELLOW)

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
    agent_patch = diff.stdout if diff else ''
    agent_patch_file = f"{RES_ROOT}/{task_id}.agent.patch"
    open(agent_patch_file,'w').write(agent_patch)

    # ── evaluate (identical to swebench_batch.py flow) ──
    sh(['git','reset','--hard','-q',base_commit], cwd=work_dir)
    sh(['git','clean','-fdq'], cwd=work_dir)
    tp_file = f"{WORK_ROOT}/_patches/{task_id}.patch"
    r0 = sh(['git','apply',tp_file], cwd=work_dir)
    if r0 is None or r0.returncode != 0:
        sh(['git','apply','--3way',tp_file], cwd=work_dir)
    check = sh(['git','apply','--check','--reverse',tp_file], cwd=work_dir)
    if check is None or check.returncode != 0:
        save_result({'task':task_id,'repo':repo,'harness':'aider-single-pass',
                     'model':'deepseek-v4-pro','resolved':False,'error':'test_patch_apply',
                     'agent_time_s':round(at,1),
                     'agent_patch_lines':len(agent_patch.splitlines()) if agent_patch else 0,
                     'ftp_pass':'?','ptp_pass':'?'})
        log(f"  ✗ test_patch failed to apply", RED); continue
    if not agent_patch:
        save_result({'task':task_id,'repo':repo,'harness':'aider-single-pass',
                     'model':'deepseek-v4-pro','resolved':False,'error':'empty_patch',
                     'agent_time_s':round(at,1),'agent_patch_lines':0,
                     'ftp_pass':'?','ptp_pass':'?'})
        log(f"  ✗ empty agent patch", RED); continue
    r0 = sh(['git','apply','--3way',agent_patch_file], cwd=work_dir)
    if r0 is None or r0.returncode != 0:
        save_result({'task':task_id,'repo':repo,'harness':'aider-single-pass',
                     'model':'deepseek-v4-pro','resolved':False,'error':'patch_conflict',
                     'agent_time_s':round(at,1),
                     'agent_patch_lines':len(agent_patch.splitlines()) if agent_patch else 0,
                     'ftp_pass':'?','ptp_pass':'?'})
        log(f"  ✗ agent patch conflicts", RED); continue

    ftp_pass = ftp_total = len(ftp)
    for t in ftp:
        r0 = sh([py,'-m','pytest',t,'-x','--tb=line','-q'], cwd=work_dir, timeout=90)
        if r0 is None or r0.returncode != 0:
            ftp_pass -= 1; log(f"    ❌ {t}", RED)
        else:
            log(f"    ✅ {t}", GREEN)
    ptp_pass = ptp_total = len(ptp)
    for t in ptp:
        r0 = sh([py,'-m','pytest',t,'-x','--tb=line','-q'], cwd=work_dir, timeout=90)
        if r0 is None or r0.returncode != 0:
            ptp_pass -= 1

    resolved = (ftp_pass == ftp_total) and (ptp_pass == ptp_total)
    result = {'task': task_id, 'repo': repo, 'resolved': bool(resolved),
              'harness':'aider-single-pass', 'model':'deepseek-v4-pro',
              'agent_time_s': round(at,1), 'tokens': toks,
              'agent_patch_lines': len(agent_patch.splitlines()) if agent_patch else 0,
              'ftp_pass': f'{ftp_pass}/{ftp_total}', 'ptp_pass': f'{ptp_pass}/{ptp_total}'}
    save_result(result)
    icon = '✅ RESOLVED' if resolved else '❌ UNRESOLVED'
    log(f"  → {icon} (ftp={ftp_pass}/{ftp_total}, ptp={ptp_pass}/{ptp_total}, {at:.0f}s)", GREEN if resolved else RED)

    sh(['git','reset','--hard','-q',base_commit], cwd=work_dir)
    sh(['git','clean','-fdq'], cwd=work_dir)
    wipe_aider_state(work_dir)

log(f"\n{'═'*72}", CYAN)
log(f"  SUMMARY aider-single-pass + deepseek-v4-pro", CYAN)
n = sum(1 for r in results if r['resolved']); t = len(results)
if t:
    log(f"  Resolved: {n}/{t} ({n/t*100:.0f}%)", GREEN)
json.dump(results, open(f"{RES_ROOT}/_aider_batch_results.json",'w'), indent=2)
for r in results:
    icon = '✅' if r['resolved'] else '❌'
    err = f" [error={r.get('error')}]" if r.get('error') else ''
    log(f"  {icon} {r['task']:30s} ftp={r.get('ftp_pass','?'):6s} ptp={r.get('ptp_pass','?'):6s} {r.get('agent_time_s',0):5.0f}s{err}")
