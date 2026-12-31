import assert from "node:assert/strict";
import { parseGitRemote } from "./gitRemote.ts";

const cases: [string, string | null][] = [
  ["https://github.com/baohx/NonoClaw.git", "github"],
  ["git@github.com:baohx/NonoClaw.git", "github"],
  ["https://gitlab.com/group/subgroup/project.git", "gitlab"],
  ["git@gitlab.example.com:group/project.git", "gitlab"],
  ["https://origin.cursor.com/baohx/project.git", "cursor"],
  ["ssh://git@git.example.com/team/project.git", "generic"],
  ["https://user:secret@github.com/baohx/project.git", null],
  ["https://github.com/baohx/project.git?token=secret", null],
  ["git@github.com.evil:baohx/project.git", null],
];
for (const [url, expected] of cases) assert.equal(parseGitRemote(url), expected, url);
console.log("git remote validation tests passed");
