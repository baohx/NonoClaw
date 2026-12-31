import { useState } from "react";
import { sanitizeBrowserText } from "../security";
import type { GitAction, GitView } from "../types";

type Preview = {
  path: string;
  staged: boolean;
  header: string;
  editable: boolean;
  hunks: { id: string; patch: string }[];
};
type Backups = { backups: { id: string; path: string; time: number }[] };

export function VmGitDiff({ view, native, run }: { view: GitView; native: boolean; run: (a: GitAction) => Promise<void> }) {
  const [selected, setSelected] = useState("");
  const [confirm, setConfirm] = useState("");
  const result = view.extra?.diff as Preview | Backups | undefined;
  const file = view.files.find(f => f.path === selected) ?? view.files[0];
  const diff = result && "hunks" in result && result.path === file?.path ? result : null;

  function send(op: string, args: Record<string, unknown> = {}) {
    setConfirm("");
    return run({ kind: "advanced", version: view.version, op: "diff_" + op, args });
  }

  function restore(id: string, action: string, label: string, args: Record<string, unknown>) {
    return confirm === id ? <>
      <button onClick={() => setConfirm("")}>取消</button>
      <button className="primary" onClick={() => send(action, args)}>
        {action === "restore" ? "确认还原" : "确认撤销还原"}
      </button>
    </> : <button onClick={() => setConfirm(id)}>{label}</button>;
  }

  return <details className="vm-branches">
    <summary>分块与恢复</summary>
    {file && <div className="vm-branch-row">
      <select aria-label="查看文件差异" value={file.path} onChange={e => {
        setSelected(e.target.value);
        setConfirm("");
      }}>
        {view.files.map(f => <option key={f.path} value={f.path}>{f.path}</option>)}
      </select>
      <button disabled={file.y === " "} onClick={() => send("preview", { path: file.path, staged: false })}>工作区差异</button>
      <button disabled={[" ", "?"].includes(file.x)} onClick={() => send("preview", { path: file.path, staged: true })}>暂存区差异</button>
    </div>}
    {diff && <>
      <p>{diff.staged ? "HEAD → 暂存区" : "暂存区 → 工作区"} · {diff.editable
        ? diff.staged ? "撤销暂存会保留工作文件" : "还原会先在 VM 备份原文件，再修改工作区" + (native ? "" : "并同步到宿主机")
        : "仅普通文本修改支持分块，请按文件操作"}</p>
      <code>{sanitizeBrowserText(diff.header)}</code>
      <section style={{ maxHeight: "38vh", overflow: "auto" }}>
        {diff.hunks.map(({ id, patch }) => {
          const args = { path: diff.path, staged: diff.staged, id };
          const text = sanitizeBrowserText(patch);
          return <section key={id}>
            <pre style={{ font: "12px/1.6 var(--font-mono)", overflowX: "auto" }}>
              {text.split("\n").map((line, i) => <div key={i} style={{
                color: line.startsWith("+") ? "var(--green)" : line.startsWith("-") ? "var(--rose)" :
                  line.startsWith("@@") ? "var(--sky)" : "inherit",
              }}>{line}</div>)}
            </pre>
            {diff.editable && text === patch && <footer>
              <button onClick={() => send(diff.staged ? "unstage" : "stage", args)}>
                {diff.staged ? "撤销暂存此块" : "暂存此块"}
              </button>
              {!diff.staged && restore(id, "restore", "还原此块", args)}
            </footer>}
          </section>;
        })}
      </section>
    </>}
    <div className="vm-branch-row"><button onClick={() => send("backups")}>查看还原备份</button></div>
    {result && "backups" in result && <>
      <p>{result.backups.length ? "仅当分支、提交和还原后的文件内容均未改变时可撤销。" : "暂无还原备份"}</p>
      {result.backups.map(({ path, id, time }) => <div className="vm-branch-row" key={id}>
        <span>{path} · {new Date(time * 1000).toLocaleString()}</span>
        {restore(id, "recover", "撤销还原", { id })}
      </div>)}
    </>}
  </details>;
}
