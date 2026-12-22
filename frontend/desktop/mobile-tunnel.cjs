const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { createInterface } = require("node:readline");

const QUICK_URL = /(?:^|[\s|])(https:\/\/[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.trycloudflare\.com)(?=[\s|]|$)/;

function createMobileTunnel({ target, env, probe }) {
  let status = { state: "off" };
  let active;

  function stop(message) {
    const run = active;
    active = undefined;
    status = message ? { state: "error", message } : { state: "off" };
    if (!run) return;
    clearTimeout(run.deadline);
    clearTimeout(run.timer);
    run.abort.abort();
    // cloudflared drains existing WebSockets on SIGTERM. Revoke access immediately.
    if (run.child?.pid && run.child.exitCode === null && run.child.signalCode === null) {
      run.child.kill("SIGKILL");
    }
    if (run.dir) {
      try {
        fs.rmSync(run.dir, { recursive: true, force: true });
      } catch {
        run.child?.once("close", () => fs.rm(run.dir, { recursive: true, force: true }, () => {}));
      }
    }
  }

  function start() {
    const run = { abort: new AbortController() };
    active = run;
    status = { state: "starting" };
    const fail = message => {
      if (active === run) stop(message);
    };
    function waitForAccess() {
      run.deadline = setTimeout(() => fail(run.origin
        ? "公网地址验证超时，请检查网络后重连。"
        : "获取 Cloudflare 地址超时，请检查网络后重连。"), 90000);
    }
    async function verify() {
      const timeout = AbortSignal.timeout(12000);
      const signal = AbortSignal.any([run.abort.signal, timeout]);
      let ok = false;
      try {
        ok = await probe(run.origin, signal);
      } catch {
        // DNS and edge registration can lag behind the quick tunnel announcement.
      }
      if (active !== run) return;
      if (ok && !signal.aborted) {
        clearTimeout(run.deadline);
        status = { state: "ready", origin: run.origin };
      } else if (status.state === "ready") {
        status = { state: "starting", message: "连接中断，正在重新验证…" };
        waitForAccess();
      }
      run.timer = setTimeout(verify, status.state === "ready" ? 15000 : 1500);
    }

    try {
      run.dir = fs.mkdtempSync(path.join(os.tmpdir(), "nonoclaw-tunnel-"));
      const config = path.join(run.dir, "config.yml");
      fs.writeFileSync(config, "no-autoupdate: true\n", { mode: 0o600 });
      const childEnv = Object.fromEntries(Object.entries(env).filter(([key]) => !/^TUNNEL_/i.test(key)));
      childEnv.TUNNEL_NO_PRECHECKS = "true";
      const child = spawn("cloudflared", [
        "tunnel", "--no-autoupdate", "--protocol", "auto", "--config", config, "--url", target,
      ], { env: childEnv, windowsHide: true, stdio: ["ignore", "ignore", "pipe"] });
      run.child = child;
      child.on("error", err => fail(err.code === "ENOENT"
        ? "找不到 cloudflared，请安装并加入 PATH 后重连。"
        : "无法启动 cloudflared，请检查安装和权限。"));
      child.once("exit", () => fail("Cloudflare 隧道已断开，请检查网络后重连。"));
      waitForAccess();
      const lines = createInterface({ input: child.stderr });
      lines.on("error", () => fail("读取 Cloudflare 状态失败，请重连。"));
      lines.on("line", line => {
        if (active !== run || run.origin) return;
        const url = QUICK_URL.exec(line)?.[1];
        if (!url) return;
        run.origin = url;
        status = { state: "starting", message: "正在验证公网连接…" };
        void verify();
      });
    } catch {
      fail("无法初始化 Cloudflare 隧道，请检查临时目录和安装。");
    }
  }

  return action => {
    if (action === "stop" || action === "restart") stop();
    if ((action === "start" || action === "restart") && !active) start();
    return status;
  };
}

module.exports = { createMobileTunnel };
