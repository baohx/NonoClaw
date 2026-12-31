import { useState } from "react";
import type { GitAction, GitPullRequest, GitView } from "../types";
import { sanitizeBrowserText } from "../security";

type Props = { subject?: string; view: GitView; run: (action: GitAction) => Promise<void> };

export function VmGitGitlab({ view, run, subject = "" }: Props) {
  const [base, setBase] = useState("");
  const [title, setTitle] = useState(subject);
  const [description, setDescription] = useState("");
  const [method, setMethod] = useState<"create" | "merge">("create");
  const data = view.extra?.gitlab;
  const mr = data?.mr as GitPullRequest | undefined;
  const gitlab = view.remotes?.find(item => item.name === "origin" && item.provider === "gitlab")
    ?? view.remotes?.find(item => item.provider === "gitlab");
  const branches = Object.keys(view.refs).filter(ref => ref.startsWith("refs/remotes/"))
    .map(ref => ref.replace(/^refs\/remotes\/[^/]+\//, "")).filter(branch => branch !== view.branch);
  const request = (op: "list" | "detail" | "create" | "merge", args: Record<string, unknown> = {}) => {
    setMethod(op === "create" ? "create" : op === "merge" ? "merge" : method);
    void run({ kind: "advanced", version: view.version, op: "gitlab_" + op,
      args: { ...args, remote: gitlab?.url ?? view.remote, remoteName: gitlab?.name ?? "origin", branch: view.branch } });
  };
  if (!gitlab) return null;
  return <details className="vm-branches">
    <summary>GitLab · 合并请求</summary>
    <p>{gitlab.url} · {gitlab.auth === "vm_token" ? "VM Token" : "VM credential helper"}</p>
    {method === "create" && !mr ? <>
      <div className="vm-branch-row">
        <button onClick={() => request("list")}>获取开放 MR</button>
        {data?.items && <span>第 {data.page} 页</span>}
      </div>
      {data?.items?.map(item => <div className="vm-branch-row" key={item.number}>
        <span>!{item.number} {item.draft && "草稿 · "}{sanitizeBrowserText(item.title)} · {item.author}</span>
        <button onClick={() => request("detail", { number: item.number })}>查看</button>
      </div>)}
      <details><summary>从当前分支创建 MR</summary>
        <div className="vm-branch-row"><select aria-label="MR 目标分支" value={base} onChange={e => setBase(e.target.value)}>
          <option value="">选择目标分支</option>{branches.map(branch => <option key={branch}>{branch}</option>)}
        </select></div>
        <label>MR 标题<input maxLength={256} value={title} onChange={e => setTitle(e.target.value)} /></label>
        <label>说明<textarea maxLength={12000} value={description} onChange={e => setDescription(e.target.value)} /></label>
        <button disabled={!base || !title.trim()} onClick={() => request("create", { confirm: true, sha: view.head, base, title, body: description })}>创建 MR</button>
      </details>
    </> : mr ? <>
      <p>!{mr.number} {sanitizeBrowserText(mr.title)} · {mr.head} → {mr.base}</p>
      <code>{sanitizeBrowserText(data?.body ?? "")}</code>
      {mr.state === "opened" && <button onClick={() => request("merge", { confirm: true, number: mr.number, sha: mr.sha })}>合并 MR</button>}
      <button onClick={() => { setMethod("create"); }}>返回列表</button>
    </> : null}
  </details>;
}
