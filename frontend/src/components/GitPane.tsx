import { useMemo, useState } from "react";
import VmGitManager from "./VmGitManager";
import type { CommitInfo, GitInfo, GitAction, GitResult } from "../types";

export function gitSource(git: GitInfo) {
  return git.source === "vm" ? "VM" : git.source === "host" ? "宿主机" : "来源未知";
}

export function gitStatus(git: GitInfo) {
  if (git.state === "no_repo") return "当前目录没有 Git 仓库";
  if (git.state !== "ready") return "Git 状态不可用，请刷新重试";
  return `${git.branch ?? "HEAD"} · ${git.is_empty ? "尚无提交" : git.head?.slice(0, 8) ?? "—"}`;
}

interface Props {
  native: boolean;
  hostImport: boolean;
  remoteCheck?: { checking: boolean; error?: string };
  git: GitInfo | null;
  onAction: (action: GitAction) => Promise<GitResult>;
  onRefresh: () => void;
  onShow: (sha: string) => void;
  collapsed?: boolean;
  onToggleCollapsed?: () => void;
}

export default function GitPane({ git, native, hostImport, remoteCheck, onAction, onRefresh, onShow, collapsed, onToggleCollapsed }: Props) {
  const [q, setQ] = useState("");
  const filtered = useMemo(() => {
    if (!git) return [];
    const needle = q.trim().toLowerCase();
    const all = git.recent_commits;
    if (!needle) return all;
    return all.filter(
      (c) =>
        c.sha.toLowerCase().includes(needle) ||
        c.author.toLowerCase().includes(needle) ||
        c.subject.toLowerCase().includes(needle)
    );
  }, [git, q]);

  const dirty = git?.state === "ready" ? git.staged + git.modified + git.untracked + git.conflicts : 0;

  return (
    <div className="gitpane">
      <div className="gitpane__head">
        <button
          className="gitpane__head-toggle"
          onClick={onToggleCollapsed}
          aria-expanded={!collapsed}
          title={collapsed ? "Expand git" : "Collapse git"}
        >
          <span className="gitpane__head-caret">{collapsed ? "▸" : "▾"}</span>
          <span className="gitpane__title">git{git && ` · ${gitSource(git)}`}</span>
          {dirty > 0 && <span className="gitpane__dirty-dot" title={`${dirty} uncommitted change${dirty === 1 ? "" : "s"}`} />}
        </button>
        {git?.source === "vm" && ["localhost", "127.0.0.1", "[::1]"].includes(window.location.hostname) && (remoteCheck?.checking
          ? <span role="status" className="git-none">检查远端…</span>
          : <VmGitManager hostImport={hostImport} git={git} native={native} onAction={onAction} />)}
        <button className="iconbtn" onClick={onRefresh} title="Refresh status">
          ↻
        </button>
      </div>
      {!collapsed && (
      <div className="gitpane__body">
        {git?.state !== "ready" && <div className="git-none" role="status">{git ? gitStatus(git) : "正在读取仓库…"}</div>}

        {git?.state === "ready" && (
          <>
            {remoteCheck?.error && <div className="git-none" role="status" title={remoteCheck.error}>打开项目时未能检查远端，请在管理中重试。</div>}
            <div className="git-branch">
              ⎇ {git.branch ?? "HEAD"}
              {git.user ? <span style={{ color: "var(--faint)" }}> · {git.user}</span> : null}
            </div>

            {(git.ahead > 0 || git.behind > 0) && (
              <div style={{ display: "flex", gap: 12, marginTop: 7, fontFamily: "var(--font-mono)", fontSize: 11, color: "var(--muted)" }}>
                {git.ahead > 0 && <span>↑ {git.ahead} ahead</span>}
                {git.behind > 0 && <span>↓ {git.behind} behind</span>}
              </div>
            )}

            <div className="git-none" title={git.head ?? undefined}>
              {git.is_empty ? "尚无提交" : git.head?.slice(0, 8)}
              {" · "}{git.upstream ?? "未设置上游"}
            </div>

            <GitDots git={git} />

            {!git.is_empty && (
              <>
                <input
                  className="git-filter"
                  value={q}
                  onChange={(e) => setQ(e.target.value)}
                  placeholder={`filter ${git.recent_commits.length} commits (sha · author · msg)`}
                />
                <div className="git-commits">
                  {filtered.length === 0 ? (
                    <div className="git-none">no matches</div>
                  ) : (
                    filtered
                      .slice(0, q.trim() ? 60 : 12)
                      .map((c) => (
                        <CommitLine key={c.sha} c={c} onShow={onShow} />
                      ))
                  )}
                </div>
                <div className="git-none" style={{ marginTop: 4 }}>click a commit to view its patch</div>
              </>
            )}
          </>
        )}
      </div>
      )}
    </div>
  );
}

function GitDots({ git }: { git: GitInfo }) {
  const rows: { cls: string; label: string; n: number }[] = [
    { cls: "staged", label: "staged", n: git.staged },
    { cls: "modified", label: "modified", n: git.modified },
    { cls: "untracked", label: "untracked", n: git.untracked },
    { cls: "conflict", label: "conflict", n: git.conflicts },
  ];
  const shown = rows.filter((r) => r.n > 0);
  if (shown.length === 0) {
    return <div className="git-none" style={{ marginTop: 8 }}>clean working tree</div>;
  }
  return (
    <div className="git-dots">
      {shown.map((r) => (
        <span key={r.cls} className="git-dot">
          <span className={`pip ${r.cls}`} />
          <b>{r.n}</b> {r.label}
        </span>
      ))}
    </div>
  );
}

function CommitLine({ c, onShow }: { c: CommitInfo; onShow: (sha: string) => void }) {
  return (
    <button className="git-commit--btn" onClick={() => onShow(c.sha)} title={`git show ${c.sha}`}>
      <span className="sha">{c.sha.slice(0, 8)}</span> <span className="git-commit__subj">{c.subject}</span>
      <span className="git-commit__meta"> · {c.author} · {c.date}</span>
    </button>
  );
}
