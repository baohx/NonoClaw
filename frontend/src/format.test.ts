import { formatToolInput } from "./format.ts";

function check(value: boolean, message: string): void { if (!value) throw new Error(`format invariant failed: ${message}`); }

// Flat object: key: value lines, \n in values stays real (pre-wrap renders it).
const flat = formatToolInput({ command: "echo a\n echo b", timeout: 30 });
check(flat === "command: echo a\n echo b\ntimeout: 30", `flat object tree, got: ${JSON.stringify(flat)}`);
check(flat.includes("\n echo b"), "value \\n must survive as a real newline");

// Nested objects indent 2 spaces per level.
const nested = formatToolInput({ file_path: "a.ts", edits: { old: "x", new: "y" } });
check(nested === "file_path: a.ts\nedits:\n  old: x\n  new: y", `nested object indent, got: ${JSON.stringify(nested)}`);

// Arrays: "- " items; object items inline their first key after the dash.
const arr = formatToolInput({ paths: ["/a", "/b"], notes: [{ tag: "one", weight: 1 }, { tag: "two", weight: 2 }] });
check(arr === "paths:\n  - /a\n  - /b\nnotes:\n  - tag: one\n    weight: 1\n  - tag: two\n    weight: 2", `array tree, got: ${JSON.stringify(arr)}`);

// Empty containers collapse inline.
check(formatToolInput({}) === "{}", "empty object");
check(formatToolInput({ args: [], opts: {} }) === "args: []\nopts: {}", "empty array/object inline");

// Falsy primitives render as values.
check(formatToolInput({ ok: false, n: 0, s: "" }) === "ok: false\nn: 0\ns: ", "primitives incl. falsy");

// Non-object inputs fall back: strings pass through, other scalars JSON.
check(formatToolInput("raw\nstring") === "raw\nstring", "top-level string passthrough");
check(formatToolInput(42) === "42", "top-level number");
check(formatToolInput(null) === "{}", "null -> {}");
check(formatToolInput(undefined) === "{}", "undefined -> {}");

// Depth guard: 8 levels of nesting still tree, deeper entries JSON-encode inline.
let deep: Record<string, unknown> = { leaf: "value" };
for (let i = 0; i < 20; i++) deep = { level: deep };
const deepOut = formatToolInput(deep);
check(deepOut.split("\n").every((line) => !line.startsWith(" ".repeat(2 * 10))), "depth beyond MAX_DEPTH collapses to JSON, no runaway indent");

// Long values get ellipsized; oversized total falls back to compact JSON.
const longVal = "x".repeat(5_000);
check(formatToolInput({ blob: longVal }).includes("…"), "value over VALUE_MAX_CHARS is ellipsized");
const huge: Record<string, unknown> = {};
for (let i = 0; i < 3_000; i++) huge[`k${i}`] = longVal;
const hugeOut = formatToolInput(huge);
check(!hugeOut.includes("\nk"), "oversized tree falls back to one-line JSON");

// Circular structure doesn't throw; falls back gracefully.
const circular: Record<string, unknown> = { name: "self" };
circular.self = circular;
check(typeof formatToolInput(circular) === "string", "circular input does not throw");

console.log("format.test.ts — all checks passed");
