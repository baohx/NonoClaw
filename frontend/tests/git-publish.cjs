// Run after npm run build, with Playwright and Chromium available.
// Only the VM protocol is mocked. No request leaves the browser.
const { chromium } = require("playwright");
const fs = require("node:fs");
const path = require("node:path");
const assert = require("node:assert/strict");

const root = path.resolve(process.env.NONOCLAW_TEST_DIST || path.join(__dirname, "../dist"));
const url = "http://127.0.0.1:43241";
const cwd = "/test/HelloWorld";
const head = "1".repeat(40);
const remote = "git@github.com:octocat/HelloWorld.git";
const git = { source: "vm", state: "ready", head, branch: "main", recent_commits: [] };

async function exercise(browser, theme, width) {
  const page = await browser.newPage({ serviceWorkers: "block", viewport: { width, height: 760 } });
  page.setDefaultTimeout(10000);
  const actions = [];
  let view = { head, branch: "main", files: [], remote: "", distance: null, version: "v1", refs: {}, extra: {} };
  let state = "create", visibility = "private";
  await page.addInitScript(theme => localStorage.setItem("nonoclaw.theme", theme), theme);
  await page.route("**/*", route => {
    const request = new URL(route.request().url());
    if (request.origin !== url) return route.abort();
    if (request.pathname === "/api/auth/bootstrap") return route.fulfill({ status: 204 });
    const file = path.resolve(root, "." + (request.pathname === "/" ? "/index.html" : request.pathname));
    return file.startsWith(root + "/") && fs.existsSync(file) ? route.fulfill({ path: file }) : route.abort();
  });
  await page.routeWebSocket("**/ws**", ws => {
    const send = message => ws.send(JSON.stringify(message));
    ws.onMessage(data => {
      const { type, action } = JSON.parse(data);
      if (type !== "git_action") return;
      actions.push(action);
      const reply = (ok, message, extra = view.extra) => send({ type: "git_result", cwd, ok, message,
        view: { ...view, extra: { canPublish: true, ...extra } } });
      if (action.kind === "inspect") return reply(true, "检查完成");
      if (action.kind === "publish_preview") {
        return reply(true, "已检查远端", { publish: {
          owner: "octocat", name: action.name || "HelloWorld", state, editable: !view.remote,
          commits: 3, fileCount: 2, files: ["index.html", "src/style.css"],
          visibility: state === "create" ? null : visibility, repoId: state === "create" ? null : 15,
        } });
      }
      if (action.kind === "publish" && action.mode === "create") {
        state = "empty";
        view = { ...view, remote, version: "v2" };
        return reply(false, "仓库已创建，推送失败");
      }
      if (action.kind === "publish" && action.mode === "empty") {
        state = "existing";
        view = { ...view, distance: [0, 0], version: "v3" };
        return reply(true, "已发布");
      }
      if (action.kind === "fetch") return reply(false, "404", { githubMissing: true });
      if (action.kind === "publish" && action.mode === "existing") return reply(true, "已核对已有仓库");
      throw Error("Unexpected action " + JSON.stringify(action));
    });
    send({ type: "info", session_id: "test", model: "test", available_models: [], project_root: cwd });
    send({ type: "file_tree", root: cwd, entries: [] });
    send({ type: "project_info", info: {
      cwd, git, model: "test", tools: [], mcp_servers: [], skills: [], plugins: [], extensions: [],
      extension_diagnostics: [], hooks: [], facts: [], beads: [], docs: [], settings: [], cli_reference: [],
      config_reference: [], config_diagnostics: [], system: { executables: [] }, provider_balances: [], model_providers: [], proxy: {},
    } });
    send({ type: "messages_loaded", messages: [], total: 0 });
  });

  await page.goto(url);
  const button = name => page.getByRole("button", { name, exact: true });
  const dialog = page.getByRole("dialog");
  async function capture(step) {
    if (process.env.SCREENSHOT_DIR) {
      await dialog.screenshot({ path: path.join(process.env.SCREENSHOT_DIR, `publish-${theme}-${step}.png`) });
    }
  }
  const privateRadio = page.getByRole("radio", { name: "私有" });
  await button("切换侧栏").waitFor();
  if (!(await button("文件与 Git").isVisible())) await button("切换侧栏").click();
  await button("文件与 Git").click();
  await button("管理").click();
  await button("发布到 GitHub").waitFor();
  await capture("entry");
  await button("发布到 GitHub").click();
  await privateRadio.waitFor();
  assert(await privateRadio.isChecked());
  assert(await dialog.evaluate(d => d.scrollWidth <= d.clientWidth));
  await page.getByText(/3 个提交/).click();
  await page.getByText("src/style.css").waitFor();
  await capture("confirm");
  await page.getByRole("radio", { name: "公开" }).click();
  await page.getByText(/任何人都能/).waitFor();
  await button("取消").click();
  assert.deepEqual(actions.map(a => a.kind), ["inspect", "publish_preview"]);

  state = "existing";
  await button("发布到 GitHub").click();
  await page.getByText(/同名仓库已有提交/).waitFor();
  assert(await button("重新检查").isDisabled());
  await page.getByLabel("仓库名称").fill("demo.git");
  assert(await button("重新检查").isDisabled());
  await page.getByLabel("仓库名称").fill("HelloWorld2");
  assert.equal(await button("创建仓库并推送").count(), 0);
  state = "create";
  await button("重新检查").click();
  await privateRadio.waitFor();
  assert.equal(actions.at(-1).name, "HelloWorld2");
  assert(await privateRadio.isChecked());
  assert.equal(await button("创建仓库并推送").count(), 1);
  await page.getByLabel("仓库名称").fill("HelloWorld");
  assert.equal(await button("创建仓库并推送").count(), 0);
  await button("重新检查").click();
  await page.getByLabel("仓库描述").fill("Demo");
  await button("创建仓库并推送").click();
  await page.getByText("仓库已创建，推送失败").waitFor();
  assert.deepEqual(actions.at(-1), {
    kind: "publish", mode: "create", owner: "octocat", name: "HelloWorld", private: true, description: "Demo",
    version: "v1", repoId: null, branch: "main", sha: head,
  });
  await button("重新检查").click();
  await page.getByText(/已有的私有空仓库/).waitFor();
  await capture("retry");
  assert.equal(await page.getByLabel("仓库名称").count(), 0);
  await button("确认推送").click();
  await page.getByText("已发布", { exact: true }).waitFor();
  assert.deepEqual(actions.at(-1), {
    kind: "publish", mode: "empty", owner: "octocat", name: "HelloWorld", private: true, description: "",
    version: "v2", repoId: 15, branch: "main", sha: head,
  });
  await button("推送").click();
  await button("取消").click();
  visibility = "public";
  await page.getByText(/分支与远端/).click();
  await button("获取远端").click();
  await button("发布到 GitHub").click();
  await button("确认推送").waitFor();
  await page.getByText(/目标是公开仓库/).waitFor();
  assert.equal(actions.at(-1).kind, "publish_preview");
  assert.equal(actions.filter(a => a.mode === "create").length, 1);
  await button("确认推送").click();
  await page.getByText("已核对已有仓库").waitFor();
  assert.deepEqual(actions.at(-1), {
    kind: "publish", mode: "existing", owner: "octocat", name: "HelloWorld", private: false, description: "",
    version: "v3", repoId: 15, branch: "main", sha: head,
  });
  view.distance = null;
  view.extra = { canPublish: false };
  await button("同步检查").click();
  await button("推送").click();
  await button("取消").click();
  assert.equal(await button("发布到 GitHub").count(), 0);
  view.extra = {};
  view.refs = { "refs/remotes/origin/other": head };
  await button("同步检查").click();
  await button("推送").click();
  await button("取消").click();
  assert.equal(await button("发布到 GitHub").count(), 0);
  view.remote = "不支持的 origin 地址";
  view.extra = { cursorOrigin: true };
  await button("同步检查").click();
  await page.getByText(/Cursor Origin/).waitFor();
  assert.equal(await button("发布到 GitHub").count(), 0);
  assert(await button("推送").isDisabled());
  await page.close();
  console.log("Git publish passed", theme, width);
}

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  try {
    await exercise(browser, "dark", 1180);
    await exercise(browser, "light", 390);
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
