import { clearGit, gitArchive, gitLink, recordGit } from "./sddGit.ts";
import type { GitResult } from "./types";

function check(value: unknown) {
  if (!value) throw new Error("SDD Git invariant failed");
}

const map = new Map<string,string>();
Object.defineProperty(globalThis, "localStorage", {value:{
  getItem: (k:string) => map.get(k),
  setItem: (k:string,v:string) => map.set(k,v),
  removeItem: (k:string) => map.delete(k),
}});
const view = {branch:"feature/F001", head:"abcd", extra:{github:{repo:"test/demo",pr:{number:17}}}};
const result: GitResult = {type:"git_result", message:"ok", cwd:"/repo",ok:true,view:{...view, refs:{}, distance:null, version:"v",remote:"",files:[],name:"",email:""}};
const commit = {kind:"commit", version:"v",name:"Dev",email:"dev@example.org",message:"test"} as const;
check(!gitLink(commit,{...result,ok:false}));
check(!gitLink(commit,{...result,view:null}));
check(!gitLink({kind:"inspect"},result));
const item = ["/repo","F001","demo"] as const;
for (const action of [
  {kind:"create",version:"v",target:view.branch}, commit, commit,
  {kind:"push",version:"v",remote:"test",branch:view.branch,sha:view.head},
  {kind:"advanced",version:"v",op:"github_create"},
  {kind:"advanced",version:"v",op:"github_merge",args:{number:17}},
  {kind:"merge",version:"v",target:"refs/heads/demo",name:"Dev",email:"dev@example.org"},
] as const) {
  const link = gitLink(action,result);
  if (!link) throw new Error(action.kind);
  recordGit(...item,link);
}
const archive = gitArchive(...item);
check(archive?.startsWith("## Git · F001"));
check(archive?.includes("已合并 PR `https://github.com/test/demo/pull/17`"));
check(archive?.split("\n").length === 8);
check(!gitArchive("/other","F001","demo"));
check(!gitArchive("/repo","F002","demo"));
check(!gitArchive("/repo","F001","other"));
clearGit(...item);
check(!gitArchive(...item));
