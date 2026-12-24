import { useState } from "react";
import type { GitAction, GitView } from "../types";
import { sanitizeBrowserText } from "../security";

type Pull = {
  number: number; title: string; author: string; head: string; base: string;
  sha: string; baseSha: string; draft: boolean; state: string;
};
type Github = {
  repo: string; items?: Pull[]; page: number; pr?: Pull; body?: string;
  files?: number; additions?: number; deletions?: number;
};
type Props = { subject?: string; view: GitView; run: (action: GitAction) => Promise<void> };

export function VmGitGithub({ view, run, subject = "" }: Props) {
  const [base, setBase] = useState("");
  const [title, setTitle] = useState(subject);
  const [draft, setDraft] = useState(true);
  const [description, setDescription] = useState("");
  const [body, setBody] = useState("");
  const [event, setEvent] = useState("COMMENT");
  const [method, setMethod] = useState("merge");
  const [plan, setPlan] = useState<"create" | "merge" | "review">();
  const data = view.extra?.github as Github | undefined;
  const pr = data?.pr;
  const app = view.extra?.githubApp;
  const branches = Object.keys(view.refs).filter(ref => ref.startsWith("refs/remotes/origin/"))
    .map(ref => ref.slice("refs/remotes/origin/".length)).filter(branch => branch !== view.branch);

  function request(op: string, args: Record<string, unknown> = {}) {
    setPlan(undefined);
    setBody("");
    void run({ kind: "advanced", version: view.version, op: "github_" + op, args: { ...args, remote: view.remote, branch: view.branch } });
  }

  if (!/^(https:\/\/github\.com\/|git@github\.com:)/.test(view.remote)) return null;
  return <details className="vm-branches">
    <summary>GitHub · 拉取请求</summary>
    <p>{view.remote} · {app ? "GitHub App · PR 只读" : "使用后端配置的 GitHub 身份"}</p>
    {plan && (plan === "create" || pr) ? <>
      <strong>{plan === "create" ? `${draft ? "创建草稿" : "创建 PR"} · ${view.branch} → ${base}` :
        `#${pr?.number} · ${pr?.head} → ${pr?.base} · ${plan === "merge" ? method : event}`}</strong>
      <p>{plan === "create" ? view.head : pr?.sha}</p>
      <code>{plan === "create" ? title + "\n" + description : plan === "review" ? body : "将直接更新 GitHub 目标分支"}</code>
      <footer>
        <button onClick={() => setPlan(undefined)}>取消</button>
        <button className="primary" onClick={() => request(plan, plan === "create" ?
          { confirm: true, sha: view.head, base, title, body: description, draft } :
          { confirm: true, number: pr?.number, sha: pr?.sha, baseSha: pr?.baseSha, base: pr?.base,
            ...(plan === "merge" ? {method} : {body, event}) })}>
          {plan === "create" ? "确认创建" : plan === "merge" ? "确认合并 PR" : "确认发送审查"}
        </button>
      </footer>
    </> : <>
      <div className="vm-branch-row">
        <button onClick={() => request("list")}>获取开放 PR</button>
        {data?.items && <>
          <span>第 {data.page} 页</span>
          <button disabled={data.page <= 1} onClick={() => request("list", { page: data.page - 1 })}>上一页</button>
          <button disabled={data.items.length < 20} onClick={() => request("list", { page: data.page + 1 })}>下一页</button>
        </>}
      </div>
      {data?.items?.length === 0 && <p>本页暂无 PR</p>}
      {data?.items?.map(item => <div className="vm-branch-row" key={item.number}>
        <span>#{item.number} {item.draft && "草稿 · "}{sanitizeBrowserText(item.title)} · {item.author}</span>
        <button onClick={() => request("detail", { number: item.number })}>查看</button>
      </div>)}
      {pr && <>
        <p><a href={`https://github.com/${data.repo}/pull/${pr.number}/files`} target="_blank" rel="noopener noreferrer">
          #{pr.number} {sanitizeBrowserText(pr.title)} · 查看改动 ↗</a> · {pr.author} · {pr.draft ? "草稿" : pr.state}</p>
        <p>{pr.head} · {pr.sha.slice(0, 10)} → {pr.base} · {pr.baseSha.slice(0, 10)}</p>
        {data.files != null && <p>{data.files} 个文件　+{data.additions} −{data.deletions}</p>}
        <code>{sanitizeBrowserText(data.body ?? "")}</code>
        {!app && pr.state === "open" && <>
          <label>审查意见<textarea maxLength={12000} value={body} onChange={e => setBody(e.target.value)} /></label>
          <div className="vm-branch-row">
            <select aria-label="审查结论" value={event} onChange={e => setEvent(e.target.value)}>
              <option value="COMMENT">评论</option><option value="APPROVE">批准</option><option value="REQUEST_CHANGES">要求修改</option>
            </select>
            <button disabled={event !== "APPROVE" && !body.trim()} onClick={() => setPlan("review")}>提交审查</button>
          </div>
          {!pr.draft && <div className="vm-branch-row">
            <select aria-label="合并方式" value={method} onChange={e => setMethod(e.target.value)}>
              <option value="merge">合并提交</option><option value="squash">压缩合并</option><option value="rebase">变基合并</option>
            </select>
            <button onClick={() => setPlan("merge")}>合并 PR</button>
          </div>}
        </>}
      </>}
      {!app && <details>
        <summary>从当前分支创建 PR</summary>
        <p>请先推送 {view.branch} 并获取远端分支。仅包含 GitHub 上的提交。</p>
        <div className="vm-branch-row">
          <select aria-label="PR 目标分支" value={base} onChange={e => setBase(e.target.value)}>
            <option value="">选择目标分支</option>
            {branches.map(branch => <option key={branch}>{branch}</option>)}
          </select>
          <button aria-pressed={draft} onClick={() => setDraft(!draft)}>{draft ? "草稿" : "正式 PR"}</button>
        </div>
        <label>PR 标题<input maxLength={256} value={title} onChange={e => setTitle(e.target.value)} /></label>
        <label>说明<textarea maxLength={12000} value={description} onChange={e => setDescription(e.target.value)} /></label>
        <button disabled={!view.branch || !view.head || !branches.includes(base) || !title.trim()}
          onClick={() => setPlan("create")}>创建 PR</button>
      </details>}
    </>}
  </details>;
}
