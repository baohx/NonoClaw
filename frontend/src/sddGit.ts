import type { GitAction, GitResult } from "./types";

const labels = { branch: "分支", commit: "提交", push: "推送", merge: "合并", pr: "PR", merged: "已合并 PR" };
export type GitLink = { kind: keyof typeof labels; ref: string };

export function gitLink(action: GitAction, result: GitResult): GitLink | undefined {
  const v = result.view;
  if (!result.ok || !v) return;
  switch (action.kind) {
    case "create":
    case "init":
      return { kind: "branch", ref: v.branch };
    case "commit":
      return { kind: "commit", ref: `${v.branch} · ${v.head}` };
    case "publish":
    case "push":
      return { kind: "push", ref: `${action.branch} · ${action.sha}` };
    case "merge":
      return { kind: "merge", ref: `${action.target} → ${v.branch} · ${v.head}` };
    case "advanced": {
      if (action.op !== "github_create" && action.op !== "github_merge") return;
      const data = v.extra?.github as { repo?: string; pr?: { number: number } } | undefined;
      const number = action.op === "github_create" ? data?.pr?.number : action.args?.number;
      if (!data?.repo || !/^[\w.-]+\/[\w.-]+$/.test(data.repo) || !Number.isSafeInteger(number)) return;
      return { kind: action.op === "github_create" ? "pr" : "merged", ref: `https://github.com/${data.repo}/pull/${number}` };
    }
  }
}

const key = (cwd: string, id: string, title: string) => "nonoclaw.sdd.git:" + JSON.stringify([cwd, id, title]);

export function gitLinks(cwd: string, id: string, title: string): GitLink[] {
  const raw = localStorage.getItem(key(cwd, id, title));
  if (!raw) return [];
  const rows = JSON.parse(raw);
  if (!Array.isArray(rows) || !rows.every(row => row && Object.prototype.hasOwnProperty.call(labels, row.kind)
      && typeof row.ref === "string" && !/[\r\n`]/.test(row.ref))) throw new Error("Git 记录格式错误");
  return rows;
}

export function recordGit(cwd: string, id: string, title: string, link: GitLink) {
  const rows = gitLinks(cwd, id, title);
  const ref = link.ref.replace(/[\r\n`]/g, "_");
  if (!rows.some(row => row.kind === link.kind && row.ref === ref)) {
    rows.push({kind: link.kind, ref});
    localStorage.setItem(key(cwd, id, title), JSON.stringify(rows));
  }
}

export function gitArchive(cwd: string, id: string, title: string) {
  try {
    const links = gitLinks(cwd, id, title);
    if (links.length) return "## Git · " + id + "\n\n" +
      links.map(({kind, ref}) => `- ${labels[kind]} \`${ref}\``).join("\n");
  } catch {
    // A disabled browser store must not prevent manual acceptance.
  }
}

export function clearGit(cwd: string, id: string, title: string) {
  localStorage.removeItem(key(cwd, id, title));
}
