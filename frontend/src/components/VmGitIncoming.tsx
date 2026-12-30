import { applicable, type Source, type IncomingPreview } from "../incoming";
import { sanitizeBrowserText } from "../security";

const titles: Record<Source, string> = {
  remote: "更新当前分支", changes: "导入宿主机未提交修改", commits: "导入宿主机提交", rollback: "回滚上次操作",
};

export type IncomingPlan = { kind: "incoming"; source: Source; preview: IncomingPreview };

export function IncomingReview({ plan, apply, cancel, merge }: {
  plan: IncomingPlan; apply: () => void; cancel: () => void; merge?: () => void;
}) {
  const p = plan.preview;
  const canApply = applicable(p, plan.source);
  return <>
    <strong>{titles[plan.source]} · 预览</strong>
    <p>{sanitizeBrowserText(p.summary)}</p>
    {p.diverged && <section role="alert" className="vm-git-error">
      <strong>本地分支和远端都包含新提交</strong>
      <p>远端领先 {p.remoteAhead ?? "?"} 个提交，本地领先 {p.localAhead ?? "?"} 个提交。请先合并远端更新，再继续同步。</p>
    </section>}
    {p.conflicts.length > 0 && <section role="alert" className="vm-git-error">
      {p.diverged ? "当前分支有本地独有提交，不能直接快进。请合并远端更新，保留双方提交。" : canApply ? "以下冲突文件会跳过，保留 VM 中的内容。" : "操作已暂停，请先处理以下冲突。"}
      <pre>{p.conflicts.map(sanitizeBrowserText).join("\n")}</pre>
    </section>}
    {p.commits.length > 0 && <details open><summary>提交 · {p.commits.length}</summary>
      <section><pre>{p.commits.map(sanitizeBrowserText).join("\n")}</pre></section></details>}
    {p.files.length > 0 && <details open><summary>文件 · {p.files.length}</summary>
      <section><pre>{p.files.map(sanitizeBrowserText).join("\n")}</pre></section></details>}
    {p.diff && <section><strong>代码差异</strong><pre>{sanitizeBrowserText(p.diff)}</pre></section>}
    <footer>
      <button onClick={cancel}>返回</button>
      {p.diverged && merge && <button className="primary" onClick={merge}>合并远端更新</button>}
      {canApply && <button className="primary" onClick={apply}>
        {p.conflicts.length ? "仅导入无冲突文件" : `确认${titles[plan.source]}`}
      </button>}
    </footer>
  </>;
}

export function IncomingActions({ hostImport, remote, behind, remoteName, remoteUrl, preview }: {
  hostImport: boolean; remote: boolean; behind?: number; remoteName?: string; remoteUrl?: string;
  preview: (source: Source, quick?: boolean) => void;
}) {
  return <details className="vm-incoming" open>
    <summary>更新与导入{behind ? ` · 远端有 ${behind} 个新提交` : ""}</summary>
    {remote && <div>
      <button className="primary" onClick={() => preview("remote", true)}>
        一键更新到最新版本{remoteName ? ` · ${remoteName}` : ""}
      </button>
      <button onClick={() => preview("remote")}>预览远端变更</button>
      {remoteUrl && <small className="vm-git-action-target">更新目标 · {remoteName ?? "origin"} · <code>{remoteUrl}</code></small>}
    </div>}
    <div>
      {hostImport && <><button onClick={() => preview("commits")}>导入宿主机提交</button>
      <button onClick={() => preview("changes")}>导入未提交修改</button></>}
      <button onClick={() => preview("rollback")}>回滚上次操作</button>
    </div>
    <p>更新只快进当前分支。导入和回滚需先预览，不会覆盖冲突文件。{hostImport && "宿主机有未推送的提交时，请先导入提交。"}</p>
  </details>;
}
