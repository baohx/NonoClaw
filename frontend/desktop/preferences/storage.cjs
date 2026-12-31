const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");

function read(file) {
  let text;
  try {
    if (!fs.lstatSync(file).isFile())
      throw Error("配置必须是普通文件，无法编辑符号链接。");
    text = fs.readFileSync(file, "utf8");
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
    return { text: "{}", revision: "missing" };
  }
  return {
    text,
    revision: crypto.createHash("sha256").update(text).digest("hex"),
  };
}

function save(file, text, revision) {
  const dir = path.dirname(file);
  fs.mkdirSync(dir, { mode: 0o700, recursive: true });
  const tmp = path.join(dir, ".settings-" + crypto.randomUUID());
  try {
    fs.writeFileSync(tmp, text, { mode: 0o600, flag: "wx", flush: true });
    if (read(file).revision !== revision)
      throw Error("磁盘配置已变化，请重新载入后再编辑。");
    fs.renameSync(tmp, file);
    return read(file).revision;
  } finally {
    fs.rmSync(tmp, { force: true });
  }
}
module.exports = { read, save };
