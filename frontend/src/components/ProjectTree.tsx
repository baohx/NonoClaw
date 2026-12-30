import { useEffect, useRef, useState } from "react";
import { getBrowserAccessToken } from "../security";
import type { ClientMsg, CreateProjectRequest, ProjectChangeRequest, ProjectChangeResult, ProjectMode, RegisteredProject, WorkspaceMigrationMsg } from "../types";
import { Icon } from "./Icon";
import { chooseDesktopFolder } from "../desktop";
import { parseGitRemote, remoteProviderLabel } from "../gitRemote";

interface Props {
  projects: RegisteredProject[];
  activePath: string;
  send: (msg: ClientMsg) => void;
  changeProject: (request: ProjectChangeRequest) => Promise<ProjectChangeResult>;
  busy: boolean;
  onSddCreated: (path: string) => void;
  onClose: () => void;
}

export const projectModeLabel = { native: "VM 原生", hybrid: "混合", local: "本地", shared: "共享" };
const modeDescription = {
  native: "文件和 Git 仓库只保存在 VM 中，不与宿主机同步。",
  hybrid: "在宿主机新建目录，与 VM 同步文件。工具和 Git 在 VM 内运行。",
  local: "在宿主机新建目录，文件、工具和 Git 均在本地运行。",
};
const titles = { list: "切换项目", create: "新建项目", add: "添加已有目录", migrate: "迁移到 VM 原生", rollback: "回滚到混合模式" };

