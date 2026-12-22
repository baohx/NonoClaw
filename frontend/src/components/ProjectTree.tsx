import { useEffect, useRef, useState } from "react";
import { getBrowserAccessToken } from "../security";
import type { ClientMsg, CreateProjectRequest, ProjectMode, RegisteredProject } from "../types";
import { Icon } from "./Icon";

interface Props {
  projects: RegisteredProject[];
  activePath: string;
  send: (msg: ClientMsg) => void;
  createProject: (request: CreateProjectRequest) => Promise<string>;
  onClose: () => void;
}

export const projectModeLabel = { native: "VM 原生", hybrid: "混合", local: "本地", shared: "共享" };
const modeDescription = {
  native: "文件和 Git 仓库只保存在 VM 中，不与宿主机同步。",
  hybrid: "在宿主机新建目录，与 VM 同步文件。工具和 Git 在 VM 内运行。",
  local: "在宿主机新建目录，文件、工具和 Git 均在本地运行。",
};
const github = /^(?:https:\/\/github\.com\/|git@github\.com:)[A-Za-z0-9][A-Za-z0-9-]{0,38}\/([\w.-]{1,100}?)(?:\.git)?\/?$/;
const titles = { list: "切换项目", create: "新建项目", add: "添加已有目录" };

export default function ProjectTree({ projects, activePath, send, createProject, onClose }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);
  const remote = !!getBrowserAccessToken(window.location.search);
  const [page, setPage] = useState<keyof typeof titles>("list");
  const [mode, setMode] = useState<ProjectMode>("native");
  const [path, setPath] = useState("");
  const [name, setName] = useState<string>();
  const [source, setSource] = useState("");
  const [branch, setBranch] = useState("");
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const repository = github.exec(source.trim())?.[1];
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
    setPage("list");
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
      if (cloning && (!repository || /^\.{1,2}$/.test(repository))) {
        return setError("请输入不含凭据的 GitHub 仓库地址，支持 HTTPS 和 git@github.com:owner/repo.git。");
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
    setPending(true);
    setError("");
    const failure = await createProject(request);
    setPending(false);
    if (failure) setError(failure);
    else onClose();
  }

  return (
    <dialog className="dialog projecttree" ref={dialog} aria-labelledby="project-title"
      onCancel={e => { e.preventDefault(); if (!pending) page === "list" ? onClose() : back(); }}
      onClick={e => {
        if (pending || e.target !== e.currentTarget) return;
        const rect = e.currentTarget.getBoundingClientRect();
        if (e.clientX < rect.left || e.clientX > rect.right || e.clientY < rect.top || e.clientY > rect.bottom) onClose();
      }}>
        <header>
          <h2 id="project-title" className="dialog__title">{titles[page]}</h2>
          <button className="projecttree__close" aria-label="关闭" disabled={pending} onClick={onClose}>×</button>
        </header>
        {page === "list" ? <>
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
              </> : <label>{page === "add" ? "已有目录的绝对路径" : "新目录的绝对路径"}
                <input autoFocus placeholder="/home/me/my-project" value={path} onChange={e => setPath(e.target.value)} />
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
