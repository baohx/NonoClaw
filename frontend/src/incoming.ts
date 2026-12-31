import type { GitAction, GitView } from "./types";

type Incoming = Extract<GitAction, { kind: "incoming" }>;
export type Source = Incoming["source"];
export interface IncomingPreview {
  token: string;
  summary: string;
  files: string[];
  conflicts: string[];
  diff: string;
  commits: string[];
  canApply: boolean;
  diverged?: boolean;
  localAhead?: number;
  remoteAhead?: number;
}

export function readPreview(raw?: string): IncomingPreview | null {
  if (!raw) return null;
  try {
    const p = JSON.parse(raw);
    if (typeof p?.token === "string" && typeof p.summary === "string" &&
        typeof p.diff === "string" && typeof p.canApply === "boolean" &&
        [p.files, p.conflicts, p.commits].every(list => Array.isArray(list) && list.every(s => typeof s === "string")) &&
        (p.diverged === undefined || typeof p.diverged === "boolean") &&
        (p.localAhead === undefined || Number.isSafeInteger(p.localAhead)) &&
        (p.remoteAhead === undefined || Number.isSafeInteger(p.remoteAhead))) return p;
  } catch {}
  return null;
}

export function applicable(p: IncomingPreview, source: Source) {
  const safeSubset = source === "changes" && p.files.length > 0;
  return p.canApply && (!p.conflicts.length || safeSubset) && !!p.token;
}

export function incoming(view: Pick<GitView, "remote" | "version">, source: Source, expected = ""): Incoming {
  const action = { kind: "incoming", source, expected, version: view.version } as const;
  return source === "remote" ? { ...action, remote: view.remote } : action;
}
