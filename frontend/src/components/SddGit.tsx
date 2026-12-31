import { useState } from "react";
import type { SddView } from "../sdd";
import { clearGit, gitArchive, gitLink, recordGit } from "../sddGit";
import VmGitManager, { type VmGitProps } from "./VmGitManager";

export { gitArchive };
export type SddGitProps = VmGitProps & { cwd: string };

export function SddGit({cwd, item, acceptance, onRefresh, onAction, ...props}: SddGitProps & {
  acceptance: string;
  item: SddView["items"][number];
  onRefresh: () => void;
}) {
  const [warning, setWarning] = useState("");
  const archived = acceptance.lastIndexOf("## Git · " + item.id);
  const cached = gitArchive(cwd, item.id, item.title);
  const archive = item.stage === "completed" && archived >= 0 ? acceptance.slice(archived) : cached;
  const clear = () => {
    if (!window.confirm("清除本机缓存的 Git 关联？已归档的记录和 Git 历史不受影响。")) return;
    clearGit(cwd, item.id, item.title);
    onRefresh();
  };
  return <>
    {item.stage !== "completed" && <VmGitManager {...props} sdd={{id:item.id, title:item.title, onRefresh}} onAction={async action => {
      const result = await onAction(action);
      const link = gitLink(action, result);
      if (result.cwd === cwd && link) {
        try { recordGit(cwd, item.id, item.title, link); }
        catch { setWarning("本机无法保存 Git 记录，请手动补入验收记录。"); }
      }
      return result;
    }} />}
    {warning && <span role="alert">{warning}</span>}
    {archive && <details style={{maxHeight:120, overflow:"auto"}}>
      <summary>Git 记录 · {archive.trim().split("\n").length - 2}</summary>
      <small>{archived >= 0 ? "已写入验收记录。" : "本机缓存，归档时写入验收记录。"}</small>
      {cached && <button onClick={clear}>清除本机缓存</button>}
      <pre style={{whiteSpace:"pre-wrap",overflowWrap:"anywhere"}}>{archive}</pre>
    </details>}
  </>;
}
