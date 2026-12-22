// Real QEMU + Chromium smoke test. Requires a built web UI, the debug CLI,
// Playwright, and an existing base image. Only reads a public GitHub repo.
// NODE_PATH=... CHROMIUM_PATH=... node scripts/vm/test-native-workspace.cjs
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
const home = fs.mkdtempSync(os.homedir() + "/.nc-native-test-");
const data = home + "/.nonoclaw", legacy = home + "/old", name = "Hello-World";
const anchor = data + "/native-workspaces/" + name;
const disk = data + "/native-vms/" + name + "/default";
const env = {
  HOME: home, NONOCLAW_HOME: data, NONOCLAW_DATA_DIR: repo, NONOCLAW_VM_DIR: assets,
  PATH: process.env.PATH, GH_CONFIG_DIR: process.env.GH_CONFIG_DIR || os.homedir() + "/.config/gh",
  DBUS_SESSION_BUS_ADDRESS: process.env.DBUS_SESSION_BUS_ADDRESS,
  XDG_RUNTIME_DIR: process.env.XDG_RUNTIME_DIR, HTTPS_PROXY: process.env.HTTPS_PROXY,
  NO_PROXY: "localhost,127.0.0.1", LANG: "C.UTF-8", NONOCLAW_DESKTOP_PIPE: "1",
};
const read = p => JSON.parse(fs.readFileSync(p));
function guest(command) {
  const port = read(disk + "/state.json").ssh_port;
  return execFileSync("ssh", ["-i", assets + "/ssh_key", "-p", String(port),
    "-o", "StrictHostKeyChecking=yes", "-o", "UserKnownHostsFile=" + disk + "/known_hosts",
    "-o", "BatchMode=yes", "root@127.0.0.1", "cd /workspace/" + name + " && " + command],
    { timeout: 20000, encoding: "utf8" }).trim();
}

function toolChecks() {
  fs.writeFileSync(anchor + "/nav.rs", "fn host_only_symbol() {}\n");
  guest("printf '%s\\n' 'fn guest_symbol() {}' 'fn caller() { guest_symbol(); }' > nav.rs");
  const position = {filePath:"nav.rs",line:1,character:4};
  const calls = [
    ["Read", {file_path:"README"}],
    ["Write", {file_path:"guest.txt", content:"before"}],
    ["Read", {file_path:"guest.txt"}],
    ["Edit", {file_path:"guest.txt",old_string:"before",new_string:"after"}],
    ["Glob", {pattern:"*.txt"}],
    ["Grep", {pattern:"after"}],
    ["Bash", {command:"pwd && cat guest.txt"}],
    ["LSP", {...position,operation:"documentSymbol"}],
    ["LSP", {...position,operation:"workspaceSymbol",query:"_symbol"}],
    ["LSP", {...position,operation:"goToDefinition"}],
    ["LSP", {...position,operation:"findReferences"}],
    ["LSP", {...position,operation:"documentSymbol",filePath:"host-only.txt"}],
    ["Read", {file_path:"../host-only.txt"}],
    ["Read", {file_path:"host-only.txt"}],
    ["Vm", {type:"destroy"}],
  ];
  const input = calls.map(([name, args], id) => JSON.stringify({
    jsonrpc:"2.0", id, method:"tools/call", params:{name,arguments:args}
  })).join("\n")+"\n";
  // This process needs no second GitHub bridge. The web backend owns the guest.
  const output = execFileSync(cli, ["--mcp-serve"], {env:{...env,NONOCLAW_VM_GITHUB_AUTH:"off"},
    cwd:anchor, input, encoding:"utf8",timeout:65000});
  const results = output.trim().split("\n").filter(l => l.startsWith("{")).map(l => JSON.parse(l).result);
  assert.equal(results.length, calls.length);
  results.forEach((r,i) => assert.equal(r?.isError,i >= 11, calls[i][0] + ": " + JSON.stringify(r)));
  const text = i => results[i].content[0].text;
  assert.match(text(0), /Hello World/i);
  assert.match(text(2), /before/);
  for (const i of [4,5]) assert.match(text(i), /guest.txt/);
  assert.match(text(6), /\/workspace\/Hello-World[\s\S]*after/);
  for (const i of [7,8,9,10]) {
    assert.match(text(i), /fn guest_symbol/);
    assert.doesNotMatch(text(i), /host_only_symbol/);
  }
  assert.match(text(10), /caller/);
  assert(!fs.existsSync(anchor+"/guest.txt"));
  guest("rm -- nav.rs");
  console.log("PASS six agent tools, four VM-only LSP operations, path rejection and VM disk protection");
}

