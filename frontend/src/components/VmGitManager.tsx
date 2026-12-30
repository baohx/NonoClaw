import { createPortal } from "react-dom";
import { incoming, readPreview, applicable } from "../incoming";
import { IncomingActions, IncomingReview, type IncomingPlan } from "./VmGitIncoming";
import { VmGitFlow, GitHistory } from "./VmGitFlow";
import { VmGitDiff } from "./VmGitDiff";
import { VmGitGithub } from "./VmGitGithub";
import { VmGitGitlab } from "./VmGitGitlab";
import { VmGitPublish } from "./VmGitPublish";
import { VmGitRepo } from "./VmGitRepo";
import { useEffect, useRef, useState } from "react";
import type { GitAction, GitInfo, GitResult } from "../types";
import { sanitizeBrowserText } from "../security";
import { parseGitRemote, remoteProviderLabel } from "../gitRemote";

const actions = { create: "新建并切换", switch: "切换", track: "设为跟踪", advance: "快进", merge: "合并" };
type Plan = IncomingPlan | { kind: keyof typeof actions; target: string } | { kind: "align" } | { kind: "push" }
  | { kind: "publish"; name: string };
const label = (ref: string) => ref.replace(/^refs\/heads\//, "本地 · ").replace(/^refs\/remotes\//, "");

export type VmGitProps = {
  git: GitInfo;
  native: boolean;
  hostImport: boolean;
  onAction: (action: GitAction) => Promise<GitResult>;
};

export default function VmGitManager({ git, native, hostImport, onAction, sdd }: VmGitProps & {
  sdd?: { id: string; title: string; onRefresh: () => void };
}) {
  const subject = sdd ? `[${sdd.id}] ${sdd.title}` : "";
  const dialog = useRef<HTMLDialogElement>(null);
  const [result, setResult] = useState<GitResult | null>(null);
  const [pending, setPending] = useState<GitAction["kind"] | null>(null);
  const busy = pending !== null;
  const [mode, setMode] = useState<"init" | "import">(native ? "init" : "import");
  const [source, setSource] = useState("");
  const [branch, setBranch] = useState("");
  const [remote, setRemote] = useState("");
  const [remoteName, setRemoteName] = useState("origin");
  const [remoteProvider, setRemoteProvider] = useState<"auto" | "github" | "gitlab" | "cursor" | "generic">("auto");
  const [selectedRemote, setSelectedRemote] = useState("origin");
  const [name, setName] = useState<string>();
  const [email, setEmail] = useState<string>();
  const [message, setMessage] = useState(subject);
  const [newBranch, setNewBranch] = useState(sdd ? "feature/" + sdd.id : "");
  const [target, setTarget] = useState("");
  const [plan, setPlan] = useState<Plan | null>(null);
  const [partial, setPartial] = useState(false);
  const [selectedPaths, setSelectedPaths] = useState<Set<string>>(() => new Set());
  const view = result?.view;
  const selectedDescriptor = view?.remotes?.find(item => item.name === selectedRemote)
    ?? view?.remotes?.find(item => item.name === view?.trackingRemote)
    ?? view?.remotes?.find(item => item.name === "origin");
  const trackingRemote = view?.trackingRemote ?? "origin";
  const updateDescriptor = view?.remotes?.find(item => item.name === trackingRemote && item.valid)
    ?? view?.remotes?.find(item => item.name === "origin" && item.valid);
  const trackingPrefix = "refs/remotes/" + trackingRemote + "/";
  const selectedRemoteBranch = target.match(/^refs\/remotes\/[^/]+\/(.+)$/)?.[1];
  const conflictingLocalBranch = selectedRemoteBranch && view?.refs["refs/heads/" + selectedRemoteBranch]
    ? selectedRemoteBranch : undefined;
  const canTrackCurrent = !!conflictingLocalBranch && conflictingLocalBranch === view?.branch
    && target.startsWith("refs/remotes/");
  const selectedRemoteAuthBlocked = selectedDescriptor?.provider === "cursor" && selectedDescriptor.auth === "unconfigured";
  const alignment = !native && view?.extra?.hostAlignment;
  const cursorOrigin = view?.extra?.cursorOrigin
    || view?.remotes?.some(item => item.name === "origin" && item.provider === "cursor");
  const app = cursorOrigin || view?.remote.startsWith("/") ? null : view?.extra?.githubApp;
  const github = parseGitRemote(view?.remote ?? "") === "github";
  const knownOrigin = view?.distance != null || Object.keys(view?.refs ?? {}).some(ref => ref.startsWith(trackingPrefix));
  const firstPublish = view?.extra?.canPublish && !app && (!view.remote || (github && (!knownOrigin || !!view.extra.githubMissing)));
  const clean = !!view?.head && view.files.length === 0;
  const staged = view?.files.filter(({ x }) => x !== " " && x !== "?") ?? [];
  const changed = staged.some(({ y }) => y !== " ");
  const stageablePaths = view?.files.filter(({ y }) => y !== " ").map(({ path }) => path) ?? [];
  const allStageableSelected = stageablePaths.length > 0 && stageablePaths.every(path => selectedPaths.has(path));
  const setup = git.state === "no_repo" && !view;
  const [previewKey, setPreviewKey] = useState("");
  const importKey = JSON.stringify([source, branch, remote]);
  const expected = previewKey === importKey ? result?.preview : undefined;
  const bundle = source.trim().endsWith(".bundle");

  useEffect(() => {
    if (view?.trackingRemote && view.remotes?.some(item => item.name === view.trackingRemote && item.valid)) {
      setSelectedRemote(current => current === "origin" ? view.trackingRemote! : current);
    }
  }, [view?.trackingRemote, view?.remotes]);

  useEffect(() => {
    setSelectedPaths(current => {
      const available = new Set(stageablePaths);
      const next = new Set([...current].filter(path => available.has(path)));
      return next.size === current.size ? current : next;
    });
  }, [result?.view?.version]);

  async function run(action: GitAction, quick = false) {
    if (busy) return;
    const publishing = action.kind === "publish_preview" || action.kind === "publish";
    if (!publishing) setPlan(null);
    setTarget("");
    setPending(action.kind);
    setPartial(false);
    let next = await onAction(action);
    if (action.kind === "inspect" && next.ok && next.view) {
      const remoteName = next.view.trackingRemote ?? "origin";
      const remote = next.view.remotes?.find(item => item.name === remoteName && item.valid);
      if (remote && !(remote.provider === "cursor" && remote.auth === "unconfigured")) {
        const fetched = await onAction({ kind: "fetch", version: next.view.version, remote: remote.url, remoteName });
        if (fetched.ok && fetched.view) next = fetched;
        else next = { ...next, ok: false, message: fetched.message };
      }
    }
    if (action.kind === "incoming" && !action.expected && !next.view && view) {
      next = { ...next, ok: false, view, message: next.ok ? "预览数据不完整，请重新检查仓库。" : next.message };
    }
    if (action.kind === "incoming" && !action.expected && next.ok) {
      const preview = readPreview(next.preview);
      if (!preview || !next.view) {
        next = { ...next, ok: false, message: "预览数据不完整，请重新检查仓库。" };
      } else if (!view || next.view.branch !== view.branch || next.view.head !== view.head || next.view.remote !== view.remote) {
        next = { ...next, ok: false, message: "分支、提交或远端已变化，请重新预览。" };
      } else if (quick && action.source === "remote" && applicable(preview, action.source)) {
        next = await onAction(incoming(next.view, action.source, preview.token));
      } else {
        setPlan({ kind: "incoming", source: action.source, preview });
      }
    }
    setResult(next);
    if (publishing) {
      if (next.ok && action.kind === "publish") setPlan(null);
      else setPlan({ kind: "publish", name: action.name });
    }
    if (action.kind === "import" && next.preview) setPreviewKey(importKey);
    if (next.ok && action.kind === "create") setNewBranch("");
    if (next.ok && action.kind === "commit") setMessage("");
    if (next.ok && action.kind === "stage") setSelectedPaths(new Set());
    setPending(null);
  }

  function toggleStagePath(path: string) {
    setSelectedPaths(current => {
      const next = new Set(current);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  }

  function toggleAllStageable() {
    setSelectedPaths(allStageableSelected ? new Set() : new Set(stageablePaths));
  }

  const publishButton = firstPublish && view && <button disabled={!view.head || !view.branch}
    onClick={() => run({ kind: "publish_preview", version: view.version, name: "" })}>发布到 GitHub</button>;

  return <>
    <button className="git-manage" disabled={git.state === "unavailable"}
      onClick={() => {
        // Keep the last successful view visible while the fresh VM check runs.
        // The panel can render immediately instead of flashing an empty shell.
        setPlan(null);
        setPreviewKey("");
        dialog.current?.showModal();
        if (git.state !== "no_repo") void run({ kind: "inspect" });
        else if (!native) void run({ kind: "alignment_status" });
      }}>{sdd ? "关联 Git" : git.state === "no_repo" ? native ? "新建仓库" : "导入 / 新建" : "管理"}</button>
    {createPortal(<dialog ref={dialog} onClose={sdd?.onRefresh} className="vm-git" aria-label="管理 VM Git"
      onKeyDown={e => e.stopPropagation()} onCancel={e => { e.stopPropagation(); if (busy) e.preventDefault(); }}>
      <header>
        <strong>VM Git{sdd && " · " + sdd.id}</strong>
        <span>{view && `${view.branch || "分离 HEAD"} · ${view.head.slice(0, 10) || "尚无提交"}`}</span>
        {!native && <button disabled={busy || !!plan || !!view?.extra?.flow}
          onClick={() => { setPreviewKey(""); setPlan({ kind: "align" }); }}>与宿主机对齐</button>}
        {!setup && <button disabled={busy} onClick={() => run({ kind: "inspect" })}>{native ? "检查仓库" : "同步检查"}</button>}
        <button disabled={busy} onClick={() => dialog.current?.close()}>关闭</button>
      </header>
      {view && updateDescriptor && <section className="vm-git-current-target" aria-label="当前 Git 远端">
        <div><strong>分支跟踪远端</strong><span>{remoteProviderLabel(updateDescriptor.provider)}</span></div>
        <code>{updateDescriptor.name}</code>
        <code title={updateDescriptor.url}>{updateDescriptor.url}</code>
        <small>分支相对状态和自动检查使用此远端。一键更新会在按钮旁显示实际目标。获取和推送使用下方“操作远端”选择。提交只在 VM 本地生成，不会自动连接远端。</small>
      </section>}
      {sdd && <p>此处的分支创建、提交、推送、合并和 PR 操作成功后将在本机缓存中关联到 {sdd.id}，归档时写入验收记录。其他需求请从「文件与 Git」操作。</p>}
      <p role="status" className={!busy && result?.ok === false ? "vm-git-error" : ""}>
        {pending === "align" ? "正在对齐 Git 历史并检查 VM 依赖，可能需要几分钟…"
          : pending === "publish_preview" ? "正在检查 GitHub 远端和当前分支的提交历史…"
          : pending === "publish" ? "正在发布并核对远端提交，请稍候…"
          : busy ? native ? "正在处理 VM 仓库请求…" : "正在同步文件并处理请求…" : sanitizeBrowserText(result?.message ?? "")}
      </p>
      <fieldset disabled={busy}>
        {alignment && !busy && !plan && alignment.message !== result?.message && <details open={!alignment.ok}>
          <summary className={alignment.ok ? "" : "vm-git-error"}>
            上次对齐{alignment.ok ? "" : "未完成"}
            {alignment.branch && <> · <bdi>{alignment.branch}</bdi></>}
            {alignment.head && <> · {alignment.head.slice(0, 10)}</>}
          </summary>
          <p>{sanitizeBrowserText(alignment.message)}</p>
        </details>}
        {plan?.kind === "align" && <>
          <strong>将 VM 对齐到宿主机当前分支和提交？</strong>
          <p>保留未提交的修改，为 VM 独有提交创建备份分支。文件冲突时会备份双方内容，再采用宿主机版本。</p>
          <p>如果 VM 中整个 .nonoclaw 目录缺失，将从 Git 补回与宿主机提交一致的项目说明和规划文档。</p>
          <p>按锁文件在 VM 内更新依赖，不会推送到远端。</p>
          <footer>
            <button onClick={() => setPlan(null)}>取消</button>
            <button className="primary" onClick={() => run({ kind: "align" })}>确认对齐</button>
          </footer>
        </>}
        {setup && !plan && <>
          {!native && <div>
            <button aria-pressed={mode === "import"} onClick={() => setMode("import")}>已有仓库</button>
            <button aria-pressed={mode === "init"} onClick={() => setMode("init")}>新建仓库</button>
          </div>}
          {mode === "import" && <>
            <p>导入历史会保留现有工作文件。宿主机当前分支有未推送的提交时，可直接选择「与宿主机对齐」。</p>
            <label>Git 远端 HTTPS / SSH 地址或 bundle 路径
              <input name="source" placeholder="https://github.com/owner/repo.git" value={source} onChange={e => setSource(e.target.value)} />
            </label>
            <details>
              <summary>从宿主机迁移未推送的提交</summary>
              <p>在宿主机项目根目录手动执行以下命令。请先确保 .nonoclaw 目录存在。</p>
              <code>git bundle create .nonoclaw/import.bundle --branches --tags HEAD</code>
              <p>选择此文件，或填写 VM 内 /tmp 或 /root 下的 .bundle 路径。暂存状态不会随历史迁移。</p>
              <button onClick={() => setSource(".nonoclaw/import.bundle")}>使用 .nonoclaw/import.bundle</button>
            </details>
          </>}
          <label>分支
            <input name="branch" placeholder={mode === "init" ? "main" : "默认分支"} value={branch} onChange={e => setBranch(e.target.value)} />
          </label>
          {(mode === "init" || bundle) && <label>Git 远端地址（可选）
            <input name="remote" placeholder="git@github.com:owner/repo.git" value={remote} onChange={e => setRemote(e.target.value)} />
          </label>}
          {mode === "import"
            ? <button className="primary" disabled={!source.trim()} onClick={() => run({ kind: "import", preview: !expected, expected, source: source.trim(), branch: branch.trim(), remote: bundle ? remote.trim() : "" })}>{expected ? "确认导入历史" : "预览导入"}</button>
            : <button className="primary" onClick={() => run({ kind: "init", branch: branch.trim() || "main", remote: remote.trim() })}>初始化</button>}
        </>}
        {view && plan && "target" in plan && <>
          <strong>{actions[plan.kind]} · {plan.kind === "create" ? plan.target : label(plan.target)}</strong>
          <code>{view.branch} · {view.head.slice(0, 12)} → {plan.kind === "create" ? plan.target : view.refs[plan.target].slice(0, 12)}</code>
          <p>{native ? "操作只影响 VM 内的工作区。" : "操作将在 VM 执行，变更的文件会同步到宿主机。"}{plan.kind === "merge" && "分叉时会创建合并提交，有冲突则停止。"}</p>
          {plan.kind === "merge" && <>
            <input aria-label="合并作者" placeholder="作者姓名" value={name ?? view.name} onChange={e => setName(e.target.value)} />
            <input aria-label="合并邮箱" placeholder="作者邮箱" value={email ?? view.email} onChange={e => setEmail(e.target.value)} />
          </>}
          <footer>
            <button onClick={() => setPlan(null)}>取消</button>
            <button className="primary" onClick={() => run(plan.kind === "merge"
              ? { kind: "merge", target: plan.target, version: view.version, name: name ?? view.name, email: email ?? view.email }
              : { kind: plan.kind, target: plan.target, version: view.version })}>确认{actions[plan.kind]}</button>
          </footer>
        </>}
        {view && !!view.extra?.flow && <VmGitFlow key={view.version} native={native} view={view} run={run} />}
        {plan?.kind === "publish" && !busy && !view?.extra?.flow && <VmGitPublish
          view={view} preview={result?.ok ? view?.extra?.publish : undefined} requestedName={plan.name}
          cancel={() => setPlan(null)} run={run} />}
        {view && plan?.kind === "incoming" && <IncomingReview plan={plan}
          cancel={() => setPlan(null)}
          apply={() => run(incoming(view, plan.source, plan.preview.token))}
          merge={plan.preview.diverged && plan.source === "remote" ? () => {
            setPlan({ kind: "merge", target: trackingPrefix + view.branch });
          } : undefined} />}
        {view && !view.extra?.flow && !plan && <>
          {native && view.head && view.branch && <IncomingActions hostImport={hostImport && github} remote={!!updateDescriptor && github} remoteName={updateDescriptor?.name}
            remoteUrl={updateDescriptor?.url} behind={view.distance?.[1]}
            preview={(source, quick) => run(incoming(view, source), quick)} />}
          {publishButton && <footer>{publishButton}</footer>}
          {app && <p>GitHub App · {app.repository} · {app.pushBranch ? `仅允许推送到 ${app.pushBranch}` : "只读"}</p>}
          {cursorOrigin && view.extra?.githubRemote
            ? <section className="vm-git-migration">
                <strong>检测到已迁移的 GitHub 远端</strong>
                <p>当前 origin 仍是 Cursor Origin，但 VM 已配置 <code>{view.extra.githubRemote.name}</code> · <code>{view.extra.githubRemote.url}</code>。</p>
                <button className="primary" onClick={() => run({ kind: "connect", version: view.version, remote: view.extra!.githubRemote!.url })}>
                  采用 GitHub 远端并启用面板同步
                </button>
                <small>原 Cursor 远端会保留为 <code>cursor</code>，不会删除历史。</small>
              </section>
            : cursorOrigin && <p>Cursor Origin · {!native && "支持与宿主机对齐。"}请先在 VM 内登录 Origin CLI，或配置 SSH 密钥 / Git credential helper，再使用面板获取和推送。</p>}
          <details className="vm-branches">
            <summary>分支与远端 · {view.branch}</summary>
            <div className="vm-branch-row">
              <span>{view.distance ? `相对 ${trackingRemote}/${view.branch}　领先 ${view.distance[0]} · 落后 ${view.distance[1]}` : "尚无同名远端记录"}</span>
              <label className="vm-git-remote-picker">操作远端
              <select aria-label="操作远端" value={selectedDescriptor?.name ?? ""}
                onChange={e => setSelectedRemote(e.target.value)}>
                {(view.remotes ?? []).filter(item => item.valid).map(item => <option key={item.name} value={item.name}>{item.name} · {remoteProviderLabel(item.provider)}</option>)}
              </select>
              </label>
              <button disabled={!selectedDescriptor?.valid || (selectedDescriptor?.provider === "cursor" && selectedDescriptor.auth === "unconfigured")}
                onClick={() => run({ kind: "fetch", version: view.version, remote: selectedDescriptor!.url, remoteName: selectedDescriptor!.name })}>获取 {selectedDescriptor?.name ?? "远端"}</button>
            </div>
            {selectedDescriptor && <small className="vm-git-action-target">获取 / 推送目标 · {selectedDescriptor.name} · <code>{selectedDescriptor.url}</code></small>}
            {selectedRemoteAuthBlocked && <p className="vm-git-error">Cursor Origin 暂不可用：VM 中没有 Cursor Git 凭据。请在 VM 内执行 <code>origin auth login</code>，或配置可用的 SSH 密钥 / Git credential helper 后重新检查仓库。宿主机的环境变量不会自动注入 VM。</p>}
            <p>获取只更新远端记录。快进使用上次获取的同名分支，不产生合并提交。</p>
            {view.files.length > 0 && <p className="vm-git-error">请先提交全部变更，或使用下方储藏保存改动。</p>}
            <div className="vm-branch-row">
              <input name="newBranch" aria-label="新分支名" placeholder="新分支名" value={newBranch} onChange={e => setNewBranch(e.target.value)} />
              <button disabled={!clean || !newBranch.trim()} onClick={() => setPlan({kind:"create",target:newBranch.trim()})}>新建并切换</button>
            </div>
            <div className="vm-branch-row">
              <select aria-label="目标分支" value={target} onChange={e => setTarget(e.target.value)}>
                <option value="">选择目标分支</option>
                {Object.entries(view.refs).map(([ref, sha]) =>
                  <option key={ref} value={ref} disabled={ref === "refs/heads/" + view.branch}>
                    {label(ref)}{ref === "refs/heads/" + view.branch ? "（当前）" : ""} · {sha.slice(0, 8)}
                  </option>)}
              </select>
              <button disabled={!clean || !target || (!!conflictingLocalBranch && !canTrackCurrent)}
                onClick={() => setPlan({kind: canTrackCurrent ? "track" : "switch",target})}>
                {canTrackCurrent ? "切换跟踪" : "切换"}
              </button>
              <button disabled={!clean || !target || view.refs[target] === view.head}
                onClick={() => setPlan({kind:"merge",target})}>合并到当前</button>
            </div>
            {conflictingLocalBranch && <p className="vm-git-error">
              远端分支 {label(target)} 对应的本地分支「{conflictingLocalBranch}」已经存在。
              {canTrackCurrent
                ? <>它就是当前分支，可以将当前本地分支改为跟踪该远端。<button className="inline-action" onClick={() => setPlan({kind:"track",target})}>设为跟踪 {label(target)}</button></>
                : <>要使用现有本地分支，请选择「本地 · {conflictingLocalBranch}」再点击切换。要把远端提交带入当前分支，请先获取远端，再点击“合并到当前”或“快进当前分支”。</>}
            </p>}
            <div className="vm-branch-row">
              <button disabled={!clean || !target} onClick={() => run({kind:"advanced",op:"flow_merge",version:view.version,args:{target}})}>预演合并</button>
              <button disabled={!clean || !target} onClick={() => run({kind:"advanced",op:"flow_rebase",version:view.version,args:{target}})}>预演变基</button>
              {view.distance && view.distance[0] > 0 && view.distance[1] > 0 && <span>分支已分叉，请选择远端分支并合并。</span>}
              <button disabled={!clean || !view.distance || view.distance[0] > 0 || !view.distance[1]}
                onClick={() => setPlan({kind:"advance",target:trackingPrefix + view.branch})}>快进当前分支</button>
            </div>
          </details>
          <VmGitFlow key={view.version} native={native} view={view} run={run} />
          <VmGitDiff native={native} view={view} run={run} />
          <VmGitRepo native={native} view={view} run={run} />
          <VmGitGithub subject={subject} key={view.version+"-pr"} view={view} run={run} />
          <VmGitGitlab subject={subject} key={view.version+"-mr"} view={view} run={run} />
          <GitHistory view={view} />
          <div className="vm-git-file-actions">
            <strong>文件变更 · {view.files.length}　已暂存 · {staged.length}</strong>
            {stageablePaths.length > 0 && <>
              <label className="vm-file-select-all">
                <input type="checkbox" checked={allStageableSelected} onChange={toggleAllStageable} />
                全选待暂存
              </label>
              <button disabled={selectedPaths.size === 0} onClick={() => run({
                kind: "stage", version: view.version, paths: [...selectedPaths],
              })}>暂存已选 ({selectedPaths.size})</button>
            </>}
          </div>
          <div className="vm-git-files">
            {view.files.map(({ path, x, y }) => (
              <div className="vm-git-file" key={path}>
                <input type="checkbox" disabled={y === " "} checked={selectedPaths.has(path)}
                  onChange={() => toggleStagePath(path)} aria-label={`选择暂存 ${path}`} />
                <code title="暂存区 / 工作区">{x}{y}</code><bdi>{path}</bdi>
                {x !== " " && x !== "?" && <button onClick={() => run({ kind: "unstage", version: view.version, paths: [path] })}>取消暂存</button>}
                {y !== " " && <button onClick={() => run({ kind: "stage", version: view.version, paths: [path] })}>暂存</button>}
              </div>
            ))}
          </div>
          {changed && <label className="vm-partial"><input type="checkbox" checked={partial} onChange={e=>setPartial(e.target.checked)} />已核对暂存区差异，仅提交已暂存部分，保留其他改动</label>}
          <div>
            <input name="name" aria-label="提交者姓名" placeholder="提交者姓名" value={name ?? view.name} onChange={e => setName(e.target.value)} />
            <input name="email" aria-label="提交者邮箱" placeholder="提交者邮箱" value={email ?? view.email} onChange={e => setEmail(e.target.value)} />
          </div>
          <textarea name="message" aria-label="提交说明" rows={3} value={message} placeholder="提交说明" onChange={e => setMessage(e.target.value)} />
          <footer>
            <button className="primary" disabled={!staged.length || (changed && !partial) || !message.trim() || !(name ?? view.name).trim() || !(email ?? view.email).trim()}
              onClick={() => run({ kind: "commit", partial, version: view.version, message: message.trim(), name: (name ?? view.name).trim(), email: (email ?? view.email).trim() })}>提交已暂存</button>
            {!firstPublish &&
              <button disabled={!view.head || !view.branch || !selectedDescriptor?.valid
                || selectedRemoteAuthBlocked
                || (!!app && app.pushBranch !== view.branch)}
                onClick={() => setPlan({ kind: "push" })}>推送到 {selectedDescriptor?.name ?? "远端"}</button>}
          </footer>
          {!cursorOrigin && view.remote === "不支持的 origin 地址" && <span>请在 VM 内检查 origin 地址，使用不带凭据的 GitHub、GitLab、Cursor Origin 或其他 HTTPS/SSH 地址。</span>}
          <section className="vm-git-remotes">
            <strong>远端配置 · {view.remotes?.length ?? 0}</strong>
            {(view.remotes ?? []).map(item => <div className="vm-git-remote" key={item.name}>
              <code>{item.name}</code><span>{remoteProviderLabel(item.provider)}</span><code>{item.url}</code>
              {!item.valid && <b className="vm-git-error">地址无效</b>}
            </div>)}
            <div className="vm-git-remote-add">
              <input name="remoteName" aria-label="远端名称" placeholder="origin" value={remoteName} onChange={e => setRemoteName(e.target.value)} />
              <input name="remote" aria-label="远端地址" placeholder="https://gitlab.com/group/repo.git" value={remote} onChange={e => setRemote(e.target.value)} />
              <select aria-label="远端提供商" value={remoteProvider} onChange={e => setRemoteProvider(e.target.value as typeof remoteProvider)}>
                <option value="auto">自动识别</option><option value="github">GitHub</option><option value="gitlab">GitLab</option><option value="cursor">Cursor Origin</option><option value="generic">其他 Git</option>
              </select>
              <button disabled={!remote.trim() || !parseGitRemote(remote)} style={{ flexShrink: 0 }} onClick={() => run({ kind: "connect", version: view.version, remote: remote.trim(), name: remoteName.trim() || "origin", ...(remoteProvider !== "auto" && { provider: remoteProvider }) })}>添加远端</button>
            </div>
          </section>
        </>}
        {view && plan?.kind === "push" && <>
          <strong>将 VM 提交推送到 {selectedDescriptor?.name ?? "origin"}/{view.branch}</strong>
          <code>{selectedDescriptor?.url ?? view.remote}</code>
          <code>HEAD {view.head}</code>
          <p>仅推送已提交的历史，未提交的工作文件不会上传。</p>
          <footer>
            <button onClick={() => setPlan(null)}>取消</button>
            <button className="primary" disabled={!selectedDescriptor?.valid
              || (selectedDescriptor.provider === "cursor" && selectedDescriptor.auth === "unconfigured")}
              onClick={() => run({ kind: "push", version: view.version, remote: selectedDescriptor!.url, remoteName: selectedDescriptor!.name, branch: view.branch, sha: view.head })}>确认推送</button>
          </footer>
        </>}
      </fieldset>
    </dialog>, document.body)}
  </>;
}
