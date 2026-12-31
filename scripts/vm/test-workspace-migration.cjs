// Linux QEMU + Playwright. Prepare a private ~/.nc-migrate-proof-XXXXXX with
// a project copy, isolated settings and a stopped VM copy under the new
// projects/<path-key>/vm/default. Use independent files, never hard links.
// PROOF_HOME=... NODE_PATH=... CHROMIUM_PATH=... node scripts/vm/test-workspace-migration.cjs [todolist]
// The fixture is modified and retained for inspection. No Git network operations.
const assert = require("node:assert/strict");
const { spawn, execFileSync } = require("node:child_process");
const { randomUUID } = require("node:crypto");
const { once } = require("node:events");
const fs = require("node:fs");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");
const { setTimeout: sleep } = require("node:timers/promises");

const home = process.env.PROOF_HOME;
assert(home && path.dirname(home) === os.homedir() && /^\.nc-migrate-proof-[a-zA-Z0-9]{6,}$/.test(path.basename(home)),
  "PROOF_HOME must be a private ~/.nc-migrate-proof-XXXXXX fixture");
const name = process.argv[2] || "todolist";
assert.match(name, /^[a-zA-Z0-9_-]+$/);
const cwd = home + "/" + name;
const data = home + "/.nonoclaw";
const project = data + "/projects/" + cwd.slice(1).replaceAll("/", "-");
const hybrid = project + "/vm/default";
const repo = path.resolve(__dirname, "../..");
const cli = process.env.NONOCLAW_CLI || repo + "/rust/target/debug/nonoclaw";
const assets = process.env.NONOCLAW_VM_DIR || os.homedir() + "/.nonoclaw/vm";
const env = {
  HOME: home, NONOCLAW_HOME: data, NONOCLAW_VM_DIR: assets, NONOCLAW_DATA_DIR: repo,
  NONOCLAW_VM_GITHUB_AUTH: "off", NONOCLAW_DESKTOP_PIPE: "1", LANG: "C.UTF-8", PATH: process.env.PATH,
};
const read = p => fs.readFileSync(p, "utf8");
const json = p => JSON.parse(read(p));
const state = dir => json(dir + "/state.json");

function checkFixture() {
  assert.equal(fs.statSync(home).mode & 0o077, 0);
  assert.equal(fs.statSync(home).uid, process.getuid());
  assert.equal(fs.realpathSync(home), home);
  for (const entry of fs.readdirSync(home, { recursive: true, withFileTypes: true })) {
    const file = path.join(entry.parentPath, entry.name);
    assert(entry.isDirectory() || (entry.isFile() && fs.statSync(file).nlink === 1), "Unsafe fixture entry: " + file);
  }
  const { vm } = json(data + "/settings.json");
  assert(vm.backend === "qemu" && vm.workspaceMode === "isolated" && vm.defaultExecution === "vm" && !vm.assetsDir);
  assert(fs.statSync(cwd + "/.git").isDirectory() && fs.statSync(hybrid + "/rootfs.img").isFile());
  assert(state(hybrid).backend === "Qemu" && state(hybrid).state === "Stopped");
  assert(!fs.existsSync(hybrid + "/qemu.pid") && !fs.existsSync(data + "/vm-supervisors/default"));
  fs.accessSync(assets + "/ssh_key", fs.constants.R_OK);
}

function guest(dir, command) {
  const { ssh_port, started_project, state: status } = state(dir);
  assert.equal(status, "Running");
  assert.equal(started_project, cwd);
  const pid = read(dir + "/qemu.pid").trim();
  assert.match(pid, /^\d+$/);
  const args = read("/proc/" + pid + "/cmdline").split("\0");
  assert(args.includes("file=" + dir + "/rootfs.img,format=raw,if=virtio"));
  assert(args.some(arg => arg.includes("hostfwd=tcp:127.0.0.1:" + ssh_port + "-:22,")));
  return execFileSync("ssh", ["-F", "/dev/null", "-i", assets + "/ssh_key", "-p", String(ssh_port),
    "-o", "StrictHostKeyChecking=yes", "-o", "UserKnownHostsFile=" + dir + "/known_hosts",
    "-o", "BatchMode=yes", "root@127.0.0.1", "set -eu; cd /workspace/" + name + "; " + command],
    { env, timeout: 30000, encoding: "utf8" }).trimEnd();
}