async function exercise(page, url) {
  const messages = [];
  let next = 0;
  page.on("websocket", socket => socket.on("framereceived", ({ payload }) => {
    const m = JSON.parse(payload);
    if (["file_tree","project_sync","error","git_result"].includes(m.type))
      console.log(m.type, m.root || m.status || m.operation || "", m.message || "");
    if (["error","file_tree","project_info","git_result","projects_list"].includes(m.type)) messages.push(m);
  }));
  async function wait(type, match = () => true) {
    const deadline = Date.now() + 420000;
    while (Date.now() < deadline) {
      while (next < messages.length) {
        const m = messages[next++];
        if (m.type === type && match(m)) return m;
        if (m.type === "error") throw Error(m.operation + " " + m.message);
      }
      await sleep(100);
    }
    throw Error("timeout waiting for " + type);
  }
  // Keep the real browser ticket, socket and Rust project switch handler.
  await page.addInitScript(() => {
    window.WebSocket = class extends WebSocket {
      constructor(...args) { super(...args); window.testSocket = this; }
    };
  });
  const send = message => page.evaluate(m => window.testSocket.send(JSON.stringify(m)), message);
  const git = async (kind, args={}) => {
    await send({ type: "git_action", cwd: anchor, action: { kind, ...args } });
    const result = await wait("git_result");
    if (kind === "align") { assert.equal(result.ok, false); return; }
    assert(result.ok, result.message);
    return result.view;
  };
  await page.goto(url, { waitUntil: "domcontentloaded" });
  const initial = await wait("projects_list");
  assert(initial.projects.some(p => p.path === legacy && p.mode === "local"));
  await wait("file_tree", m => m.root === legacy);
  await page.locator(".desk-project").click();
  await page.getByRole("button", { name: "新建项目" }).click();
  assert.equal(await page.locator(".projecttree__modes [aria-pressed=true]").textContent(), "VM 原生");
  const source = "https://github.com/octocat/Hello-World.git";
  await page.getByPlaceholder("https://github.com/owner/repo.git").fill(source);
  assert.equal(await page.getByPlaceholder("my-project").inputValue(), name);
  await page.getByPlaceholder("仓库默认分支").fill("master");
  await page.getByRole("button", { name: "克隆到 VM" }).click();
  const created = await wait("projects_list", m => m.created_path === anchor);
  assert(created.projects.some(p => p.path === anchor && p.mode === "native"));
  const tree = await wait("file_tree", m => m.root === anchor);
  if (!tree.entries.length) await wait("error", () => false);
  assert(tree.entries.some(f => f.path === "README"), "missing checkout");
  assert(!fs.existsSync(anchor + "/.git") && !fs.existsSync(anchor + "/README"));
  const info = await wait("project_info", m => m.info.cwd === anchor);
  assert.equal(info.info.git.source, "vm");
  assert.equal(info.info.git.branch, "master");
  const head = guest("git rev-parse HEAD");
  assert.equal(guest("git config --local --get remote.origin.url"), source);
  assert.match(guest("cat README"), /Hello World/i);
  console.log("PASS public GitHub clone in QEMU", head);
  await send({type:"open_file",path:"README",force_code:false});
  for (let i=0; i<20 && !guest("pgrep -x nano || true"); ++i) await sleep(500);
  assert(guest("pgrep -x nano || true"), "editor missing on VM desktop");
  fs.writeFileSync(anchor + "/host-only.txt", "host");
  toolChecks();
  await git("align");
  const view = await git("inspect");
  assert.equal(view.head, head);
  assert.deepEqual(view.files.map(f => f.path), ["guest.txt"]);
  const staged = await git("stage", {version:view.version,paths:["guest.txt"]});
  const committed = await git("commit", {version:staged.version, message:"native smoke test", name:"Smoke Test",email:"test@example.invalid"});
  assert.notEqual(committed.head, head);
  guest("echo dirty > unsaved.txt");
  console.log("PASS editor, VM Git stage/commit, alignment blocked");
  await send({type:"create_project", name});
  await wait("error", m => m.operation === "create_project");
  await send({type:"create_project", name:"bad",source:"https://other.invalid/demo.git"});
  await wait("error", m => m.operation === "create_project");
  await send({type:"create_project",mode:"local",path:home+"/local"});
  await wait("file_tree", m=>m.root === home + "/local");
  assert.equal((await wait("project_info", m=>m.info.cwd === home+"/local")).info.git.source,"host");
  assert.equal(read(disk + "/state.json").state.toLowerCase(),"stopped");
  assert(!fs.existsSync(disk+"/sync-v2.json") && !fs.existsSync(anchor+"/guest.txt"));
  await send({type:"switch_project",path:anchor});
  const reloaded = await wait("file_tree", m => m.root === anchor);
  assert(reloaded.entries.some(f=>f.path === "unsaved.txt"));
  assert.equal(guest("git rev-parse HEAD"), committed.head);
  assert.equal(guest("cat unsaved.txt && test ! -e host-only.txt"), "dirty");
  assert.equal(fs.readFileSync(anchor+"/host-only.txt","utf8"),"host");
  console.log("PASS disk persistence, no host sync in either direction");
  await send({type:"create_project",name:"Empty"});
  const empty = await wait("file_tree", m=>m.root.endsWith("/native-workspaces/Empty"));
  assert.equal(empty.entries.length,0);
  assert.equal((await wait("project_info", m=>m.info.cwd === empty.root)).info.git.source,"vm");
  await send({type:"create_project",mode:"hybrid",path:home+"/hybrid"});
  await wait("file_tree", m=>m.root === home+"/hybrid");
  assert.equal((await wait("project_info",m=>m.info.cwd === home+"/hybrid")).info.git.source,"vm");
  fs.writeFileSync(home + "/hybrid/proof.txt", "hybrid");
  const deadline = Date.now() + 240000;
  while (true) {
    const projects = data + "/projects";
    const synced = fs.existsSync(projects) && fs.readdirSync(projects).some(p => {
      const manifest = path.join(projects, p, "vm/default/sync-v2.json");
      return p.endsWith("-hybrid") && fs.existsSync(manifest) && fs.readFileSync(manifest, "utf8").includes("proof.txt");
    });
    if (synced) break;
    if (Date.now() > deadline) throw Error("hybrid failed to synchronize");
    await sleep(1000);
  }
  await send({type:"switch_project",path:legacy});
  await wait("file_tree", m=>m.root === legacy);
  console.log("PASS legacy local, explicit local, default native empty, hybrid sync");
}
(async () => {
  const probe = net.createServer().listen(0, "127.0.0.1");
  await once(probe, "listening");
  const addr = "127.0.0.1:" + probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  fs.mkdirSync(data); fs.mkdirSync(legacy);
  fs.writeFileSync(data + "/settings.json", JSON.stringify({ vm:{backend:"qemu",defaultExecution:"host"},models:[{name:"test",apiKey:"unused",baseUrl:"http://127.0.0.1:1"}] }));
  const child = spawn(cli, ["--serve-http",addr,"--no-open"], {cwd:legacy,env});
  const exit = once(child,"exit");
  let browser;
  let log="";
  for (const channel of [child.stdout, child.stderr]) channel.on("data", b => log=(log+b.toString()).slice(-4000));
  try {
    browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH});
    const page = await browser.newPage({serviceWorkers:"block",viewport:{width:1300,height:860}});
    await page.route("**/*", r => r.request().url().startsWith("http://"+addr+"/") ? r.continue() : r.abort());
    for(let i=0;i<60;i++){
      try { if ((await fetch("http://"+addr)).ok) break; } catch {}
      if(child.exitCode !== null || i===59) throw Error("CLI failed to start");
      await sleep(250);
    }
    await exercise(page, "http://"+addr);
  } catch(e) {
    console.error(log.replace(/[a-f0-9]{32,}/gi,"[id]"));
    throw e;
  } finally {
    await browser?.close();
    if(child.exitCode===null) child.stdin.write("quit\n");
    const status = await Promise.race([exit, sleep(130000, null, {ref:false})]);
    if(status?.[0] === 0 && !fs.existsSync(data+"/vm-supervisors/default"))
      fs.rmSync(home, {recursive:true,force:true});
    else {
      console.error("Shutdown incomplete, retained",home);
      child.stdin.end("force\n");
      process.exitCode=1;
    }
  }
})().catch(e => { console.error(e); process.exitCode=1; });
