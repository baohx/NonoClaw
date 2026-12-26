import { useEffect, useRef, useState } from "react";
import { sddCollaborationPrompt, sddPrompt, type SddAction, type SddDoc, type SddView } from "../sdd";
import { Icon } from "./Icon";
import { SddGit, type SddGitProps, gitArchive } from "./SddGit";
import "./SddPanel.css";

interface Props {
  gitProps?: SddGitProps;
  onExecute: (mode: "step" | "all" | "verify" | "review") => void;
  running: boolean;
  onStop: () => void;
  progress: string;
  view: SddView | null;
  busy: boolean;
  error: string;
  onClose: () => void;
  onAction: (action: SddAction) => Promise<boolean>;
  onDraft: (prompt: string) => void;
  initialTitle?: string;
  initialDoc?: SddDoc;
}

const documents: Record<SddDoc, [string, string]> = {
  spec: ["需求规格", "谁会使用这个功能？需要解决什么问题？列出范围、非目标和可验证的验收标准。\nAC1: 输入关键词后仅显示匹配的笔记。"],
  design: ["技术设计", "说明技术方案、涉及的模块、数据结构和异常处理。"],
  tasks: ["开发任务", "- [ ] 实现第一个功能\n- [ ] 添加回归测试"],
  acceptance: ["验收记录", "逐项记录验收标准、测试命令、实际结果和遗留问题。"],
};
const stages: Record<SddView["items"][number]["stage"], [string, SddDoc, string?]> = {
  draft: ["需求草稿", "spec", "确认需求"],
  approved: ["需求已确认", "design", "确认设计"],
  designed: ["设计已确认", "tasks", "确认计划"],
  planned: ["计划已确认", "tasks", "开始实施"],
  implementing: ["实施中", "tasks", "开始验收"],
  verifying: ["验收中", "acceptance", "开始审查"],
  reviewing: ["审查中", "acceptance", "完成需求"],
  completed: ["已完成", "acceptance"],
};

