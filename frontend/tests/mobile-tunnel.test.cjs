const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { setTimeout: sleep } = require("node:timers/promises");
const { createMobileTunnel } = require("../desktop/mobile-tunnel.cjs");

const target = "http://127.0.0.1:8799";
async function until(done) {
  for (let i = 0; i < 300; i++) {
    if (done()) return;
    await sleep(20);
  }
  assert.fail("timed out waiting for tunnel");
}
function fixture(t, probe, installed = true) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "nc-test-"));
  const record = path.join(dir, "runs");
  if (installed) fs.writeFileSync(path.join(dir, "cloudflared"), `#!/bin/sh
set -eu
test "$1" = tunnel && test "$4" = auto && test "$8" = "${target}" || exit 1
test -z "\${TUNNEL_TOKEN-}" && test -s "$6" || exit 1
echo "$$ $6" >> "$RECORD"
echo "| https://bad.trycloudflare.com.invalid |" >&2
echo "| https://bad.trycloudflare.com/path |" >&2
echo "| https://sample-$$.trycloudflare.com |" >&2
exec /bin/sleep 30
`, { mode: 0o700 });
  const tunnel = createMobileTunnel({ target, env: { PATH: dir, RECORD: record, TUNNEL_TOKEN: "unused" }, probe });
  t.after(() => {
    tunnel("stop");
    fs.rmSync(dir, { recursive: true, force: true });
  });
  const runs = () => fs.readFileSync(record, "utf8").trim().split("\n").map(line => {
    const [pid, config] = line.split(/ (.*)/);
    return { pid: Number(pid), config };
  });
  return { tunnel, runs };
}
function gone({ pid, config }) {
  if (fs.existsSync(config)) return false;
  try { process.kill(pid, 0); } catch (err) { return err.code === "ESRCH"; }
  return false;
}

test("only verified origins appear, duplicate start reuses child, restart revokes old URL and stop cleans up", { skip: process.platform === "win32" }, async t => {
  let attempts = 0;
  const { tunnel, runs } = fixture(t, async () => ++attempts > 1);
  assert.equal(tunnel("status").state, "off");
  tunnel("start");
  tunnel("start");
  await until(() => attempts === 1);
  assert.equal(tunnel("status").state, "starting");
  assert.equal(tunnel("status").origin, undefined);
  await until(() => tunnel("status").state === "ready");
  const [first] = runs();
  assert.equal(tunnel("start").origin, `https://sample-${first.pid}.trycloudflare.com`);
  assert.equal(tunnel("restart").state, "starting");
  await until(() => gone(first) && tunnel("status").state === "ready");
  assert.equal(runs().length, 2);
  const second = runs()[1];
  assert.equal(tunnel("status").origin, `https://sample-${second.pid}.trycloudflare.com`);
  tunnel("stop");
  assert.deepEqual(tunnel("stop"), { state: "off" });
  await until(() => gone(second));
});

test("cancel during validation ignores stale success and child death clears QR", { skip: process.platform === "win32" }, async t => {
  let pending;
  const { tunnel, runs } = fixture(t, (_, signal) => pending ? true : new Promise(resolve => { pending = { resolve, signal }; }));
  tunnel("start");
  await until(() => pending);
  tunnel("stop");
  assert(pending.signal.aborted);
  pending.resolve(true);
  await sleep(10);
  assert.deepEqual(tunnel("status"), { state: "off" });
  tunnel("start");
  await until(() => tunnel("status").state === "ready");
  process.kill(runs()[1].pid, "SIGKILL");
  await until(() => tunnel("status").state === "error");
  assert.equal(tunnel("status").origin, undefined);
  await until(() => runs().every(gone));
});

test("missing cloudflared is recoverable", async t => {
  const { tunnel } = fixture(t, async () => true, false);
  tunnel("start");
  await until(() => tunnel("status").state === "error");
  assert.match(tunnel("status").message, /cloudflared/);
  assert.deepEqual(tunnel("stop"), { state: "off" });
});

test("loss of public reachability hides the QR and recovery restores it", { skip: process.platform === "win32" }, async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let reachable = true;
  const { tunnel } = fixture(t, async () => reachable);
  tunnel("start");
  await until(() => tunnel("status").state === "ready");
  const { origin } = tunnel("status");
  reachable = false;
  t.mock.timers.tick(15000);
  await until(() => tunnel("status").state === "starting");
  assert.equal(tunnel("status").state, "starting");
  assert.equal(tunnel("status").origin, undefined);
  reachable = true;
  t.mock.timers.tick(1500);
  await until(() => tunnel("status").origin === origin);
});

test("verification deadline revokes a stalled connection", { skip: process.platform === "win32" }, async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let verifying;
  const { tunnel, runs } = fixture(t, (_, signal) => new Promise(resolve => {
    verifying = signal;
    signal.onabort = () => resolve(false);
  }));
  tunnel("start");
  await until(() => verifying);
  t.mock.timers.tick(90000);
  assert.equal(tunnel("status").state, "error");
  assert(verifying.aborted);
  await until(() => runs().every(gone));
});
