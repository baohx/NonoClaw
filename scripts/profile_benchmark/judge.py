"""Offline grading in a fresh filesystem with networking disabled."""
import argparse
import csv
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from run import ROOT, TASKS, sandbox

CHECKS = {
    "format": """import {formatToolInput as f} from './frontend/src/format.ts';
for (const v of ['🐾'.repeat(4000),'汉'.repeat(3999)+'🌈!','a'.repeat(4001),'🐾'.repeat(4001)]) {
  const chars = Array.from(v);
  const expected = chars.slice(0,4000).join('') + (chars.length>4000 ? '…' : '');
  if(f({v})!=='v: '+expected || f(v)!==v) throw Error('unicode');
}""",
    "audit": """from scripts.cache_audit import parse_session
import json
a = {'kind':'run_outcome'}
b = {'kind':'other'}
open('f','w').write('bad!\\n'+'\\n'.join(map(json.dumps,[{},None,False,b,1,'hi',[],a,True,b,a])))
assert list(parse_session('f')) == [(a,[{},b]),(a,[b])]
""",
    "patch": """from scripts.swebench_patch import collect_patch
from pathlib import Path
import subprocess
def git(*args):
    return subprocess.check_output(['git',*args])
def add(name,text='a'):
    p=Path(name)
    p.parent.mkdir(parents=True,exist_ok=True)
    p.write_text(text)
git('init','-q')
tracked=['node_modules/lib/a','dir/.venv/bar']
for f in tracked:
    add(f)
git('add','.')
git('-c','user.name=t','-c','user.email=t@t.com','commit','-qm','base')
for f in tracked:
    add(f,'changed')
bad=['node_modules/x','a/node_modules/lib/z','b/.venv/t','.venv/bin/b']
good=['source.js','a/node_modules2/x','.venv_example/y']
for f in bad+good:
    add(f)
before=git('ls-files','--stage')
patch=collect_patch('.', 'HEAD','')
assert before==git('ls-files','--stage')
assert all('b/'+f in patch for f in tracked+good)
assert all('b/'+f not in patch for f in bad)
""",
    "search": """import {TrajectorySearchIndex} from './frontend/src/ledger/search.ts';
const s = new TrajectorySearchIndex(), a = {recordId:'a',text:'red blue'}, b = {...a,requestOnly:true};
if(s.addCells([b])!==0 || s.addCells([a])!==1 || !s.search('Blue red').has('a')
  || s.addCells([b])!==1 || s.size || s.search('red').size || s.addCells([b])
  || s.addCells([a])!==1 || s.size!==1 || !s.search('red').has('a')) throw Error('search');
""",
    "label": """import {formatTokenCount as f} from './frontend/src/ledger/types.ts';
for(const [n,v] of [[999499,'999k'],[999500,'1.0M'],[-999500,'-1.0M'],[999999,'1.0M'],
                    [1200000,'1.2M'],[null,'—'],[1200,'1.2k'],[17,'17']]) {
  if(f(n)!==v) throw Error(n);
}
""",
    "portable": """import runpy,copy
f=runpy.run_path('scripts/prepare-portable-settings.py')['portable_settings']
s={'tRaCeLogPath':'a','other':[{'DEBUGLOGPATH':'b','x':[{'traceLogPath':'c','value':4}]}],
   'models':[{'apiKey':'$K'}],'env':{'K':'demo'}}
b=copy.deepcopy(s)
for keep in [True,False]:
    o=f(s,keep)
    assert s==b and 'tRaCeLogPath' not in o and o['other']==[{'x':[{'value':4}]}]
    assert o['models'][0]['apiKey']==('demo' if keep else '')
""",
}


def verify(task, candidate=None):
    target, companion = task["target"], task["companion"]
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp) / "work"
        home = Path(tmp) / "home"
        home.mkdir()
        for name in [target, companion, "frontend/src/ts-extension-loader.mjs"]:
            (work / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / name, work / name)
        if candidate:
            for name in (target, companion):
                src = candidate / name
                if not src.resolve().is_relative_to(candidate.resolve()) or not src.is_file():
                    return "scope"
            if (candidate / companion).read_bytes() != (ROOT / companion).read_bytes():
                return "scope"
            if (candidate / target).read_bytes() == (ROOT / target).read_bytes():
                return "unchanged"
            shutil.copy(candidate / target, work / target)
        ts = target.endswith(".ts")
        check = "judge.mjs" if ts else "judge.py"
        (work / check).write_text(CHECKS[task["name"]])
        command = sandbox(work, home) + ["--unshare-net", "--ro-bind", shutil.which("node"), "/node"]
        runner = ["/node", "--loader", "./frontend/src/ts-extension-loader.mjs"] if ts else ["python3"]
        tests = [companion, check] if task["name"] in ("audit", "format", "patch") else [check]
        for test in tests:
            result = subprocess.run(command + runner + [test], capture_output=True, timeout=15)
            if result.returncode:
                return "fail" if test == check else "regression"
        return "pass"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    tasks = {task["name"]: task for task in TASKS}
    for task in TASKS:
        if verify(task) != "fail":
            raise RuntimeError(f"Baseline changed: {task['name']}")
    writer = None
    for path in sorted(args.output.glob("*/metrics.json"), key=lambda p: p.stat().st_mtime):
        row = json.loads(path.read_text())
        row["judge"] = verify(tasks[row["task"]], path.parent / "work")
        row["discovery"] = row["tools"].count("ToolSearch")
        row["tools"] = " ".join(row["tools"])
        row["models"] = " ".join(row["models"])
        usage = row.pop("usage") or {}
        counters = ("cache_creation_input_tokens", "cache_read_input_tokens", "input_tokens", "output_tokens")
        row.update({key: usage.get(key) for key in counters})
        row["total"] = sum(usage[key] for key in counters) if usage else None
        if writer is None:
            writer = csv.DictWriter(sys.stdout, fieldnames=row.keys(), lineterminator="\n")
            writer.writeheader()
        writer.writerow(row)


if __name__ == "__main__":
    main()
