const { test } = require("node:test");
const assert = require("node:assert/strict");
const { EventEmitter } = require("node:events");
const { PassThrough } = require("node:stream");
const { setImmediate } = require("node:timers/promises");
const guardQuit = require("./quit.cjs");

function fixture(...choices) {
  const proc = Object.assign(new EventEmitter(), {
    stdin: new PassThrough(), stdout: new PassThrough(),
  });
  const events = [];
  proc.stdin.on("data", buf => events.push(buf.toString()));
  class BrowserWindow extends EventEmitter {
    isDestroyed() { return false; }
    destroy() { events.push("hide"); }
    async loadURL(url) {
      assert.match(decodeURIComponent(url), /正在同步 VM 文件|正在强制退出/);
    }
  }
  const dialog = {
    showErrorBox() { events.push("error"); },
    async showMessageBox(parent, options) {
      events.push(options.buttons);
      return { response: choices.shift() };
    },
  };
  const app = { quit() { events.push("quit"); } };
  const handle = guardQuit(proc, { BrowserWindow, dialog, app }, () => ({ canCloseSettings: () => true, hide: () => events.push("background") }));
  return {
    events,
    async busy() { proc.stdout.write("NONOCLAW_BACKGROUND\n"); await setImmediate(); },
    close(allowBackground = false) {
      let blocked = false;
      handle({ preventDefault() { blocked = true; } }, allowBackground);
      return blocked;
    },
    async fail() {
      proc.stdout.write("log\nNONOCLAW_SY");
      proc.stdout.write("NC_FAILED\r\n");
      await setImmediate();
    },
    exit(code) { proc.emit("exit", code, null); },
  };
}

const buttons = ["重新同步", "取消退出", "强制退出"];

test("cancel keeps the app usable, repeated close waits for a single confirmed exit", async () => {
  const f = fixture(1);
  assert(f.close());
  assert(f.close());
  await f.fail();
  assert.deepEqual(f.events, ["quit\n", "hide", buttons]);
  assert(f.close());
  f.exit(0);
  assert(!f.close());
  assert.deepEqual(f.events.slice(3), ["quit\n", "hide", "quit"]);
});

test("retry and force use different commands, neither bypasses backend acknowledgement", async () => {
  const f = fixture(0, 2);
  f.close();
  await f.fail();
  await f.fail();
  assert.deepEqual(f.events, ["quit\n", "hide", buttons, "quit\n", "hide", buttons, "force\n"]);
  f.exit(0);
  assert.deepEqual(f.events.slice(-2), ["hide", "quit"]);
});

test("an abnormal backend exit during shutdown warns about unverified sync", () => {
  const f = fixture();
  f.close();
  f.exit(1);
  assert.deepEqual(f.events, ["quit\n", "hide", "error", "quit"]);
});

test("window close offers background, explicit stop, or cancel", async () => {
  for (const choice of [0, 1, 2]) {
    const f = fixture(choice);
    assert(f.close(true));
    await f.busy();
    assert.equal(f.events[0], "close\n");
    assert.equal(f.events.includes("background"), choice === 0);
    assert.equal(f.events.includes("quit\n"), choice === 1);
  }
});
