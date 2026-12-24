// Real QEMU, Rust web backend and Chromium. Requires Playwright and a built frontend.
// NODE_PATH=... CHROMIUM_PATH=... node scripts/vm/test-sdd.cjs
const { chromium } = require("playwright");
const { spawn, execFileSync } = require("node:child_process");
const { once } = require("node:events");
const fs = require("node:fs");
const path = require("node:path");
const os = require("node:os");
const net = require("node:net");
const assert = require("node:assert/strict");
const { setTimeout: sleep } = require("node:timers/promises");

const repo = path.resolve(__dirname, "../..");
const cli = process.env.NONOCLAW_CLI || repo + "/rust/target/debug/nonoclaw";
const assets = process.env.NONOCLAW_VM_DIR || os.homedir() + "/.nonoclaw/vm";
const home = fs.mkdtempSync(os.homedir() + "/.nc-sdd-test-");
const data = home + "/.nonoclaw", start = home + "/old", name = "SddNotes";
const anchor = data + "/native-workspaces/" + name;
const disk = data + "/native-vms/" + name + "/default";
const env = {
  HOME: home, NONOCLAW_HOME: data, NONOCLAW_DATA_DIR: repo, NONOCLAW_VM_DIR: assets,
  PATH: process.env.PATH, LANG: "C.UTF-8", NONOCLAW_DESKTOP_PIPE: "1", NONOCLAW_VM_GITHUB_AUTH: "off",
};

// Only the model is scripted. The normal permission gate and tools run in QEMU.
const checks = "AC1: PASS mixed case matched\nAC2: PASS missing title returned []\nSDD_PASS";
const steps = [
  ["printf '%s\\n' 'def search(q, titles):' '    return [t for t in titles if q.lower() in t.lower()]' > notes.py && sed -i '1s/\\[ \\]/[x]/' specs/F001/tasks.md", "实现标题匹配"],
  [`printf '%s\\n' 'from notes import search' 'assert search("hi", ["Hi", "No"]) == ["Hi"]' 'assert search("x", ["Hi"]) == []' 'print("2 checks passed")' > test_notes.py && python3 test_notes.py && sed -i '2s/\\[ \\]/[x]/' specs/F001/tasks.md`, "添加空结果测试"],
  ["false && echo SDD_TEST_OK", checks],
  ["python3 test_notes.py && echo SDD_TEST_OK", checks],
  ["cat notes.py test_notes.py", "代码与规格一致。\n" + checks],
];
let step = 0;
const provider = require("node:http").createServer(async (req, res) => {
  let body = "";
  for await (const chunk of req) body += chunk;
  if (!req.url.endsWith("/chat/completions")) return res.writeHead(404).end();
  const {messages, tools} = JSON.parse(body);
  const result = messages.findLast(m => m.role === "tool" && m.tool_call_id === "call_notes_" + step);
  const turn = steps[step];
  const agent = turn && tools?.some(t => t.function.name === "Bash");
  if (agent && !result && messages.some(m => m.tool_calls?.some(t => t.id === "call_notes_" + step))) {
    console.error("Missing tool response", messages.slice(-4).map(m => m.role));
    return res.writeHead(400).end();
  }
  const delta = {role:"assistant"};
  if (!agent) delta.content = "Notes";
  else if (result) {
    console.log("VM tool", step, String(result.content).slice(-160));
    delta.content = turn[1];
    step++;
  } else {
    delta.tool_calls = [{index:0, id:"call_notes_" + step, type:"function",
      function:{name:"Bash", arguments:JSON.stringify({command:turn[0]})}}];
  }
  res.writeHead(200, {"Content-Type":"text/event-stream"});
  for (const [part, finish_reason] of [[delta,null],[{},delta.tool_calls ? "tool_calls" : "stop"]]) {
    const event = {id:"notes", model:"gpt-4o", object:"chat.completion.chunk",
      choices:[{index:0, delta:part, finish_reason}]};
    res.write("data: " + JSON.stringify(event) + "\n\n");
  }
  res.end("data: [DONE]\n\n");
});

function guest(command) {
  const port = JSON.parse(fs.readFileSync(disk + "/state.json")).ssh_port;
  return execFileSync("ssh", ["-F", "/dev/null", "-i", assets + "/ssh_key", "-p", String(port),
    "-o", "StrictHostKeyChecking=yes", "-o", "UserKnownHostsFile=" + disk + "/known_hosts",
    "-o", "BatchMode=yes", "root@127.0.0.1", "cd /workspace/" + name + " && " + command],
    { timeout: 20000, encoding: "utf8" }).trim();
}

