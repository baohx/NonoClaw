import assert from "node:assert/strict";
import { changeTotals, collectFileChanges } from "./changeSummary.ts";

function tool(name: string, input: unknown, ok = true) {
  return {
    id: `tool-${name}`,
    role: "tool" as const,
    content: ok ? "Successfully edited file" : "failed",
    toolName: name,
    toolInput: input,
    toolOk: ok,
    streaming: false,
  };
}

const changes = collectFileChanges([
  tool("Read", { file_path: "src/a.ts" }),
  tool("Edit", { file_path: "src/a.ts", old_string: "one\ntwo", new_string: "ONE\ntwo\nthree" }),
  tool("Edit", { file_path: "src/a.ts", old_string: "old", new_string: "new" }),
  tool("Write", { file_path: "src/new.ts", content: "a\nb\n" }),
  tool("Edit", { file_path: "src/failed.ts", old_string: "a", new_string: "b" }, false),
]);

assert.deepEqual(changes.map((change) => change.path), ["src/a.ts", "src/new.ts"]);
assert.deepEqual(changeTotals(changes), { additions: 5, deletions: null });
assert.equal(changes[0].approximate, false);
assert.equal(changes[0].patch.some((line) => line === "+ three"), true);
assert.equal(changes[1].approximate, true);
assert.equal(changes[1].additions, 2);
assert.equal(changes[1].deletions, null);

const contextOnly = collectFileChanges([tool("Edit", {
  file_path: "src/context.css",
  old_string: ".a { color: red; }\n.b { color: blue; }",
  new_string: ".a { color: red; }\n.b { color: green; }",
})]);
assert.deepEqual(contextOnly[0] && {
  additions: contextOnly[0].additions,
  deletions: contextOnly[0].deletions,
}, { additions: 1, deletions: 1 });
assert.equal(contextOnly[0]?.patch.filter((line) => line.startsWith("+ ")).length, 1);

console.log("change summary tests passed");

