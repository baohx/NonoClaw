// Run from the repo root after building the debug CLI and frontend.
// Requires Node 20+ and Playwright. Set CHROMIUM_PATH to use a system browser.
// All model traffic and project writes use a disposable local fixture.
const { chromium } = require("playwright"),
  fs = require("node:fs"),
  http = require("node:http"),
  assert = require("node:assert/strict"),
  { spawn } = require("node:child_process");
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(f) {
  for (let i = 0; i < 160; i++) {
    if (await f()) return;
    await wait(75);
  }
  throw Error("timeout " + f);
}
async function listen(s) {
  await new Promise((r) => s.listen(0, "127.0.0.1", r));
  return s.address().port;
}
(async () => {
  const home = fs.mkdtempSync("/tmp/ncbg-"),
    project = home + "/project";
  fs.mkdirSync(project);
  let count = 0,
    release = [];
  const mock = http.createServer((req, res) => {
    req.resume();
    let n = ++count;
    console.log("provider", n, req.url);
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    const delta = (content, finish_reason = null) =>
      res.write(
        "data: " +
          JSON.stringify({
            id: "test",
            model: "gpt-4o",
            object: "chat.completion.chunk",
            choices: [
              {
                index: 0,
                delta: { role: "assistant", content },
                finish_reason,
              },
            ],
          }) +
          "\n\n",
      );
    if (n === 4 || n === 6) {
      const delta = {
        role: "assistant",
        tool_calls: [
          {
            index: 0,
            id: "call_ask",
            type: "function",
            function: {
              name: n === 6 ? "Write" : "AskUserQuestion",
              arguments: JSON.stringify(
                n === 6
                  ? {
                      file_path: project + "/forbidden.txt",
                      content: "must not be written",
                    }
                  : { question: "confirm-choice", options: ["yes", "no"] },
              ),
            },
          },
        ],
      };
      for (const [part, finish_reason] of [
        [delta, null],
        [{}, "tool_calls"],
      ])
        res.write(
          "data: " +
            JSON.stringify({
              id: "test",
              model: "gpt-4o",
              object: "chat.completion.chunk",
              choices: [{ index: 0, delta: part, finish_reason }],
            }) +
            "\n\n",
        );
      res.end("data: [DONE]\n\n");
      return;
    }
    delta("firstpart" + n);
    release[n] = () => {
      delta("secondpart" + n);
      delta("", "stop");
      res.end("data: [DONE]\n\n");
    };
  });
  const endpoint = await listen(mock);
  const probe = http.createServer(),
    port = await listen(probe);
  probe.close();
  fs.writeFileSync(
    home + "/settings.json",
    JSON.stringify({
      dreamEnabled: false,
      vm: { defaultExecution: "host" },
      models: [
        {
          name: "gpt-4o",
          default: true,
          apiFormat: "openai",
          apiKey: "test",
          baseUrl: "http://127.0.0.1:" + endpoint,
        },
      ],
    }),
  );
  const url = "http://127.0.0.1:" + port;
  const server = spawn(
    process.cwd() + "/rust/target/debug/nonoclaw",
    ["--no-open", "--serve-http", "127.0.0.1:" + port],
    {
      cwd: project,
      env: {
        PATH: process.env.PATH,
        HOME: home,
        NONOCLAW_HOME: home,
        NONOCLAW_DESKTOP_PIPE: "1",
        NONOCLAW_DATA_DIR: process.cwd(),
        NO_PROXY: "127.0.0.1",
      },
    },
  );
  let logs = "";
  for (const source of [server.stdout, server.stderr])
    source.on("data", (data) => (logs += data));
  let browser;
  try {
    await until(() =>
      fetch(url).then(
        (r) => r.ok,
        () => false,
      ),
    );
    browser = await chromium.launch({
      executablePath: process.env.CHROMIUM_PATH,
      args: ["--no-proxy-server"],
    });
    async function open(sid) {
      const p = await browser.newPage();
      p.on("pageerror", (e) => console.error(e.message));
      await p.addInitScript(() => {
        window.framesSeen = [];
        window.WebSocket = class extends WebSocket {
          constructor(...args) {
            super(...args);
            if (this.url.includes("/ws")) {
              window.sock = this;
              this.onFrame = (e) => framesSeen.push(JSON.parse(e.data));
              this.addEventListener("message", this.onFrame);
            }
          }
        };
      });
      await p.route("**/*", (r) =>
        r.request().url().startsWith(url) ? r.continue() : r.abort(),
      );
      await p.goto(url + (sid ? "/?session=" + sid : ""), {
        waitUntil: "domcontentloaded",
        timeout: 60000,
      });
      p.framesSeen = () => p.evaluate(() => framesSeen);
      p.send = (msg) => p.evaluate((m) => sock.send(JSON.stringify(m)), msg);
      p.has = (t) => p.evaluate((t) => document.body.innerText.includes(t), t);
      p.wait = async (t) => {
        try {
          await until(() => p.has(t));
        } catch (e) {
          console.log(
            (await p.framesSeen()).map((m) => [
              m.type,
              m.message || m.kind || m.session_id,
            ]),
            (await p.locator("body").innerText()).slice(-650),
          );
          throw e;
        }
      };
      await until(async () =>
        (await p.framesSeen()).some((m) => m.type === "info"),
      );
      return p;
    }
    const a = await open();
    const sid = (await a.framesSeen()).find(
      (m) => m.type === "info",
    ).session_id;
    await a.send({ type: "run", prompt: "run-one" });
    await a.wait("firstpart1");
    server.stdin.write("close\n");
    await until(() => logs.includes("NONOCLAW_BACKGROUND"));
    await a.send({ type: "run", prompt: "run-two" });
    await until(async () =>
      (await a.framesSeen()).some((m) => m.type === "run_queued"),
    );
    await a.evaluate(() => sock.close());
    await until(
      async () =>
        (await a.framesSeen()).filter((m) => m.type === "run_attached")
          .length === 2,
    );
    await a.wait("firstpart1");
    assert.equal(
      (await a.locator("body").innerText()).split("firstpart1").length,
      2,
    );
    await a.close();
    await wait(250);
    const b = await open(sid);
    await b.wait("firstpart1");
    await b.close();
    release[1]();
    await until(() => count === 2);
    const c = await open(sid),
      d = await open(sid);
    for (const p of [c, d]) {
      await p.wait("firstpart2");
      await p.wait("secondpart1");
    }
    release[2]();
    for (const p of [c, d]) await p.wait("secondpart2");
    await c.send({ type: "run", prompt: "run-three" });
    await d.wait("firstpart3");
    await c.close();
    await d.send({ type: "cancel" });
    await until(async () =>
      (await d.framesSeen()).some(
        (m) => m.type === "done" && m.stop_reason === "cancelled",
      ),
    );
    assert.equal(count, 3);
    await d.send({ type: "run", prompt: "run-four", harness_mode: "full" });
    await d.wait("confirm-choice");
    const ask = async (p) =>
      (await p.framesSeen()).find((m) => m.type === "question_required");
    await until(() => ask(d));
    const id = (await ask(d)).request_id;
    await d.close();
    const e = await open(sid),
      f = await open(sid);
    assert.equal((await ask(e)).request_id, id);
    await e.send({ type: "question_answer", request_id: id, answer: "yes" });
    await f.wait("firstpart5");
    assert(
      (await f.framesSeen()).some(
        (m) => m.type === "prompt_resolved" && m.request_id === id,
      ),
    );
    await e.close();
    await f.close();
    release[5]();
    await wait(700);
    const g = await open(sid);
    await g.wait("secondpart5");
    assert(
      !(await g.framesSeen()).some(
        (m) => m.type === "run_attached" || m.type === "question_required",
      ),
    );
    assert.equal(count, 5);
    await g.send({ type: "set_permission_mode", mode: "default" });
    await g.send({ type: "run", prompt: "run-five" });
    const permission = async (p) =>
      (await p.framesSeen()).find((m) => m.type === "permission_required");
    await until(() => permission(g));
    const rid = (await permission(g)).request_id;
    await g.close();
    const h = await open(sid);
    assert.equal((await permission(h)).request_id, rid);
    await h.send({
      type: "permission_decision",
      request_id: rid,
      decision: "deny",
    });
    await until(() => count === 7);
    release[7]();
    await h.wait("secondpart7");
    assert(!fs.existsSync(project + "/forbidden.txt"));
    server.stdin.write("quit\n");
    await until(() => server.exitCode === 0);
    console.log("PASS");
  } catch (e) {
    console.error(logs.slice(-1300));
    throw e;
  } finally {
    await browser?.close();
    if (server.exitCode === null) server.kill();
    mock.closeAllConnections();
    mock.close();
    fs.rmSync(home, { recursive: true, force: true });
  }
})().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
