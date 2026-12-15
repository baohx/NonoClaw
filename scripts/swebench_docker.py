#!/usr/bin/env python3
"""
SWE-bench Docker runner for NonoClaw on heavy repos (django/sympy).

Runs NonoClaw inside the official instance image via `nonoclaw --docker`,
then evaluates the agent patch with the official SWE-bench harness
(eval_script + log parser) through `swebench.harness.run_evaluation.run_instance`.

Usage:
  ~/swebench-data/.venv/bin/python scripts/swebench_docker.py <task_id> [task_id2 ...]
"""
import json, os, re, shutil, subprocess, sys, time

CYAN='\033[0;36m'; GREEN='\033[0;32m'; RED='\033[0;31m'; YELLOW='\033[1;33m'; NC='\033[0m'
def log(m, c=''): print(f"{c}{m}{NC}", flush=True)

MODEL = 'deepseek-v4-pro'
MAX_TURNS = 20
AGENT_TIMEOUT = 300
EVAL_TIMEOUT = 900

WORK_ROOT = os.path.expanduser(os.environ.get('DOCKER_WORK_ROOT', '~/swebench-data/docker-work'))
DATA_FILE = os.path.expanduser('~/swebench-data/verified_full.parquet')
PATCH_ROOT = os.path.join(WORK_ROOT, '_patches')
RESULT_ROOT = os.path.join(WORK_ROOT, '_results')
REPORT_ROOT = os.path.join(WORK_ROOT, '_reports')
TESTBED_PATH = ('/opt/miniconda3/envs/testbed/bin:/opt/miniconda3/condabin:'
                '/opt/miniconda3/bin:/usr/local/sbin:/usr/local/bin:'
                '/usr/sbin:/usr/bin:/sbin:/bin')


def sh(cmd, cwd=None, timeout=120, input=None):
    try:
        return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                              timeout=timeout, input=input)
    except subprocess.TimeoutExpired:
        return None


def docker_exec(container, cmd, timeout=120):
    return sh(['docker', 'exec', '-w', '/testbed', container, 'bash', '-c', cmd], timeout=timeout)


def load_tasks(ids):
    import pyarrow.parquet as pq
    rows = {r['instance_id']: r for r in pq.read_table(DATA_FILE).to_pylist()}
    out = []
    for i in ids:
        if i not in rows:
            raise SystemExit(f"unknown instance_id: {i}")
        out.append(rows[i])
    return out


def extract_test_cmd(eval_script):
    m = re.search(r": '>>>>> Start Test Output'\n(.*?)\n: '>>>>> End Test Output'", eval_script, re.S)
    if not m:
        return None
    lines = [l for l in m.group(1).splitlines() if l.strip() and not l.strip().startswith('SWEBENCH_TEST_EXIT_CODE')]
    return '\n'.join(lines)


