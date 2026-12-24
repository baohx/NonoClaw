import { applicable, incoming, readPreview } from "./incoming.ts";

function check(ok: boolean, message: string) {
  if (!ok) throw new Error(message);
}

const mixed = {
  token: "reviewed", files: ["safe"], summary: "", commits: [], conflicts: ["other"], diff: "+line", canApply: true,
};
const preview = readPreview(JSON.stringify(mixed));
if (!preview) throw new Error("valid preview rejected");
check(applicable(preview, "changes"), "host edits may apply a safe subset");
check(!applicable({ ...preview, files: [] }, "changes"), "empty safe subset");
for (const source of ["rollback", "commits", "remote"] as const) {
  check(!applicable(preview, source), "partial application forbidden for " + source);
}
check(!applicable({ ...preview, conflicts: [], token: "" }, "remote"), "missing token");
check(!applicable({ ...preview, conflicts: [], canApply: false }, "remote"), "backend veto");
check(!readPreview(JSON.stringify({ ...mixed, conflicts: [null] })), "invalid conflict field");
check(!readPreview("unavailable"), "non-JSON preview");

const remote = "https://github.com/user/project";
const first = incoming({ remote, version: "v1" }, "remote");
const apply = incoming({ remote, version: "v2" }, "remote", preview.token);
check(first.expected === "" && first.remote === remote, "preview requires the checked origin");
check(apply.expected === preview.token && apply.version === "v2" && apply.remote === remote, "apply binds refreshed view");
check(!("remote" in incoming({ remote, version: "v1" }, "changes")), "local import needs no GitHub session");
console.log("incoming Git checks passed");

const diverged = readPreview(JSON.stringify({
  token: "t", summary: "远端领先 2 个提交，本地领先 1 个提交",
  files: ["README.md"], conflicts: ["分支已分叉"], commits: ["abc update"],
  diff: "diff", canApply: false, diverged: true, localAhead: 1, remoteAhead: 2,
}));
check(!!diverged?.diverged && diverged.localAhead === 1 && diverged.remoteAhead === 2,
  "diverged preview metadata should survive parsing");
check(!applicable(diverged!, "remote"), "diverged remote preview must not auto-apply");
check(readPreview(JSON.stringify({...diverged, diverged: "yes"})) === null,
  "invalid divergence metadata must be rejected");
