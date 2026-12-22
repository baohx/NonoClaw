// Run after npm run build with Playwright and Chromium available. WebSocket
// frames are mocked, all files are served from dist and no network is used.
const { chromium } = require("playwright");
const assert = require("node:assert/strict");
const path = require("node:path");
const fs = require("node:fs");
const fixtures = require("../src/protocol-fixtures.json");
const root = path.resolve(process.env.NONOCLAW_TEST_DIST || path.join(__dirname, "../dist"));
const url = "http://127.0.0.1:43241";

async function exercise(browser, theme, width) {
  const page = await browser.newPage({ serviceWorkers: "block", viewport: { width, height: 760 } });
  const errors = [];
  page.setDefaultTimeout(15000);
  page.on("pageerror", error => errors.push(error));
  await page.addInitScript(theme => localStorage.setItem("nonoclaw.theme", theme), theme);
  await page.route("**/*", route => {
    const request = new URL(route.request().url());
    if (request.origin !== url) return route.abort();
    if (request.pathname === "/api/auth/bootstrap") return route.fulfill({ status: 204 });
    if (request.pathname === "/api/vm/screen") return route.fulfill({ json: { instances: [] } });
    const file = path.resolve(root, "." + (request.pathname === "/" ? "/index.html" : request.pathname));
    return file.startsWith(root + "/") && fs.existsSync(file) ? route.fulfill({ path: file }) : route.abort();
  });

  const projects = [
    { path: "/home/me/course", mode: "hybrid", name: "course" },
    { path: "/home/me/wiki", mode: "local", name: "wiki" },
    { path: "/old", name: "old" },
  ];
  let current = projects[0];
  let attempts = 0, failOpen = false;
  let reply, completeMigration;
  let received = Promise.withResolvers();
  const connections = [];
  const messages = [];
  await page.routeWebSocket("**/ws**", ws => {
    connections.push(new URL(ws.url()).searchParams.get("session"));
    const send = msg => ws.send(JSON.stringify(msg));
    reply = send;
    const tree = (entries = []) => send({ type: "file_tree", root: current.path, entries });
    const list = created_path => send({ type: "projects_list", projects, created_path });
    const head = "1".repeat(40);
    function open(project, fail = false) {
      current = project;
      const cwd = project.path;
      send({ type: "info", project_root: cwd, session_id: cwd, model: "test", available_models: [] });
      list();
      tree();
      if (fail) send({ type: "error", operation: "native_workspace", message: "无法克隆仓库" });
      send({ type: "project_info", info: {
        cwd, model: "test", tools: [], mcp_servers: [], skills: [], plugins: [], extensions: [],
        extension_diagnostics: [], hooks: [], facts: [], beads: [], docs: [], settings: [], cli_reference: [],
        config_reference: [], config_diagnostics: [], system: { executables: [] }, provider_balances: [], model_providers: [], proxy: {},
        git: { source: project.mode === "local" ? "host" : "vm", state: project.name === "blank" ? "no_repo" : "ready",
          head, branch: "main", recent_commits: [] },
      } });
    }
    ws.onMessage(data => {
      const msg = JSON.parse(data);
      messages.push(msg);
      if (msg.type === "create_project") {
        ++attempts;
        // A registry refresh must not complete an in-flight creation.
        list();
        if (msg.name === "taken") return send({ type: "error", operation: msg.type, message: "项目已存在" });
        const path = msg.path?.replace(/\/$/, "") || "/" + msg.name;
        const project = { mode: msg.mode, name: path.split("/").at(-1), path };
        projects.push(project);
        list(path);
        open(project, msg.name === "demo");
      } else if (msg.type === "migrate_workspace") {
        list();
        send({ ...fixtures.workspace_migration, cwd: "/other" });
        completeMigration = result => {
          if (result === "error") return send({ type: "error", operation: msg.type, message: "磁盘空间不足" });
          if (result === "disconnect") return ws.close();
          current.can_rollback = msg.action === "migrate";
          current.mode = current.can_rollback ? "native" : "hybrid";
          send(current.can_rollback ? fixtures.workspace_migration
            : { ...fixtures.workspace_migration, mode: "hybrid", archive: "/archive/native/default/rootfs.img" });
          open(current);
        };
        received.resolve();
      } else if (msg.type === "file_tree") {
        tree([{ path: "README.md", name: "README.md", depth: 0, is_dir: false }]);
      } else if (msg.type === "open_file" && failOpen) {
        send({ type: "error", operation: "open_file", message: "failed to open file with system editor" });
      } else if (msg.type === "git_action") {
        send({ type: "git_result", cwd: current.path, ok: true, message: "检查完成",
          view: { head, branch: "main", files: [], remote: "", distance: null, version: "1", refs: {}, extra: {} } });
      } else if (msg.type === "switch_project") {
        open(projects.find(p => p.path === msg.path));
      } else if (msg.type === "add_project") {
        projects.push({ name: "added", path: msg.path, mode: "shared" });
        list();
      }
    });
    open(current);
  });
  await page.goto(url);
  const button = name => page.getByRole("button", { name, exact: true });
  const dialog = page.getByRole("dialog");
  const picker = page.locator(".desk-project");
  async function capture(step) {
    assert(await dialog.evaluate(d => d.scrollWidth <= d.clientWidth), "dialog overflow " + step);
    if (process.env.SCREENSHOT_DIR) {
      await dialog.screenshot({ path: path.join(process.env.SCREENSHOT_DIR, `projects-${theme}-${step}.png`) });
    }
  }
  async function start() {
    await picker.click();
    await button("新建项目").click();
    assert.equal(await button("VM 原生").getAttribute("aria-pressed"), "true");
  }
  const entered = name => picker.getByText(name, { exact: true }).waitFor();
  await button("切换侧栏").waitFor();
  if (!(await picker.isVisible())) await button("切换侧栏").click();
  await entered("混合");
  await picker.click();
  await capture("list");
  const migrate = button("迁移到 VM 原生");
  const rollback = button("回滚到混合模式");
  const changes = () => messages.filter(m => m.type === "migrate_workspace");
  const confirm = button("确认迁移");
  const waitForChange = async count => {
    await dialog.getByRole("status").waitFor();
    await received.promise;
    received = Promise.withResolvers();
    assert.equal(changes().length, count);
    assert(await button("关闭").isDisabled());
    await page.keyboard.press("Escape");
    assert(await dialog.isVisible());
  };
  reply({ type: "run_attached", session_id: current.path, run_id: "test", prompt: null, truncated: false });
  await dialog.locator("button:disabled").filter({ hasText: "迁移到 VM 原生" }).waitFor();
  reply({ ...fixtures.done, session_id: current.path, run_id: "test" });
  await migrate.click();
  await capture("migrate");
  await button("返回").click();
  assert.equal(changes().length, 0);
  await migrate.click();
  await confirm.click();
  await waitForChange(1);
  assert(await confirm.isDisabled());
  assert.deepEqual(changes()[0], fixtures.migrate_workspace);
  completeMigration("error");
  await dialog.getByText("磁盘空间不足").waitFor();
  await confirm.click();
  await waitForChange(2);
  await completeMigration("disconnect");
  await dialog.getByRole("alert").filter({ hasText: "连接中断" }).waitFor();
  await button("返回").click();
  await dialog.locator("button:enabled").filter({ hasText: "迁移到 VM 原生" }).waitFor();
  assert.equal(connections.length, 2);
  assert.equal(changes().length, 2, "disconnect must not replay migration");
  await migrate.click();
  await confirm.click();
  await waitForChange(3);
  await completeMigration();
  await dialog.getByText(fixtures.workspace_migration.archive).waitFor();
  await button("完成").click();
  await entered("VM 原生");
  assert.equal(connections.at(-1), current.path);
  await picker.click();
  assert.equal(await migrate.count(), 0);
  await rollback.click();
  await capture("rollback");
  await button("确认回滚").click();
  await waitForChange(4);
  assert.deepEqual(changes()[3], { ...fixtures.migrate_workspace, action: "rollback" });
  await completeMigration();
  await dialog.getByText("/archive/native/default/rootfs.img").waitFor();
  await dialog.getByText(/与宿主机对齐/).waitFor();
  await capture("restored");
  await button("完成").click();
  await entered("混合");
  assert.equal(connections.at(-1), current.path);
  assert.equal(connections.length, 2, "successful disk switches keep the initiating session connected");
  await picker.click();
  await button("添加已有目录").click();
  await dialog.getByLabel("已有目录的绝对路径").fill("/home/me/added");
  await button("添加").click();
  await dialog.getByText("共享").waitFor();
  await button("关闭").click();

  await start();
  const name = dialog.getByLabel("项目名称");
  const source = dialog.getByLabel("从 GitHub 克隆");
  const branch = dialog.getByLabel("分支");
  await name.fill("../bad");
  await button("创建项目").click();
  await dialog.getByRole("alert").waitFor();
  await source.fill("https://token@github.com/org/demo");
  await button("克隆到 VM").click();
  await dialog.getByText(/不含凭据/).waitFor();
  assert.equal(attempts, 0);
  await source.fill("git@github.com:octocat/demo.git");
  await name.fill("taken");
  await button("克隆到 VM").click();
  await dialog.getByText("项目已存在").waitFor();
  assert.equal(await source.inputValue(), "git@github.com:octocat/demo.git");
  await button("返回").click();
  await button("新建项目").click();
  await source.fill(fixtures.create_project.source);
  assert.equal(await name.inputValue(), fixtures.create_project.name);
  await branch.fill("main");
  await capture("clone");
  await button("克隆到 VM").click();
  await entered("demo");
  await entered("VM 原生");
  assert.deepEqual(messages.filter(m => m.type === "create_project").at(-1), fixtures.create_project);
  assert.equal(messages.filter(m => m.type === "file_tree").length, 0);
  if (width < 760) await button("切换侧栏").click();
  await page.getByText("无法克隆仓库").waitFor();
  await button("重试").click();
  await page.getByText("无法克隆仓库").waitFor({ state: "detached" });
  assert.equal(attempts, 2);
  if (width < 760) await button("切换侧栏").click();

  await button("文件与 Git").click();
  const file = page.getByTitle("README.md · 在 VM 桌面打开");
  await file.click({ button: "right" });
  assert.equal(await page.getByRole("menuitem", { name: "Download" }).count(), 0);
  await file.click({ modifiers: ["Shift"] });
  await page.getByRole("dialog", { name: "VM Screen Viewer" }).waitFor();
  await button("关闭虚拟机屏幕").click();
  failOpen = true;
  await file.click();
  await page.getByText(/Error: 未能在 VM 桌面打开文件/).waitFor({ state: "attached" });
  assert.equal(await page.getByRole("dialog", { name: "VM Screen Viewer" }).count(), 0);
  await button("管理").click();
  await button("检查仓库").waitFor();
  await dialog.getByText("检查完成").waitFor();
  assert.equal(messages.find(m => m.type === "open_file").force_code, false);
  assert.doesNotMatch(await dialog.textContent(), /宿主机|同步检查/);
  await button("关闭").click();

  await start();
  await name.fill("blank");
  await button("创建项目").click();
  await entered("blank");
  await button("新建仓库").click();
  await button("初始化").waitFor();
  assert.doesNotMatch(await dialog.textContent(), /宿主机|已有仓库|导入/);
  assert.deepEqual(messages.filter(m => m.type === "git_action").map(m => m.action.kind), ["inspect"]);
  await capture("init");
  await button("关闭").click();

  for (const [mode, label] of [["hybrid", "混合"], ["local", "本地"]]) {
    await start();
    await source.fill("https://github.com/org/demo");
    await branch.fill("feature");
    await button(label).click();
    assert.equal(await source.count(), 0);
    const folder = "/home/me/" + mode + "/";
    await dialog.getByLabel("新目录的绝对路径").fill(folder);
    await button("创建项目").click();
    await entered(mode);
    assert.deepEqual(messages.filter(m => m.type === "create_project").at(-1), { type: "create_project", mode, name: "", path: folder });
    if (mode === "hybrid") {
      await button("管理").click();
      await button("与宿主机对齐").waitFor();
      await button("同步检查").waitFor();
      await button("关闭").click();
    } else assert.equal(await button("管理").count(), 0);
  }
  await picker.click();
  assert.equal(await migrate.count() + await rollback.count(), 0, "local project has no migration");
  await dialog.getByText("demo").click();
  await entered("VM 原生");
  await picker.click();
  assert.equal(await rollback.count(), 0, "new native project has no rollback");
  assert.equal(messages.find(m => m.type === "switch_project").path, fixtures.projects_list.created_path);
  current = projects[0];
  await page.goto(url + "/?token=remote");
  await button("切换侧栏").waitFor();
  if (!(await picker.isVisible())) await button("切换侧栏").click();
  await entered("混合");
  await picker.click();
  assert.equal(await migrate.count(), 0, "remote view cannot migrate");
  assert.deepEqual(errors, []);
  await page.close();
  console.log("Workspace checks passed", theme, width);
}

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  try {
    await exercise(browser, "dark", 1180);
    await exercise(browser, "light", 390);
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