def run_task(row):
    import docker
    from swebench.harness.utils import make_test_spec
    from swebench.harness.run_evaluation import run_instance

    task_id = row['instance_id']
    base_commit = row['base_commit']
    image = row['image']
    test_patch = row['test_patch']
    test_cmd = extract_test_cmd(row['eval_script'])
    test_paths = re.findall(r'^diff --git a/\S+ b/(\S+)', test_patch, re.M)
    container = f"sbd-{task_id.lower().replace('_','-').replace('__','-')}"

    log(f"\n{'═'*72}", CYAN)
    log(f"  {task_id}  image={image}", CYAN)
    log(f"  test_cmd: {test_cmd}", CYAN)
    log(f"{'═'*72}", CYAN)

    res = {'task': task_id, 'resolved': False, 'model': MODEL, 'image': image,
           'test_cmd': test_cmd, 'patch_lines': 0}

    # clean any stale container
    sh(['docker', 'rm', '-f', container])
    r = sh(['docker', 'run', '-d', '--name', container, '--entrypoint', '',
            '-e', f'PATH={TESTBED_PATH}', image, 'sleep', 'infinity'], timeout=120)
    if r is None or r.returncode != 0:
        res['error'] = 'docker_run'
        res['detail'] = (r.stderr if r else 'timeout')[-500:]
        return res

    scratch = os.path.join(WORK_ROOT, '_scratch', task_id)
    os.makedirs(scratch, exist_ok=True)
    try:
        # git safe.directory + verify clean base
        docker_exec(container, 'git config --global --add safe.directory /testbed')
        p = docker_exec(container, f'git -C /testbed rev-parse HEAD && git -C /testbed status --short')
        log(f"  container HEAD: {p.stdout.strip().splitlines()[0] if p and p.stdout else '?'}", YELLOW)

        # apply test_patch so the agent sees the failing tests (same fairness as batch runner)
        tp_file = os.path.join(PATCH_ROOT, f'{task_id}.patch')
        os.makedirs(PATCH_ROOT, exist_ok=True)
        open(tp_file, 'w').write(test_patch)
        sh(['docker', 'cp', tp_file, f'{container}:/tmp/test.patch'])
        a = docker_exec(container, 'git -C /testbed apply --verbose /tmp/test.patch')
        if a is None or a.returncode != 0:
            a = docker_exec(container, 'git -C /testbed apply --3way /tmp/test.patch')
        res['test_patch_applied'] = bool(a and a.returncode == 0)
        if not res['test_patch_applied']:
            log(f"  ✗ test_patch apply failed: {a.stderr[-300:] if a else ''}", RED)
        r = docker_exec(container, 'git -C /testbed status --short | head -5')
        log(f"  after test_patch: {r.stdout.strip() if r else '?'}")

        # baseline check (optional info)
        if test_cmd and res['test_patch_applied']:
            b = docker_exec(container, test_cmd, timeout=180)
            res['baseline_rc'] = b.returncode if b else 'timeout'
            log(f"  baseline test rc={res['baseline_rc']}", YELLOW)

        # ── Run agent inside container ──
        log(f"[agent] nonoclaw --docker {container} ({MODEL})...", YELLOW)
        prompt = f"""You are working on the {row['repo']} repository (checked out at /testbed).

## Issue
{row['problem_statement']}

## Instructions
1. Read the relevant source files to understand the codebase
2. Identify the root cause of the issue
3. Implement a minimal fix in the source code (do NOT modify test files)
4. Keep the fix minimal and follow existing code conventions
5. You can verify your fix by running the tests (they are currently failing, run from /testbed):
   `{test_cmd}`""" if test_cmd else f"""You are working on the {row['repo']} repository (checked out at /testbed).

## Issue
{row['problem_statement']}

## Instructions
1. Read the relevant source files to understand the codebase
2. Identify the root cause of the issue
3. Implement a minimal fix in the source code (do NOT modify test files)
4. Keep the fix minimal and follow existing code conventions"""

        cmd = ['nonoclaw', '-p', '--permission-mode', 'bypassPermissions',
               '--max-turns', str(MAX_TURNS), '--output-format', 'json',
               '--model', MODEL, '--docker', container, '--docker-workdir', '/testbed',
               prompt]
        t0 = time.time()
        env = dict(os.environ)
        stdout = ''
        try:
            ap = subprocess.run(cmd, cwd=scratch, capture_output=True, text=True,
                                timeout=AGENT_TIMEOUT, env=env)
            stdout = ap.stdout or ''
        except subprocess.TimeoutExpired:
            pass
        res['agent_time_s'] = round(time.time() - t0, 1)
        # Record run outcome so provider failures / max turns are never disguised as empty patches.
        for line in stdout.splitlines():
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            if ev.get('type') == 'run_event' and ev.get('envelope', {}).get('event', {}).get('kind') == 'run_finished':
                fin = ev['envelope']['event']
                res['agent_status'] = fin.get('status')
                res['agent_reason'] = fin.get('reason')
                res['agent_turns'] = fin.get('turns')
        log(f"  agent done {res['agent_time_s']}s status={res.get('agent_status','?')}", GREEN)

        # restore test files so test edits aren't part of evaluated patch
        # (checkout from HEAD, not base_commit: HEAD == base content, but keeps
        # wrapper-commit file modes so the diff stays clean)
        for tp in test_paths:
            base_has = docker_exec(container, f'git -C /testbed cat-file -e HEAD:{tp}')
            if base_has and base_has.returncode == 0:
                docker_exec(container, f'git -C /testbed checkout HEAD -- {tp}')
            else:
                docker_exec(container, f'rm -f /testbed/{tp}')

        # Diff against HEAD (the wrapper commit), not base_commit: some official
        # images have mode-only changes (100644->100755) between base_commit and
        # the SWE-bench wrapper commit, which `core.fileMode=false` does not hide.
        diff = docker_exec(container, 'git -C /testbed -c core.fileMode=false diff HEAD')
        agent_patch = diff.stdout if diff and diff.stdout else ''
        res['patch_lines'] = len(agent_patch.splitlines())
        log(f"  patch: {res['patch_lines']} lines", GREEN if agent_patch else RED)
        patch_file = os.path.join(PATCH_ROOT, f'{task_id}.agent.patch')
        open(patch_file, 'w').write(agent_patch)
    finally:
        sh(['docker', 'rm', '-f', container], timeout=60)

    # ── Official evaluation on a fresh container from the image ──
    log(f"[eval] official swebench run_instance...", YELLOW)
    spec = make_test_spec(row)
    pred = {'instance_id': task_id, 'model_name_or_path': 'nonoclaw_docker',
            'model_patch': agent_patch}
    client = docker.from_env(timeout=EVAL_TIMEOUT, max_pool_size=128)
    log_dir = os.path.join(WORK_ROOT, 'logs', 'run_evaluation', 'nc-docker', 'nonoclaw_docker', task_id)
    shutil.rmtree(log_dir, ignore_errors=True)
    t0 = time.time()
    try:
        out = run_instance(test_spec=spec, pred=pred, client=client,
                           run_id='nc-docker', timeout=EVAL_TIMEOUT, rewrite_reports=False)
    except Exception as e:
        res['error'] = 'eval_exception'
        res['detail'] = str(e)[-500:]
        out = None
    res['eval_time_s'] = round(time.time() - t0, 1)
    if out:
        iid, report = out
        rep = report.get(iid, report)
        res['resolved'] = bool(rep.get('resolved'))
        res['patch_successfully_applied'] = bool(rep.get('patch_successfully_applied'))
        res['infra_failure'] = bool(rep.get('infra_failure'))
        res['tests_status'] = rep.get('tests_status')
        os.makedirs(REPORT_ROOT, exist_ok=True)
        json.dump(report, open(os.path.join(REPORT_ROOT, f'{task_id}.json'), 'w'), indent=2)
    else:
        if 'error' not in res:
            res['error'] = 'eval_failed'
    return res


