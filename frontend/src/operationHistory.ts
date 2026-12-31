import type { OperationState, OperationStatus } from "./types";
import { sanitizeBrowserText } from "./security";

export const OPERATION_HISTORY_STORAGE_KEY = "nonoclaw:operation-history:v1";
// Keep several pages locally so the server's paged history remains useful
// after a reconnect. The operation center still renders only its compact top
// window, while older pages can be merged without evicting them immediately.
export const MAX_OPERATION_HISTORY = 120;

type PersistedOperation = Pick<OperationState, "id" | "kind" | "status" | "label" | "startedAt" | "updatedAt">;

const statuses = new Set<OperationStatus>(["active", "waiting", "cancelling", "success", "failure", "info"]);
const kinds = new Set<OperationState["kind"]>(["run", "tool", "project_sync", "vm", "git"]);
const unixPath = /(?:^|\s)(\/[^\s,;]+|[A-Za-z]:[\\/][^\s,;]+)/g;

function auditLabel(label: string): string {
  return sanitizeBrowserText(label)
    .replace(unixPath, " [PATH]")
    .replace(/\b(?:sk|ghp|github_pat)_[A-Za-z0-9_-]+\b/gi, "[REDACTED]")
    .trim()
    .slice(0, 200);
}

function storage(): Storage | null {
  try {
    return typeof globalThis.localStorage === "undefined" ? null : globalThis.localStorage;
  } catch {
    return null;
  }
}

function isPersistedOperation(value: unknown): value is PersistedOperation {
  if (!value || typeof value !== "object") return false;
  const item = value as Record<string, unknown>;
  return typeof item.id === "string" && item.id.length > 0 && item.id.length <= 160
    && typeof item.label === "string" && item.label.length > 0 && item.label.length <= 200
    && kinds.has(item.kind as OperationState["kind"])
    && statuses.has(item.status as OperationStatus)
    && Number.isFinite(item.startedAt) && Number.isFinite(item.updatedAt);
}

function toState(item: PersistedOperation): OperationState {
  const interrupted = item.status === "active" || item.status === "waiting" || item.status === "cancelling";
  return {
    id: item.id,
    kind: item.kind,
    status: interrupted ? "info" : item.status,
    label: interrupted ? "上次操作未确认" : auditLabel(item.label),
    detail: interrupted ? "应用关闭或连接中断时没有收到最终结果" : undefined,
    startedAt: item.startedAt,
    updatedAt: item.updatedAt,
  };
}

export function isTerminalOperation(status: OperationStatus): boolean {
  return status === "success" || status === "failure" || status === "info";
}

export function loadOperationHistory(): OperationState[] {
  const store = storage();
  if (!store) return [];
  try {
    const raw = store.getItem(OPERATION_HISTORY_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(isPersistedOperation).slice(0, MAX_OPERATION_HISTORY).map(toState);
  } catch {
    return [];
  }
}

export function persistOperationHistory(history: OperationState[]): void {
  const store = storage();
  if (!store) return;
  try {
    const records: PersistedOperation[] = history.slice(0, MAX_OPERATION_HISTORY).map((item) => ({
      id: item.id.replace(/[^A-Za-z0-9_.:-]/g, "_").slice(0, 160),
      kind: item.kind,
      status: item.status,
      label: auditLabel(item.label),
      startedAt: item.startedAt,
      updatedAt: item.updatedAt,
    }));
    store.setItem(OPERATION_HISTORY_STORAGE_KEY, JSON.stringify(records));
  } catch {
    // Storage is optional. Private browsing and quota limits must not affect runs.
  }
}

export function clearOperationHistory(): void {
  const store = storage();
  if (!store) return;
  try { store.removeItem(OPERATION_HISTORY_STORAGE_KEY); } catch {}
}

