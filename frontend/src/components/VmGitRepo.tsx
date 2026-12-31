import { useState } from "react";
import type { GitAction, GitView } from "../types";

interface Repo {
  selected: string;
  trees: { path: string; branch: string; head: string; main: boolean; managed: boolean }[];
  modules: { path: string; sha: string; head: string }[];
}

export function VmGitRepo({ view, native, run }: { view: GitView; native: boolean; run: (action: GitAction) => Promise<void> }) {
  const repo = view.extra?.repo as Repo | undefined;
  const [ref, setRef] = useState("");
  const [branch, setBranch] = useState("");
  const [remove, setRemove] = useState("");
  const tree = repo?.trees.find(t => t.path === repo.selected);
  const branches = Object.keys(view.refs).filter(r => r.startsWith("refs/heads/") &&
    !repo?.trees.some(t => t.branch === r.slice(11)));
  function send(op: string, args: Record<string, unknown> = {}) {
    setRemove("");
    setRef("");
    setBranch("");
    void run({ kind: "advanced", op, version: view.version, args });
  }
  return <details>
    <summary>工作树与子模块</summary>
    <p>{!native && "仅主工作树同步到宿主机。"}可在独立工作树中检出子模块，并在 VM 终端进入对应路径开发。</p>
    <button onClick={() => send("repo_list")}>读取工作树</button>
    {repo && <>
      <div className="vm-git-file">
        <input aria-label="独立工作树新分支" placeholder="从当前提交新建分支" value={branch} onChange={e => setBranch(e.target.value)} />
        <button disabled={!branch.trim() || !view.head} onClick={() => send("repo_create", { branch: branch.trim() })}>新建分支和工作树</button>
      </div>
      {branches.length > 0 && <div className="vm-git-file">
        <select aria-label="空闲分支" value={ref} onChange={e => setRef(e.target.value)}>
          <option value="">选择空闲分支</option>
          {branches.map(r => <option key={r} value={r}>{r.slice(11)}</option>)}
        </select>
        <button disabled={!branches.includes(ref)} onClick={() => send("repo_create", { ref })}>创建独立工作树</button>
      </div>}
      {repo.trees.map(t => <div className="vm-git-file" key={t.path}>
        <bdi>{t.branch || "游离"} · {t.head.slice(0, 8)}<br /><code>{t.path}</code></bdi>
        <button aria-pressed={t.path === repo.selected} disabled={!t.managed && !t.main}
          onClick={() => send("repo_list", { path: t.path })}>{t.main ? "主工作树" : t.managed ? "查看" : "未托管"}</button>
      </div>)}
      {tree?.managed && tree.branch && (remove === tree.path
        ? <div>
          <button onClick={() => send("repo_remove", { path: tree.path, head: tree.head })}>确认移除工作树，保留分支</button>
          <button onClick={() => setRemove("")}>取消</button>
        </div>
        : <button onClick={() => setRemove(tree.path)}>移除工作树</button>)}
      <p>所选工作树的子模块 · {repo.modules.length}</p>
      {repo.modules.map(m => <div className="vm-git-file" key={m.path}>
        <bdi>{m.path} · {m.head.slice(0, 8) || "未初始化"} → {m.sha.slice(0, 8)}</bdi>
        {tree?.managed && m.head !== m.sha &&
          <button onClick={() => send("repo_update", { path: tree.path, head: tree.head, module: m })}>
            {m.head ? "更新到指定提交" : "初始化子模块"}
          </button>}
      </div>)}
    </>}
  </details>;
}
