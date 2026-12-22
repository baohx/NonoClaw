import { useState } from "react";
import type { GitAction, GitPublishPreview, GitView } from "../types";

type Props = {
  view?: GitView | null;
  preview?: GitPublishPreview;
  requestedName: string;
  cancel: () => void;
  run: (action: GitAction) => Promise<void>;
};

export function VmGitPublish({ view, preview, requestedName, cancel, run }: Props) {
  const [name, setName] = useState(preview?.name ?? requestedName);
  const [description, setDescription] = useState("");
  const [isPrivate, setPrivate] = useState(true);

  function check() {
    if (!view) return run({ kind: "inspect" });
    return run({ kind: "publish_preview", version: view.version, name: view.remote ? "" : name.trim() });
  }

  const editable = !!view && !view.remote && (preview?.editable ?? true);
  const changed = editable && name.trim() !== preview?.name;
  const mode = preview?.state;
  const target = !changed && (mode !== "existing" || view?.remote) ? mode : null;
  const privateRepo = mode === "create" ? isPrivate : preview?.visibility === "private";
  const valid = /^[a-zA-Z0-9_.-]{1,100}$/.test(name.trim()) && !/(^\.{1,2}|\.git)$/i.test(name.trim());
  const canCheck = preview ? changed && valid : !editable || !name || valid;

  return <section className="vm-publish" aria-label="发布到 GitHub">
    <strong>发布到 GitHub</strong>
    {editable ? <div className="vm-publish-name">
      {preview && <bdi>{preview.owner} /</bdi>}
      <input aria-label="仓库名称" placeholder="仓库名称" maxLength={100}
        value={name} onChange={e => setName(e.target.value)} />
    </div> : view && <code>{preview ? preview.owner + "/" + preview.name : view.remote}</code>}
    {changed && !!name && !valid && <p className="vm-git-error">仓库名仅支持英文字母、数字、点、下划线和短横线，不能是 .、.. 或以 .git 结尾。</p>}
    {!changed && mode === "existing" && !view?.remote && <p>同名仓库已有提交。请换个名称再检查，或取消发布后手动绑定已有仓库。</p>}
    {target && preview && view && <>
      {target === "create" ? <>
        <input aria-label="仓库描述" placeholder="仓库描述（可选）" maxLength={350}
          value={description} onChange={e => setDescription(e.target.value)} />
        <div className="vm-publish-options" role="radiogroup" aria-label="仓库可见性">
          <label><input type="radio" name="visibility" checked={isPrivate} onChange={() => setPrivate(true)} />私有</label>
          <label><input type="radio" name="visibility" checked={!isPrivate} onChange={() => setPrivate(false)} />公开</label>
        </div>
      </> : target === "empty" ? <p>将推送到已有的{privateRepo ? "私有" : "公开"}空仓库，不会更改可见性。</p>
        : <p>将推送到已有的{privateRepo ? "私有" : "公开"}仓库的 origin/{view.branch}，不会强推。</p>}
      {!privateRepo && <p className="vm-git-error">目标是公开仓库，任何人都能查看代码和整个分支的提交历史。</p>}
      <details>
        <summary><bdi>{view.branch}</bdi> · <code>{view.head.slice(0, 10)}</code> · {preview.commits} 个提交 · {preview.fileCount} 个文件</summary>
        <div className="vm-git-files">
          {preview.files.map(path => <bdi key={path}>{path}</bdi>)}
        </div>
        {preview.fileCount > preview.files.length && <p>仅显示当前提交的前 {preview.files.length} 个文件。</p>}
      </details>
      <p>仅发布当前分支的已提交历史。{!view.remote && "将为 VM 仓库绑定 origin。"}未提交的改动不会上传。</p>
    </>}
    <footer>
      <button onClick={cancel}>取消</button>
      {target && preview && view
        ? <button className="primary" onClick={() => run({
            kind: "publish", mode: target, version: view.version, owner: preview.owner, name: preview.name,
            branch: view.branch, sha: view.head, private: privateRepo, repoId: preview.repoId,
            description: target === "create" ? description.trim() : "",
          })}>{target === "create" ? "创建仓库并推送" : "确认推送"}</button>
        : <button className="primary" disabled={!canCheck}
            onClick={check}>{view ? "重新检查" : "重新同步检查"}</button>}
    </footer>
  </section>;
}
