const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const temp = require("temp").track();

test("Windows installer temp directories support both cleanup APIs", async () => {
  const syncDir = temp.mkdirSync("nonoclaw-");
  fs.writeFileSync(path.join(syncDir, "artifact"), "test");
  temp.cleanupSync();
  assert.equal(fs.existsSync(syncDir), false);

  const asyncDir = await temp.mkdir("nonoclaw-");
  fs.mkdirSync(path.join(asyncDir, "nested"));
  await temp.cleanup();
  assert.equal(fs.existsSync(asyncDir), false);
});