export default function ProjectTree({ projects, activePath, send, changeProject, busy, onClose, onSddCreated }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);
  const remote = !!getBrowserAccessToken(window.location.search);
  const [page, setPage] = useState<keyof typeof titles>("list");
  const [mode, setMode] = useState<ProjectMode>("native");
  const [sdd, setSdd] = useState(false);
  const [path, setPath] = useState("");
  const [name, setName] = useState<string>();
  const [source, setSource] = useState("");
  const [branch, setBranch] = useState("");
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const [done, setDone] = useState<WorkspaceMigrationMsg>();
  const current = projects.find(project => project.path === activePath);
  const action = remote ? null : current?.mode === "hybrid" ? "migrate"
    : current?.mode === "native" && current.can_rollback ? "rollback" : null;
  const provider = parseGitRemote(source);
  const repository = source.trim().replace(/\/$/, "").split(/[/:]/).pop()?.replace(/\.git$/, "");
  const native = page === "create" && mode === "native";
  const cloning = native && !!source.trim();
  const projectName = name ?? repository ?? "";

  function back() {
    setError("");
    setPath("");
    setName(undefined);
    setSource("");
    setBranch("");
    setMode("native");
    setSdd(false);
    setPage("list");
  }

  async function change(request: ProjectChangeRequest) {
    setPending(true);
    setError("");
    const result = await changeProject(request);
    setPending(false);
    if (result.type === "error") setError(result.message);
    else if (result.type === "workspace_migration") setDone(result);
    else {
      if (sdd && result.type === "created") onSddCreated(result.path);
      onClose();
    }
  }

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (pending) return;
    if (page === "add") {
      if (!path.trim()) return setError("请输入已有目录的路径。");
      send({ type: "add_project", path: path.trim() });
      back();
      return;
    }
    let request: CreateProjectRequest;
    if (mode === "native") {
      if (cloning && (!provider || !repository || /^\.{1,2}$/.test(repository))) {
        return setError(`请输入不含凭据的 Git 远端地址，支持 GitHub、GitLab、Cursor Origin 和其他 HTTPS/SSH 仓库。当前格式${provider ? `已识别为 ${remoteProviderLabel(provider)}` : "无效"}。`);
      }
      if (!/^[a-zA-Z0-9][\w.-]{0,99}$/.test(projectName.trim())) {
        return setError("项目名称应为 1–100 个字符，以英文字母或数字开头，可包含点、短横线和下划线。");
      }
      request = { type: "create_project", mode, name: projectName.trim(),
        ...(cloning && { source: source.trim().replace(/\/$/, "") }),
        ...(cloning && branch.trim() && { branch: branch.trim() }),
      };
    } else {
      if (!/^(\/|[A-Za-z]:[\\/])/.test(path.trim())) return setError("请输入新目录的绝对路径。");
      request = { type: "create_project", mode, name: "", path: path.trim() };
    }
    await change(request);
  }

  async function pickFolder() {
    const selected = await chooseDesktopFolder();
    if (selected) {
      setPath(selected);
      setError("");
    }
  }

  return (
    <dialog className="dialog projecttree" ref={dialog} aria-labelledby="project-title"
      closedby={pending ? "none" : "closerequest"}
      onCancel={e => { e.preventDefault(); if (!pending) page === "list" || done ? onClose() : back(); }}
      onClick={e => {
        if (pending || e.target !== e.currentTarget) return;
        const rect = e.currentTarget.getBoundingClientRect();
        if (e.clientX < rect.left || e.clientX > rect.right || e.clientY < rect.top || e.clientY > rect.bottom) onClose();
      }}>
        <header>
          <h2 id="project-title" className="dialog__title">{done ? `已切换到${projectModeLabel[done.mode]}模式` : titles[page]}</h2>
          <button className="projecttree__close" aria-label="关闭" disabled={pending} onClick={onClose}>×</button>
        </header>
        {done ? <>
          {done.mode === "native" ? <p role="status">原混合工作区的磁盘已保留，可从项目列表回滚。</p> : <>
            <p role="status">已恢复文件同步。为保留原 VM 分支和提交，Git 自动对齐已暂停。打开 Git 管理，点击「与宿主机对齐」并成功完成后即可恢复。</p>
            <p>原生期间的提交和文件保留在归档磁盘中。</p>
          </>}
          <code className="projecttree__path">{done.archive}</code>
          <div className="dialog__actions">
            <button autoFocus className="btn btn--primary" onClick={onClose}>完成</button>
          </div>
        </> : page === "list" ? <>
          <div className="projecttree__list">
            {projects.map(p => {
              const active = p.path === activePath;
              return (
                <div key={p.path} className="projecttree__row">
                  <button className="projecttree__name" aria-current={active} title={p.path}
                    onClick={() => { if (!active) { send({ type: "switch_project", path: p.path }); onClose(); } }}>
                    <Icon name={p.mode === "native" ? "screen" : "files"} size={16} />
                    <span>{p.name}</span>
                    {p.mode && <small>{projectModeLabel[p.mode]}</small>}
                  </button>
                  {active && action && <button className="btn btn--ghost projecttree__migrate" disabled={busy}
                    title={busy ? "请在连接恢复、任务结束后操作" : undefined}
                    onClick={() => { setPath(p.path); setPage(action); }}>{titles[action]}</button>}
                  {active ? <span className="projecttree__current" aria-label="当前项目">✓</span> :
                    <button className="projecttree__remove" onClick={() => send({ type: "remove_project", path: p.path })}
                      title={`从列表移除 ${p.name}（保留文件）`}>×</button>}
                </div>
              );
            })}
            {!projects.length && <p>还没有项目，可新建或添加已有目录。</p>}
          </div>
          <div className="dialog__actions">
            <button className="btn btn--ghost" onClick={() => setPage("add")}>添加已有目录</button>
            {remote ? <p>请在本机界面新建项目。</p> :
              <button className="btn btn--primary" autoFocus onClick={() => setPage("create")}><Icon name="plus" size={15}/>新建项目</button>}
          </div>
        </> : page === "migrate" || page === "rollback" ? <>
          <code className="projecttree__path">{path}</code>
          {page === "migrate" ? <>
            <p>请先保存文件。NonoClaw 将同步项目、关闭 VM 并复制磁盘。副本保留 Git 历史和未提交的修改，需要额外磁盘空间。</p>
            <p>迁移后，文件只在 VM 中更新。宿主机目录和原磁盘会保留，方便回滚。</p>
          </> : <>
            <p>请先保存文件。NonoClaw 将关闭原生 VM，恢复原混合工作区和宿主机同步。</p>
            <p>原生期间的提交和文件会留在归档磁盘，<strong>不会自动合入混合工作区</strong>。</p>
          </>}
          {pending ? <p role="status">{page === "migrate" ? "正在同步并复制磁盘，可能需要几分钟…" : "正在归档磁盘并恢复工作区…"}</p>
            : error || path !== activePath || action !== page ? <p role="alert">{error || "当前项目或模式已改变，请返回列表确认。"}</p> : null}
          <div className="dialog__actions">
            <button autoFocus className="btn btn--ghost" disabled={pending} onClick={back}>返回</button>
            <button className="btn btn--primary" disabled={pending || busy || action !== page || path !== activePath}
              onClick={() => change({ type: "migrate_workspace", cwd: path, action: page })}>
              {page === "migrate" ? "确认迁移" : "确认回滚"}
            </button>
          </div>
        </> : (
          <form onSubmit={submit} onChange={() => setError("")}>
            <fieldset disabled={pending}>
              {page === "create" && <>
                <div className="projecttree__modes" role="group" aria-label="工作区模式">
                  {(["native", "hybrid", "local"] as const).map(value => (
                    <button type="button" key={value} aria-pressed={mode === value}
                      onClick={() => { setMode(value); setError(""); }}>{projectModeLabel[value]}</button>
                  ))}
                </div>
                <p>{modeDescription[mode]}</p>
                {mode !== "native" && <p>新项目可以选择已存在的空文件夹。已有文件的项目请使用“添加已有目录”。</p>}
                <div className="projecttree__modes" role="group" aria-label="开发流程"
                  style={{gridTemplateColumns:"1fr 1fr"}}>
                  <button type="button" aria-pressed={!sdd} onClick={() => setSdd(false)}>自由开发</button>
                  <button type="button" aria-pressed={sdd} onClick={() => setSdd(true)}>SDD 规格驱动</button>
                </div>
                {sdd && <p>进入项目后初始化 specs/，在「需求与开发」中确认规格、跟踪任务和验收。</p>}
              </>}
              {native ? <>
                <label>项目名称
                  <input autoFocus placeholder="my-project" value={projectName} onChange={e => setName(e.target.value)} />
                </label>
                <label>从 GitHub 克隆（可选）
                  <input placeholder="https://github.com/owner/repo.git" value={source} spellCheck={false}
                    onChange={e => setSource(e.target.value)} />
                </label>
                {cloning && <label>分支（可选）
                  <input placeholder="仓库默认分支" value={branch} spellCheck={false} onChange={e => setBranch(e.target.value)} />
                </label>}
              </> : <label>{page === "add" ? "已有项目文件夹" : "新项目文件夹（可选择空文件夹）"}
                <div className="projecttree__folder-picker">
                  <input autoFocus readOnly={!!window.nonoDesktop?.chooseFolder}
                    placeholder="请选择文件夹" value={path} onChange={e => setPath(e.target.value)} />
                  {window.nonoDesktop?.chooseFolder && <button type="button" className="btn btn--ghost" onClick={pickFolder}>选择文件夹</button>}
                </div>
              </label>}
              {error && <p role="alert">{error}</p>}
              <div className="dialog__actions">
                <button type="button" className="btn btn--ghost" onClick={back}>返回</button>
                <button className="btn btn--primary" type="submit">
                  {pending ? "正在创建…" : page === "add" ? "添加" : cloning ? "克隆到 VM" : "创建项目"}
                </button>
              </div>
            </fieldset>
          </form>
        )}
    </dialog>
  );
}
