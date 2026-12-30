import type { ChatMessage } from "./types";

/** A bounded, UI-safe description of one file changed by the agent. */
export interface FileChangeSummary {
  path: string;
  additions: number | null;
  deletions: number | null;
  /** Unified-style lines used by the review panel. */
  patch: string[];
  /** Write/hash-line edits cannot know the previous file contents from the tool input. */
  approximate: boolean;
  truncated: boolean;
}

const MAX_PATCH_LINES_PER_TOOL = 240;
const MAX_PATCH_LINES_PER_FILE = 720;
const MAX_PATH_LENGTH = 1_000;

function objectInput(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? value as Record<string, unknown>
    : null;
}

function stringField(input: Record<string, unknown>, ...keys: string[]): string {
  for (const key of keys) {
    if (typeof input[key] === "string") return input[key] as string;
  }
  return "";
}

function lineCount(value: string): number {
  return textLines(value).length;
}

interface LineDiff {
  additions: number;
  deletions: number;
  lines: string[];
}

/**
 * Edit sends a replacement block, which often contains unchanged context.
 * Trim the common prefix/suffix so the review shows the actual replacement
 * instead of counting every context line as a deletion and an addition.
 */
function lineDiff(oldText: string, newText: string): LineDiff {
  const oldLines = textLines(oldText);
  const newLines = textLines(newText);
  const oldLength = oldText ? oldLines.length : 0;
  const newLength = newText ? newLines.length : 0;
  const lines: string[] = [];
  let additions = 0;
  let deletions = 0;
  // LCS keeps unchanged lines as context and makes the counts close to a real
  // diff, while the bound prevents a large Write/Edit from blocking the UI.
  if (oldLength * newLength <= 90_000) {
    const table = Array.from({ length: oldLength + 1 }, () => new Uint32Array(newLength + 1));
    for (let i = oldLength - 1; i >= 0; i--) {
      for (let j = newLength - 1; j >= 0; j--) {
        table[i][j] = oldLines[i] === newLines[j]
          ? table[i + 1][j + 1] + 1
          : Math.max(table[i + 1][j], table[i][j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    while (i < oldLength || j < newLength) {
      if (i < oldLength && j < newLength && oldLines[i] === newLines[j]) {
        lines.push(`  ${oldLines[i]}`);
        i++;
        j++;
      } else if (j < newLength && (i >= oldLength || table[i][j + 1] > table[i + 1][j])) {
        lines.push(`+ ${newLines[j++]}`);
        additions++;
      } else {
        lines.push(`- ${oldLines[i++]}`);
        deletions++;
      }
    }
  } else {
    for (const line of oldLines) { lines.push(`- ${line}`); deletions++; }
    for (const line of newLines) { lines.push(`+ ${line}`); additions++; }
  }
  const truncated = lines.length > MAX_PATCH_LINES_PER_TOOL;
  return {
    additions,
    deletions,
    lines: truncated ? [...lines.slice(0, MAX_PATCH_LINES_PER_TOOL), "… patch truncated …"] : lines,
  };
}

function textLines(value: string): string[] {
  if (!value) return [];
  const normalized = value.replace(/\r\n/g, "\n");
  return normalized.endsWith("\n")
    ? normalized.slice(0, -1).split("\n")
    : normalized.split("\n");
}

function normalizedPath(value: string, projectRoot = ""): string {
  const path = value.trim().replace(/\\/g, "/");
  if (!path) return "";
  const root = projectRoot.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  if (root && (path === root || path.startsWith(`${root}/`))) return path.slice(root.length + 1);
  // Workspace absolute paths are noisy in a review card. Keep the useful tail.
  const workspace = path.match(/(?:^|\/)workspace\/(.*)$/);
  return (workspace?.[1] || path).slice(0, MAX_PATH_LENGTH);
}

function occurrenceCount(content: string): number {
  const match = content.match(/\((\d+)\s+occurrences?\)/i);
  const count = match ? Number(match[1]) : 1;
  return Number.isSafeInteger(count) && count > 0 ? count : 1;
}

function mergeChange(target: FileChangeSummary, next: FileChangeSummary): FileChangeSummary {
  const room = Math.max(0, MAX_PATCH_LINES_PER_FILE - target.patch.length);
  return {
    ...target,
    additions: target.additions === null || next.additions === null ? null : target.additions + next.additions,
    deletions: target.deletions === null || next.deletions === null ? null : target.deletions + next.deletions,
    approximate: target.approximate || next.approximate,
    truncated: target.truncated || next.truncated || next.patch.length > room,
    patch: [...target.patch, ...next.patch.slice(0, room)],
  };
}

/** Extracts only completed successful file-writing tools from a turn. */
export function collectFileChanges(messages: ChatMessage[], projectRoot = ""): FileChangeSummary[] {
  const byPath = new Map<string, FileChangeSummary>();
  for (const message of messages) {
    if (message.role !== "tool" || message.streaming || message.toolOk !== true) continue;
    const name = message.toolName || "";
    if (name !== "Edit" && name !== "Write" && name !== "NotebookEdit") continue;
    const input = objectInput(message.toolInput);
    if (!input) continue;
    const path = normalizedPath(stringField(input, "file_path", "notebook_path", "path"), projectRoot);
    if (!path) continue;

    let change: FileChangeSummary;
    if (name === "Edit") {
      const oldText = stringField(input, "old_string", "oldString");
      const newText = stringField(input, "new_string", "newString", "new_source");
      const multiplier = input.replace_all === true ? occurrenceCount(message.content) : 1;
      const diff = lineDiff(oldText, newText);
      change = {
        path,
        additions: diff.additions * multiplier,
        deletions: diff.deletions * multiplier,
        patch: diff.lines,
        approximate: !oldText || input.hash_line !== undefined || input.replace_all === true,
        truncated: diff.lines.some((line) => line.includes("patch truncated")),
      };
    } else {
      const content = stringField(input, "content", "new_source");
      change = {
        path,
        additions: content ? lineCount(content) : null,
        // Write can overwrite an existing file. Without the old snapshot the
        // deleted-line count is intentionally unknown instead of pretending it
        // is zero.
        deletions: null,
        patch: content ? lineDiff("", content).lines : [],
        approximate: true,
        truncated: false,
      };
    }
    const previous = byPath.get(path);
    byPath.set(path, previous ? mergeChange(previous, change) : change);
  }
  return [...byPath.values()];
}

export function changeTotals(changes: FileChangeSummary[]): { additions: number | null; deletions: number | null } {
  return changes.reduce(
    (total, change) => ({
      additions: total.additions === null || change.additions === null ? null : total.additions + change.additions,
      deletions: total.deletions === null || change.deletions === null ? null : total.deletions + change.deletions,
    }),
    { additions: 0 as number | null, deletions: 0 as number | null },
  );
}

