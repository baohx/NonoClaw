const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const os = require("node:os");
const test = require("node:test");
const { read, save } = require("./preferences/storage.cjs");

test("settings creates a private file and refuses stale revisions", t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "nono-settings-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const file = path.join(root, "config", "settings.json");
  const initial = read(file);
  assert.equal(initial.text, "{}");
  const revision = save(file, '{"model":"test"}', initial.revision);
  assert.equal(read(file).revision, revision);
  if (process.platform !== "win32")
    assert.equal(fs.statSync(file).mode & 0o777, 0o600);
  fs.writeFileSync(file, '{"model":"external"}');
  assert.throws(() => save(file, "{}", revision), /磁盘配置已变化/);
  assert.equal(JSON.parse(read(file).text).model, "external");
  assert.deepEqual(fs.readdirSync(path.dirname(file)), ["settings.json"]);
});