export default function SddPanel({ view, busy: saving, running, onStop, onExecute, progress, gitProps, error, onClose, onAction, onDraft, initialTitle, initialDoc }: Props) {
  const busy = saving || running;
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const el = dialog.current!;
    el.showModal();
    return () => el.close();
  }, []);
  const [creating, setCreating] = useState(initialTitle !== undefined);
  const [title, setTitle] = useState(initialTitle ?? "");
  const [description, setDescription] = useState("");
  const [tab, setTab] = useState(initialDoc);
  const [edit, setEdit] = useState<{text: string; version: string} | null>(null);
  const active = view?.items.find(item => item.id === view.active);
  const [stage, nextDoc, next] = stages[active?.stage ?? "draft"];
  const doc = tab ?? nextDoc;
  const verified = view?.docs.acceptance.split("## SDD 验收 · ").pop()?.startsWith("通过\n");
  const source = view?.docs[doc] ?? "";
  const text = edit?.text ?? source;
  const editor = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (doc === "acceptance" && editor.current) {
      editor.current.scrollTop = editor.current.scrollHeight;
    }
  }, [doc, active?.id, source]);
  const [pendingTasks, setPendingTasks] = useState<string>();
  const dirty = !!edit || (view?.enabled && creating && !!(title || description));
  const locked = busy || dirty || pendingTasks !== undefined;
  const close = () => {
    if (saving || (running && !window.confirm("关闭面板将停止当前执行，确认关闭？"))) return;
    if (!dirty || window.confirm("还有未保存的内容。放弃修改并关闭？")) onClose();
  };
  const cancel = () => {
    setEdit(null);
    setCreating(false);
    setTitle("");
    setDescription("");
  };
  async function run(action: SddAction) {
    if (await onAction(action)) {
      if (action.kind === "save") setEdit(null);
      if (["new", "select", "approve", "advance", "rework"].includes(action.kind)) {
        cancel();
        setTab(undefined);
      }
    }
  }
  const save = (value: string) => run({ kind: "save", id: active?.id, doc, text: value });
  const lines = (pendingTasks ?? text).split("\n");

  return <dialog className="sdd-panel" ref={dialog} aria-label="需求与开发" data-dirty={dirty}
    onCancel={e => { e.preventDefault(); close(); }}
    onKeyDown={e => {
      e.stopPropagation();
      if ((e.ctrlKey || e.metaKey) && e.key === "s") {
        e.preventDefault();
        if (!busy && edit && view?.version === edit.version) void save(text);
      }
    }}>
    <header>
      <strong>需求与开发</strong>
      <span role="status">{busy ? "处理中…" : dirty && view?.enabled ? "未保存" : view?.enabled ? "SDD" : ""}</span>
      {view?.enabled && <button disabled={locked} title="停用 SDD，保留规格文件和进度"
        onClick={() => run({kind:"free"})}>自由开发</button>}
      <button disabled={locked} onClick={() => run({kind:"status"})}>刷新</button>
      {active && <button disabled={locked} title="先通过聊天澄清想法，再由模型生成并经你确认后写入当前文档"
        onClick={() => onDraft(sddCollaborationPrompt(view!))}>对话打磨</button>}
      <button className="sdd-close" disabled={saving} onClick={close}>关闭</button>
    </header>
    {progress && <div className="sdd-run" role="status">{progress}
      {running && <button onClick={onStop}>停止执行</button>}
    </div>}
    {error && <p role="alert">{error}</p>}
    {view && (!view.enabled ? <div className="sdd-empty">
      <Icon name="book" size={26}/>
      <h3>规格驱动开发</h3>
      <p>先确认需求，再规划实现与验收。规格和进度保存在项目的 specs/ 目录，切回自由开发时保留。</p>
      <button className="sdd-primary" disabled={busy} onClick={() => run({kind:"init"})}>启用 SDD</button>
    </div> : <div className="sdd-layout">
      <nav aria-label="需求列表">
        <button className="sdd-add" disabled={busy || creating || !!edit} onClick={() => setCreating(true)}>
          <Icon name="plus" size={15}/> 新建需求
        </button>
        {view.items.map(item => <button key={item.id} disabled={locked}
          aria-current={!creating && item.id === active?.id}
          onClick={() => run({kind:"select", id:item.id})}>
          <span>{item.id} · {stages[item.stage][0]}{item.total > 0 && ` · ${item.done}/${item.total}`}</span>
          <bdi>{item.title}</bdi>
        </button>)}
      </nav>
      {creating ? <form className="sdd-create" onSubmit={e => {
        e.preventDefault();
        if (!busy && title.trim()) void run({kind:"new", title:title.trim(), text:description});
      }}>
        <label>需求标题<input autoFocus required aria-label="需求标题" placeholder="例如，按标题搜索笔记"
          disabled={busy} maxLength={120} value={title} onChange={e => setTitle(e.target.value)}/></label>
        <label>需求描述<textarea aria-label="需求描述" placeholder={documents.spec[1]} disabled={busy}
          value={description} onChange={e => setDescription(e.target.value)}/></label>
        <footer><button type="button" disabled={busy} onClick={cancel}>取消</button>
          <button className="sdd-primary" disabled={busy || !title.trim()}>创建需求</button>
        </footer>
      </form> : active ? <section className="sdd-work">
        <div className="sdd-title">
          <strong title={active.title}>{active.title}</strong>
          <span>{stage}</span>
        </div>
        <div className="sdd-progress">
          <progress aria-label="任务进度" value={active.done} max={active.total || 1}/>
          <span>{active.done}/{active.total} 项任务</span>
        </div>
        {gitProps && !locked && <SddGit key={active.id} {...gitProps} item={active} acceptance={view.docs.acceptance} onRefresh={() => run({kind:"status"})}/>}
        <div className="sdd-tabs">
          {(Object.keys(documents) as SddDoc[]).map(key =>
            <button key={key} aria-pressed={doc === key} disabled={locked}
              onClick={() => setTab(key)}>{documents[key][0]}</button>)}
        </div>
        {doc === "tasks" && active.total > 0 && <div className="sdd-checklist">
          {lines.map((line, i) => {
            const task = line.match(/^(\s*[-*+]\s+\[)([ xX])\]\s+(\S.*)/);
            return task && <label key={i}><input type="checkbox" checked={task[2] !== " "} disabled={locked}
              onChange={e => {
                const updated = [...lines];
                updated[i] = line.replace(task[1] + task[2], task[1] + (e.target.checked ? "x" : " "));
                const checklist = updated.join("\n");
                setPendingTasks(checklist);
                void save(checklist).finally(() => setPendingTasks(undefined));
              }}/><bdi>{task[3]}</bdi></label>;
          })}
        </div>}
        {doc === "acceptance" && !!view.criteria?.length && <div className="sdd-checklist">
          {view.criteria.map((ac, i) => <div key={i}><strong>{ac.passed && verified ? "通过" : "待核对"} · {ac.id}</strong> {ac.text}</div>)}
        </div>}
        {doc === nextDoc && !edit && <div className="sdd-actions">
          {active.stage === "implementing" && active.done < active.total && <>
            <button disabled={locked} onClick={() => onExecute("step")}>执行下一项</button>
            <button disabled={locked} onClick={() => onExecute("all")}>连续执行</button>
          </>}
          {active.stage === "verifying" && <button disabled={locked} onClick={() => onExecute("verify")}>自动验收</button>}
          {active.stage === "reviewing" && <button disabled={locked} onClick={() => onExecute("review")}>自动审查</button>}
          {nextDoc === "acceptance" && <button disabled={locked} onClick={() => run({kind:"rework", id:active.id})}>返回实施</button>}
        </div>}
        {doc === "acceptance" && nextDoc === doc && next && <small>
          手动记录时，在本轮标题中把「待执行」改成「通过」，另起一行填写{active.stage === "verifying" ? "测试证据，逐项写 AC1: PASS 实际结果。" : "审查结论和风险。"}
        </small>}
        <textarea ref={editor} aria-label="编辑文档" disabled={busy} key={active.id + doc} spellCheck={false}
          placeholder={documents[doc][1]} value={text} onChange={e => setEdit(e.target.value === source ? null :
            {text:e.target.value, version:edit?.version ?? view.version})}/>
        <footer>
          <span>{edit && edit.version !== view.version ? "内容已更新，请先复制修改，再撤销并刷新" :
            edit && doc === "spec" && active.stage !== "draft" ? "保存后需重新确认需求" : `specs/${active.id}/${doc}.md`}</span>
          {edit ? <>
            <button disabled={busy} onClick={cancel}>撤销</button>
            <button disabled={busy || edit.version !== view.version} className="sdd-primary" onClick={() => save(text)}>保存</button>
          </> : <>
            <button disabled={busy} title="在聊天输入框中准备下一步提示" onClick={() => onDraft(sddPrompt(view))}>继续开发</button>
            {next && <button className="sdd-primary" disabled={busy} onClick={() => {
              if (doc !== nextDoc) setTab(nextDoc);
              else void run({kind: active.stage === "draft" ? "approve" : "advance", id: active.id,
                text: active.stage === "reviewing" && gitProps ? gitArchive(gitProps.cwd, active.id, active.title) : undefined});
            }}>{doc === nextDoc ? next : "查看" + documents[nextDoc][0]}</button>}
          </>}
        </footer>
      </section> : <div className="sdd-empty">
        <Icon name="write" size={26}/>
        <h3>从第一条需求开始</h3>
        <p>也可以在聊天框输入 <code>/sdd new 需求标题</code>，用 <code>/sdd discuss</code> 通过对话打磨当前文档。</p>
        <p>点击「新建需求」，写下你想解决的问题。确认规格后即可设计方案、拆解任务并跟踪验收。</p>
      </div>}
    </div>)}
  </dialog>;
}