def main():
    ids = [a for a in sys.argv[1:] if not a.startswith('--')]
    if not ids:
        raise SystemExit(__doc__)
    os.makedirs(RESULT_ROOT, exist_ok=True)
    os.makedirs(WORK_ROOT, exist_ok=True)
    os.chdir(WORK_ROOT)  # swebench logs/run_evaluation is relative to cwd
    tasks = load_tasks(ids)
    results = []
    for row in tasks:
        r = run_task(row)
        results.append(r)
        json.dump(r, open(os.path.join(RESULT_ROOT, f"{r['task']}.json"), 'w'), indent=2)
        log(f"==> {r['task']}: resolved={r['resolved']} "
            f"patch_lines={r['patch_lines']} agent={r.get('agent_time_s','?')}s "
            f"eval={r.get('eval_time_s','?')}s err={r.get('error','')}", 
            GREEN if r['resolved'] else RED)
    # merge with previous results so re-running a subset doesn't drop older tasks
    merged = {}
    prev_path = os.path.join(RESULT_ROOT, '_docker_results.json')
    if os.path.exists(prev_path):
        try:
            for r in json.load(open(prev_path)):
                merged[r['task']] = r
        except (ValueError, TypeError, KeyError):
            pass
    for r in results:
        merged[r['task']] = r
    json.dump(list(merged.values()), open(prev_path, 'w'), indent=2)
    log(f"\nSaved to {prev_path}", CYAN)


if __name__ == '__main__':
    main()