async function run(browser, cwd, test) {
  const probe = net.createServer().listen(0, "127.0.0.1");
  await once(probe, "listening");
  const addr = "127.0.0.1:" + probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  const child = spawn(cli, ["--serve-http", addr, "--no-open"], {cwd, env});
  const exit = once(child, "exit");
  let page, log = "";
  for (const channel of [child.stdout, child.stderr])
    channel.on("data", b => log = (log + b.toString()).slice(-4000));
  try {
    page = await browser.newPage({serviceWorkers:"block", viewport:{width:1300, height:860}});
    const url = "http://" + addr;
    await page.route("**/*", r => r.request().url().startsWith(url + "/") ? r.continue() : r.abort());
    const ready = new Promise(resolve => page.on("websocket", socket => socket.on("framereceived", ({payload}) => {
      const m = JSON.parse(payload);
      if (m.type === "done") console.log("Agent done", m.stop_reason);
      if (m.type === "error" || m.type === "sdd_result" && m.error) console.error(m.type, m.message || m.error);
      if (m.type === "project_info" && m.info.cwd === anchor) resolve(true);
    })));
    for (let i = 0; i < 60; i++) {
      try { if ((await fetch(url)).ok) break; } catch {}
      if (child.exitCode !== null || i === 59) throw Error("CLI failed to start");
      await sleep(250);
    }
    await page.goto(url, {waitUntil:"domcontentloaded"});
    if (cwd === anchor)
      assert(await Promise.race([ready, sleep(120000, null, {ref:false})]), "VM not ready");
    await test(page);
  } catch (e) {
    console.error(log.replace(/[a-f0-9]{32,}/gi, "[id]"));
    if (page) console.error((await page.locator("body").innerText()).slice(-900));
    throw e;
  } finally {
    await page?.close();
    if (child.exitCode === null) child.stdin.write("quit\n");
    const status = await Promise.race([exit, sleep(130000, null, {ref:false})]);
    if (status?.[0] !== 0 || fs.existsSync(data + "/vm-supervisors/default")) {
      child.stdin.end("force\n");
      throw Error("Shutdown incomplete, retained " + home);
    }
    if (fs.existsSync(disk + "/state.json"))
      assert.equal(JSON.parse(fs.readFileSync(disk + "/state.json")).state.toLowerCase(), "stopped");
  }
}

const button = (root, name) => root.getByRole("button", {name, exact:true});
const panel = page => page.locator(".sdd-panel");
const title = "按关键词查找笔记";
const design = "按标题进行大小写无关的子串匹配。";
const tasks = "- [ ] 实现标题匹配\n- [ ] 添加空结果测试";

async function create(page) {
  await page.locator(".desk-project[title='" + start + "']").click();
  await button(page, "新建项目").click();
  assert.equal(await button(page, "VM 原生").getAttribute("aria-pressed"), "true");
  await page.getByPlaceholder("my-project").fill(name);
  assert.equal(await button(page, "自由开发").getAttribute("aria-pressed"), "true");
  await button(page, "SDD 规格驱动").click();
  await button(page, "创建项目").click();
  const p = panel(page);
  await button(p, "新建需求").click({timeout:180000});
  assert.equal(guest("pwd"), "/workspace/" + name);
  guest("test -f specs/architecture.md && test -f specs/principles.md");
  assert(!fs.existsSync(anchor + "/specs"));
  console.log("PASS created empty native SDD project in QEMU");
  await p.getByLabel("需求标题").fill(title);
  await p.getByLabel("需求描述").fill("AC1: 标题匹配忽略大小写。\nAC2: 未找到时返回空列表。");
  await button(p, "创建需求").click();
  await button(p, "确认需求").click();
  async function edit(tab, body, advance) {
    await p.getByText(tab, {exact:true}).first().click();
    await p.getByLabel("编辑文档").fill(body);
    await button(p, "保存").click();
    await button(p, advance).click();
  }
  await edit("技术设计", design, "确认设计");
  await edit("开发任务", tasks, "确认计划");
  await button(p, "开始实施").click();
  await button(p, "开始验收").waitFor();
  await p.getByRole("checkbox").first().check();
  await p.getByText(/1\s*\/\s*2/).first().waitFor();
  assert.equal(guest("cat specs/F001/design.md"), design);
  assert.equal(guest("cat specs/F001/tasks.md"), tasks.replace("[ ]", "[x]"));
  guest("test -s specs/F001/spec.md && test -f specs/F001/acceptance.md");
  console.log("PASS approved spec, saved design and tasks, 1/2 checked inside VM");
}

