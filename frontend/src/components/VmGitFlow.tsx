import { useState } from "react";
import type { GitAction, GitView } from "../types";

type Props = { view: GitView; native: boolean; run: (action: GitAction) => Promise<void> };
type Flow = {
  mode: "merge" | "rebase"; phase: "conflict" | "continue" | "ready" | "interrupted";
  ref: string; base: string; result?: string; path?: string; count?: number;
  texts?: Record<string, string>;
};
type Receipt = {id: string; started: number; op: string; status: string; before_sha: string; after_sha?: string};

export function VmGitFlow({view, native, run}: Props) {
  const flow = view.extra?.flow as Flow | undefined;
  const stashes = view.extra?.stashes as string[] ?? [];
  const [text, edit] = useState(flow?.texts?.["2"] ?? "");
  const [drop, confirm] = useState("");
  const send = (op: string, args: Record<string, unknown> = {}) =>
    run({kind:"advanced", version:view.version, op, args});
  if (!flow) return <details>
    <summary>储藏 · {stashes.length}</summary>
    <p>包含未跟踪文件，忽略文件保留。恢复时需回到原提交，工作区须干净。</p>
    <button disabled={!view.files.length || !view.head} onClick={() => send("stash_save")}>储藏当前改动</button>
    {stashes.map((sha,i) => <div className="vm-git-file" key={sha+i}>
      <bdi>stash@{"{" + i + "}"} · {sha.slice(0,12)}</bdi>
      <button disabled={!!view.files.length} onClick={() => send("stash_apply", {sha})}>恢复并保留</button>
      {drop === sha ? <>
        <button onClick={() => confirm("")}>取消</button>
        <button onClick={() => send("stash_drop", {sha})}>确认移出</button>
      </> : <button onClick={() => confirm(sha)}>移出</button>}
    </div>)}
  </details>;
  const rebase = flow.mode === "rebase";
  const resolve = (choice:string) => send("flow_resolve", {path:flow.path,choice,text:choice==="manual"?text:""});
  return <section>
    <strong>{rebase ? "变基" : "合并"}预演 · {flow.ref}</strong>
    <p>独立工作树 · 应用前不会改动项目。{rebase && "变基会改写当前分支提交历史，请勿用于已共享的提交。"}</p>
    {flow.phase === "conflict" && <>
      <strong>剩余 {flow.count} 个冲突 · {flow.path}</strong>
      {flow.texts ? <>
        <details><summary>共同祖先</summary><pre>{flow.texts[1] ?? "文件不存在"}</pre></details>
        <div className="vm-conflict">{["2","3"].map((id,i) => {
          const side = rebase ? ["目标分支","重放提交"][i] : ["当前分支","合入分支"][i];
          return <section key={id}>
            <button onClick={() => resolve(id)}>采用{side}{flow.texts?.[id] == null && "（删除）"}</button>
            <pre>{flow.texts?.[id] ?? "文件不存在"}</pre>
          </section>;
        })}</div>
        <textarea aria-label="合并结果" rows={9} value={text} onChange={e => edit(e.target.value)} />
        <button onClick={() => resolve("manual")}>保存手动结果</button>
      </> : <p>该冲突涉及特殊文件、二进制或超过 30 KB 的文本，请取消预演并在 VM 处理。</p>}
    </>}
    {flow.phase === "ready" && <p>{flow.base.slice(0,12)} → {flow.result?.slice(0,12)} · {!native && "将同步到宿主机，"}保留原提交备份。</p>}
    {flow.phase === "interrupted" && <p>预演中断，请取消后重试。</p>}
    <footer>
      <button onClick={() => send("flow_abort")}>取消预演</button>
      {flow.phase === "continue" && <button onClick={() => send("flow_continue")}>继续预演</button>}
      {flow.phase === "ready" && <button className="primary" onClick={() => send("flow_apply")}>{native ? "应用到 VM" : "应用并同步"}</button>}
    </footer>
  </section>;
}

export function GitHistory({view}: {view: GitView}) {
  const rows = view.extra?.history as Receipt[] ?? [];
  return <details><summary>操作记录 · 最近 {rows.length} 条</summary>
    <p>未确认的操作请先核对仓库与远端，避免重复提交。</p>
    {rows.map(r => <div className="vm-git-file" key={r.id} title={r.id}>
      <span>{new Date(r.started*1000).toLocaleString()}</span>
      <bdi>{r.op} · {r.status==="ok" ? "成功" : "未确认"}</bdi>
      <code>{r.before_sha.slice(0,8)} → {r.after_sha?.slice(0,8)}</code>
    </div>)}
  </details>;
}