async function until(check, label) {
  const deadline = Date.now() + 600000;
  while (!check()) {
    if (Date.now() > deadline) throw Error("Timeout waiting for " + label);
    await sleep(300);
  }
}

async function exercise(page, url) {
  let current, git, tree, session;
  const requests = [], changes = [];
  page.on("websocket", socket => {
    socket.on("framesent", ({ payload }) => {
      const m = JSON.parse(payload);
      if (m.type === "migrate_workspace") requests.push(m.action);
    });
    socket.on("framereceived", ({ payload }) => {
      const m = JSON.parse(payload);
      if (m.type === "info") session = m.session_id;
      if (m.type === "workspace_migration") {
        changes.push(m);
        current = git = tree = session = undefined;
      }
      if (m.type === "projects_list") current = m.projects.find(p => p.path === cwd);
      if (m.type === "file_tree" && m.root === cwd) tree = m.entries;
      if (m.type === "project_info" && m.info.cwd === cwd) git = m.info.git;
      if (m.type === "git_status" && m.cwd === cwd) git = m.git;
      if (m.type === "error") console.error(m.operation, m.message);
    });
  });
  async function ready(mode) {
    await until(() => current?.mode === mode && session && tree && git?.state === "ready", mode + " VM Git and files");
    assert.equal(git.source, "vm");
    assert.equal(!!current.can_rollback, mode === "native");
    assert.equal(await page.locator(".desk-project small").textContent(), mode === "native" ? "VM 原生" : "混合");
    console.log("Ready", mode, git.head, tree.length, "entries");
  }
  async function change(mode, title, confirmation, disk) {
    const previousSession = session;
    await page.locator(".desk-project").click();
    const dialog = page.getByRole("dialog");
    const button = name => dialog.getByRole("button", { name, exact: true });
    await button(title).click();
    if (mode === "native") fs.writeFileSync(host, "last host edit");
    await button(confirmation).click();
    const error = dialog.getByRole("alert");
    const done = button("完成");
    await done.or(error).waitFor({ timeout: 600000 });
    if (await error.isVisible()) throw Error(await error.innerText());
    const result = changes.at(-1);
    assert.equal(result.cwd, cwd);
    assert.equal(result.mode, mode);
    assert.equal(result.archive, disk + "/rootfs.img");
    assert.equal(await dialog.locator("code").textContent(), result.archive);
    assert.equal(state(disk).state, "Stopped");
    await done.click();
    await ready(mode);
    assert.equal(session, previousSession, "switch must resume the same session");
  }

  await page.goto(url, { waitUntil: "domcontentloaded" });
  // A project may itself include frontend/dist. Only NonoClaw should load.
  await page.locator(".desk-project").waitFor({ state: "attached", timeout: 30000 });
  await ready("hybrid");
  const base = git.head;
  const probe = "nc-proof-" + randomUUID();
  const commit = "git -c core.hooksPath=/dev/null -c user.name=Proof -c user.email=proof@example.invalid commit --no-gpg-sign --only";
  const host = cwd + "/" + probe + "-host";
  fs.writeFileSync(host, "host", { flag: "wx" });
  guest(hybrid, `git switch -qc ${probe}
    echo base > ${probe}
    git add -f -- ${probe}
    ${commit} -qm hybrid -- ${probe}
    echo staged > ${probe}
    git add -- ${probe}
    echo unstaged > ${probe}
    printf untracked > ${probe}-guest
    echo ${probe} > /root/${probe}`);
  const guestFile = cwd + "/" + probe + "-guest";
  await until(() => fs.existsSync(guestFile) && read(guestFile) === "untracked"
    && guest(hybrid, "cat " + probe + "-host 2>/dev/null || true") === "host", "two-way hybrid sync");
  function snapshot(dir) {
    return guest(dir, `git fsck --connectivity-only --no-dangling >/dev/null
      git rev-parse HEAD HEAD^
      git branch --show-current
      git show-ref
      git rev-list --all --parents | sort | sha256sum
      git ls-files --stage | sha256sum
      git diff --binary --no-ext-diff | sha256sum
      git status --porcelain=v1 -uall | sha256sum
      git status --porcelain=v1 -- ${probe} ${probe}-guest
      git show :${probe}
      cat ${probe}
      sha256sum /root/${probe} ${probe}-guest`);
  }
  const before = snapshot(hybrid);
  const head = before.split("\n")[0];
  assert(before.startsWith(head + "\n" + base + "\n" + probe + "\n"));
  assert(before.includes("MM " + probe + "\n?? " + probe + "-guest\nstaged\nunstaged\n"));
  console.log("PASS hybrid bidirectional sync, original HEAD", base, "VM-only HEAD", head);

  await change("native", "迁移到 VM 原生", "确认迁移", hybrid);
  const { id } = json(project + "/workspace-migration.json");
  assert.match(id, /^[a-f0-9-]+$/);
  const native = data + "/native-vms/.migrations/" + id + "/default";
  assert.equal(fs.statSync(native + "/rootfs.img").nlink, 1);
  assert.equal(git.head, head);
  assert.equal(guest(native, "cat " + probe + "-host"), "last host edit");
  assert.equal(snapshot(native), before);
  console.log("PASS native disk, history, index, unstaged and untracked files");

  const late = probe + "-native";
  guest(native, `echo committed > ${late}; git add -f -- ${late}; ${commit} -qm native -- ${late}; echo modified > ${late}`);
  const archiveHead = guest(native, "git rev-parse HEAD");
  assert.notEqual(archiveHead, head);
  const outside = probe + "-outside";
  fs.writeFileSync(cwd + "/" + outside, "outside", { flag: "wx" });
  current = git = tree = undefined;
  await page.reload({ waitUntil: "domcontentloaded" });
  await ready("native");
  assert.equal(git.head, archiveHead);
  assert(tree.some(file => file.path === late) && !tree.some(file => file.path === outside));
  await sleep(4000); // Give the two-pass desktop watcher time to detect edits in both directions.
  assert(!fs.existsSync(cwd + "/" + late));
  guest(native, "test ! -e " + outside);
  fs.unlinkSync(cwd + "/" + outside);
  console.log("PASS native-only tree and Git after reconnect");

  await change("hybrid", "回滚到混合模式", "确认回滚", native);
  assert.equal(git.head, head);
  assert.equal(guest(hybrid, "cat " + probe + "-host"), "last host edit");
  assert.equal(snapshot(hybrid), before);
  assert.deepEqual(requests, ["migrate", "rollback"]);
  assert.equal(changes.length, 2);
  const archived = file => execFileSync("/usr/sbin/debugfs", ["-R", "cat /workspace/" + name + "/" + file,
    native + "/rootfs.img"], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
  assert.equal(archived(late), "modified");
  assert.equal(archived(".git/refs/heads/" + probe), archiveHead);
  assert(!fs.existsSync(cwd + "/" + late));
  guest(hybrid, "test ! -e " + late + "; echo resumed > " + probe + "-guest");
  await until(() => read(guestFile).trim() === "resumed", "restored hybrid sync");
  console.log("PASS hybrid rollback, sync resumed, archived native commit and edit", archiveHead);
}

(async () => {
  checkFixture();
  const { chromium } = require("playwright");
  const probe = net.createServer().listen(0, "127.0.0.1");
  await once(probe, "listening");
  const address = "127.0.0.1:" + probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  const url = "http://" + address;
  const child = spawn(cli, ["--serve-http", address, "--no-open"], { cwd, env });
  const exit = once(child, "exit");
  let browser, log = "";
  for (const stream of [child.stdout, child.stderr]) stream.on("data", b => log = (log + b).slice(-3000));
  try {
    browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    const page = await browser.newPage({ serviceWorkers: "block", viewport: { width: 1300, height: 860 } });
    await page.route("**/*", route => route.request().url().startsWith(url + "/") ? route.continue() : route.abort());
    for (let i = 0; ; ++i) {
      try { if ((await fetch(url)).ok) break; } catch {}
      if (child.exitCode !== null || i === 100) throw Error("CLI failed to start");
      await sleep(250);
    }
    await exercise(page, url);
  } catch (e) {
    console.error(log.replace(/[a-f0-9]{32,}/gi, "[id]"));
    throw e;
  } finally {
    await browser?.close();
    if (child.exitCode === null) child.stdin.write("quit\n");
    const status = await Promise.race([exit, sleep(150000, null, { ref: false })]);
    if (status?.[0] !== 0 || fs.existsSync(data + "/vm-supervisors/default")) {
      if (child.exitCode === null) child.stdin.end("force\n");
      console.error("Check isolated VM shutdown", home);
      process.exitCode = 1;
    }
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
