/**
 * Tool input formatting — renders a tool's `input` object as a readable
 * key: value tree for the chat view's Command pane and the ledger's
 * input detail. Values keep their real `\n` newlines (the surrounding
 * `<pre>` uses `white-space: pre-wrap`), nesting adds 2-space indent,
 * and array items get a `- ` prefix. Structure bombs (deep or huge)
 * fall back to plain pretty-printed JSON.
 */

/** Max nesting depth before falling back to JSON. */
const MAX_DEPTH = 8;
/** Max characters of tree output before falling back to JSON. */
const MAX_CHARS = 20_000;
/** Soft cap for a single primitive value (suffix ellipsis). */
const VALUE_MAX_CHARS = 4_000;

function formatPrimitive(value: string | number | boolean | null): string {
  if (typeof value === "string") {
    return value.length > VALUE_MAX_CHARS ? value.slice(0, VALUE_MAX_CHARS) + "…" : value;
  }
  return String(value);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function formatValue(value: unknown, depth: number, lines: string[], indent: string): void {
  if (isPlainObject(value)) {
    const keys = Object.keys(value);
    if (keys.length === 0) {
      lines.push(`${indent}{}`);
      return;
    }
    for (const key of keys) {
      formatEntry(key, value[key], depth, lines, indent);
    }
    return;
  }
  if (Array.isArray(value)) {
    if (value.length === 0) {
      lines.push(`${indent}[]`);
      return;
    }
    for (const item of value) {
      if (isPlainObject(item)) {
        // Object array items: `- key: value` with nested entries below.
        const keys = Object.keys(item);
        if (keys.length === 0) {
          lines.push(`${indent}- {}`);
          continue;
        }
        const [first, ...rest] = keys;
        formatEntry(first, item[first], depth, lines, `${indent}- `);
        for (const key of rest) {
          formatEntry(key, item[key], depth, lines, `${indent}  `);
        }
      } else if (Array.isArray(item)) {
        lines.push(`${indent}-`);
        formatValue(item, depth + 1, lines, `${indent}  `);
      } else {
        lines.push(`${indent}- ${formatPrimitive(item as string | number | boolean | null)}`);
      }
    }
    return;
  }
  lines.push(`${indent}${formatPrimitive(value as string | number | boolean | null)}`);
}

function formatEntry(key: string, value: unknown, depth: number, lines: string[], indent: string): void {
  if (depth >= MAX_DEPTH) {
    lines.push(`${indent}${key}: ${fallback(value)}`);
    return;
  }
  if (isPlainObject(value)) {
    const keys = Object.keys(value);
    if (keys.length === 0) {
      lines.push(`${indent}${key}: {}`);
      return;
    }
    lines.push(`${indent}${key}:`);
    for (const childKey of keys) {
      formatEntry(childKey, value[childKey], depth + 1, lines, `${indent}  `);
    }
    return;
  }
  if (Array.isArray(value)) {
    if (value.length === 0) {
      lines.push(`${indent}${key}: []`);
      return;
    }
    lines.push(`${indent}${key}:`);
    formatValue(value, depth + 1, lines, `${indent}  `);
    return;
  }
  lines.push(`${indent}${key}: ${formatPrimitive(value as string | number | boolean | null)}`);
}

function fallback(value: unknown): string {
  try {
    return JSON.stringify(value) ?? "null";
  } catch {
    return "[unserializable]";
  }
}

/** Format a tool input object as a `key: value` tree.
 * Non-objects (and oversized results) fall back to pretty JSON. */
export function formatToolInput(input: unknown): string {
  if (input === undefined || input === null) return "{}";
  if (!isPlainObject(input)) {
    if (typeof input === "string") return input;
    return fallback(input);
  }
  if (Object.keys(input).length === 0) return "{}";
  const lines: string[] = [];
  formatValue(input, 0, lines, "");
  const result = lines.join("\n");
  return result.length > MAX_CHARS ? fallback(input) : result;
}
