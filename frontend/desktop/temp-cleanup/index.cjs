// temp@0.9.4 (electron-winstaller) calls rimraf 2 with literal paths and a
// callback. Modern rimraf dropped that API. Remove this adapter when temp is replaced.
const fs = require("node:fs");

function options({ maxBusyTries } = {}) {
  return { recursive: true, force: true, maxRetries: maxBusyTries ?? 0 };
}

module.exports = (path, opts, callback) => fs.rm(path, options(opts), callback);
module.exports.sync = (path, opts) => fs.rmSync(path, options(opts));