async function resume(page) {
  await page.locator(".desk-project[title='" + anchor + "']").waitFor({timeout:120000});
  const input = page.locator(".composer__textarea");
  await input.fill("/sdd status");
  await button(page, "发送").click();
  const p = panel(page);
  await p.getByText(title, {exact:true}).first().waitFor({timeout:120000});
  await p.getByText(/1\s*\/\s*2/).first().waitFor();
  await p.getByText("开发任务", {exact:true}).first().click();
  assert(await p.getByRole("checkbox").first().isChecked());
  assert(!(await p.getByRole("checkbox").last().isChecked()));
  if (process.env.SDD_SCREENSHOT) await page.screenshot({path:process.env.SDD_SCREENSHOT});
  console.log("PASS /sdd status restored progress across browser, CLI and VM restart");
  await button(p, "自由开发").click();
  await button(p, "启用 SDD").click();
  await p.getByText(title, {exact:true}).first().waitFor();
  await p.getByText(/1\s*\/\s*2/).first().waitFor();
  assert.equal(guest("cat specs/F001/tasks.md"), tasks.replace("[ ]", "[x]"));
  await button(p, "继续开发").click();
  await p.waitFor({state:"hidden"});
  assert.match(await input.inputValue(), /F001.*implementing.*1\/2/);
  await input.fill("/sdd resume");
  await button(page, "发送").click();
  await page.waitForFunction(() => document.querySelector(".composer__textarea")?.value.includes("specs/F001/"));
  assert.match(await input.inputValue(), /F001.*implementing.*1\/2/);
  console.log("PASS free development round trip, continue and /sdd resume prefilled without sending");

  await input.fill("查看需求进度");
  await button(page, "发送").click();
  await p.getByRole("checkbox").first().uncheck();
  await p.getByText(/0\s*\/\s*2/).first().waitFor();
  const allow = button(page, "Allow");
  const approvals = (async () => {
    while (step < steps.length && !page.isClosed()) {
      await allow.waitFor({timeout:0});
      const request = await page.locator(".dialog__pre").innerText();
      assert.equal(JSON.parse(request).command, steps[step][0]);
      await allow.click();
      await allow.waitFor({state:"hidden"});
    }
  })();
  approvals.catch(error => { if (!page.isClosed()) console.error(error); });
  await button(p, "连续执行").click();
  await p.locator(".sdd-progress").getByText(/2\s*\/\s*2/).waitFor({timeout:90000});
  assert.equal(guest("python3 test_notes.py"), "2 checks passed");
  assert.equal(guest("cat specs/F001/tasks.md"), tasks.replaceAll("[ ]", "[x]"));
  assert(!fs.existsSync(anchor + "/notes.py"));
  console.log("PASS continuous agent runs implemented and tested title lookup in the guest");
  await button(p, "开始验收").click();
  const editor = p.getByLabel("编辑文档");
  async function execute(name, marker) {
    await button(p, name).click();
    await page.waitForFunction(marker => document.querySelector(".sdd-panel textarea")?.value.includes(marker),
      marker, {timeout:60000});
  }
  await execute("自动验收", "## SDD 验收 · 未通过");
  assert.equal(JSON.parse(guest("cat specs/nonoclaw.json")).items[0].stage, "verifying");
  console.log("PASS failed Bash command rejected despite model reporting success");
  await execute("自动验收", "## SDD 验收 · 通过");
  await button(p, "开始审查").click();
  await execute("自动审查", "## SDD 审查 · 通过");
  assert.match(await editor.inputValue(), /AC2: PASS/);
  assert.equal(step, steps.length);
  console.log("PASS actual test rerun succeeded and code review recorded");
  await button(p, "关联 Git").click();
  console.log("Checking VM Git with requirement F001");
  const git = page.locator("dialog.vm-git:visible");
  await git.waitFor();
  await git.locator('button:has-text("初始化"), textarea[name=message]').first().waitFor();
  if (await button(git, "初始化").isVisible()) await button(git, "初始化").click();
  await git.getByLabel("提交说明").waitFor();
  assert.match(await git.getByLabel("提交说明").inputValue(), /F001/);
  await git.getByLabel("提交者姓名").fill("SDD Test");
  await git.getByLabel("提交者邮箱").fill("sdd@example.invalid");
  const row = git.locator("bdi").filter({hasText:/^notes\.py$/}).locator("..");
  await button(row, "暂存").click();
  await button(row, "取消暂存").waitFor();
  await button(git, "提交已暂存").click();
  await button(row, "取消暂存").waitFor({state:"hidden"});
  await button(git, "关闭").click();
  assert.match(guest("git log -1 --pretty=%s"), /F001/);
  await button(p, "完成需求").click();
  await p.getByText("已完成", {exact:true}).waitFor();
  await page.waitForFunction(() => {
    const el = document.querySelector(".sdd-panel textarea");
    return el && el.scrollHeight - el.scrollTop - el.clientHeight < 2;
  });
  if (process.env.SDD_SCREENSHOT) await page.screenshot({path:process.env.SDD_SCREENSHOT + ".archive.png"});
  const result = guest("cat specs/F001/acceptance.md");
  assert.match(result, /## Git/);
  assert(result.includes(guest("git rev-parse --short HEAD")));
  assert.match(result, /## SDD 审查 · 通过/);
  assert.equal(JSON.parse(guest("cat specs/nonoclaw.json")).items[0].stage, "completed");
  assert(!fs.existsSync(anchor + "/specs") && !fs.existsSync(start + "/specs"));
  console.log("PASS natural-language status, acceptance, review and completion in guest only");

  await p.getByLabel("编辑文档").fill("尚未保存的本地编辑");
  guest("printf 'external update' > specs/F001/acceptance.md");
  await button(p, "保存").click();
  await p.getByRole("alert").filter({hasText:"需求已变化"}).waitFor();
  assert.equal(await p.getByLabel("编辑文档").inputValue(), "尚未保存的本地编辑");
  assert.equal(guest("cat specs/F001/acceptance.md"), "external update");
  await button(p, "撤销").click();
  await button(p, "刷新").click();
  await page.waitForFunction(() => document.querySelector(".sdd-panel textarea")?.value === "external update");
  console.log("PASS stale browser save preserved both the VM file and pending local draft");

  await button(p, "关闭").click();
  guest(`printf %s '${Buffer.from(result + "\n").toString("base64")}' | base64 -d > specs/F001/acceptance.md`);
  await input.fill("/sdd new 导出笔记");
  await button(page, "发送").click();
  assert.equal(await p.getByLabel("需求标题").inputValue(), "导出笔记");
  await button(p, "创建需求").click();
  await p.getByText("导出笔记", {exact:true}).first().waitFor();
  await p.getByRole("button", {name:/F001/}).click();
  await p.getByText("已完成", {exact:true}).waitFor();
  assert.equal(JSON.parse(guest("cat specs/nonoclaw.json")).active, "F001");
  console.log("PASS /sdd new and switching back to an existing requirement");

  await button(p, "关闭").click();
  await page.locator(".desk-project").click();
  await button(page, "新建项目").click();
  await button(page, "本地").click();
  const free = home + "/FreeNotes";
  await page.getByPlaceholder("/home/me/my-project").fill(free);
  await button(page, "创建项目").click();
  await page.locator(".desk-project[title='" + free + "']").waitFor({timeout:120000});
  await button(page, "需求与开发").click();
  await button(p, "启用 SDD").waitFor();
  assert(!fs.existsSync(free + "/specs"));
  console.log("PASS new free project defaults to opt-in, inspection writes no specs");
}

(async () => {
  provider.listen(0, "127.0.0.1");
  await once(provider, "listening");
  fs.mkdirSync(data);
  fs.mkdirSync(start);
  fs.writeFileSync(data + "/settings.json", JSON.stringify({
    vm:{backend:"qemu", defaultExecution:"host"},
    dreamEnabled:false, models:[{name:"gpt-4o", apiFormat:"openai", default:true, apiKey:"unused",
      baseUrl:"http://127.0.0.1:" + provider.address().port}],
  }));
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH});
  try {
    await run(browser, start, create);
    await run(browser, anchor, resume);
  } finally {
    provider.close();
    await browser.close();
    if (!fs.existsSync(data + "/vm-supervisors/default") &&
        (!fs.existsSync(disk + "/state.json") || JSON.parse(fs.readFileSync(disk + "/state.json")).state.toLowerCase() === "stopped"))
      fs.rmSync(home, {recursive:true, force:true});
    else console.error("Retained", home);
  }
})().catch(e => { provider.close(); console.error(e); process.exitCode = 1; });
