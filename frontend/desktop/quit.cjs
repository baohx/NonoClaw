const { createInterface } = require("node:readline");

// Keep the main window and its session alive until the backend confirms
// shutdown by exiting. A failed flush leaves the server available for retry.
module.exports = function guardQuit(proc, { app, BrowserWindow, dialog }, getWindow) {
  let phase = "idle";
  let progress;
  let backgroundDetail = "";
  const lines = createInterface({ input: proc.stdout, crlfDelay: Infinity });
  lines.on("line", line => {
    if (line === "NONOCLAW_SYNC_FAILED") failed();
    if (line.startsWith("NONOCLAW_BACKGROUND") && phase === "waiting") {
      backgroundDetail = line.slice("NONOCLAW_BACKGROUND".length).replace(/^\|/, "").trim();
      void background();
    }
  });
  proc.stdin.on("error", failed);

  function hideProgress() {
    if (progress && !progress.isDestroyed()) progress.destroy();
    progress = null;
  }

  function request(command) {
    phase = "waiting";
    const parent = getWindow();
    progress = new BrowserWindow({
      ...(parent && { parent, modal: true }),
      width: 370, height: 110, frame: false, resizable: false, closable: false,
      backgroundColor: "#212121", show: false,
      webPreferences: { sandbox: true, nodeIntegration: false, contextIsolation: true },
    });
    const win = progress;
    win.once("ready-to-show", () => {
      if (progress === win && !win.isDestroyed()) win.show();
    });
    const text = command === "force" ? "正在强制退出…" : "正在同步 VM 文件，请稍候…";
    const page = `<meta charset="utf-8"><style>body{display:grid;place-content:center;height:100%;margin:0;background:#212121;color:white;font:15px system-ui}</style>${text}`;
    void win.loadURL("data:text/html;charset=utf-8," + encodeURIComponent(page)).catch(() => {});
    if (!proc.stdin.writable) return failed();
    proc.stdin.write(command + "\n", err => { if (err) failed(); });
  }

  async function background() {
    phase = "deciding";
    hideProgress();
    const parent = getWindow();
    const { response } = await dialog.showMessageBox(...(parent ? [parent] : []), {
      type: "question", title: "NonoClaw", message: "还有任务正在执行或排队",
      detail: `${backgroundDetail || "检测到后台任务"}\n\n后台运行会隐藏窗口。再次打开 NonoClaw 可查看进度。请保持电脑开机。`,
      buttons: ["后台继续运行", "停止任务并退出", "取消"],
      defaultId: 0, cancelId: 2, noLink: true,
    }).catch(() => ({ response: 2 }));
    if (phase !== "deciding") return;
    if (response === 1) return request("quit");
    phase = "idle";
    if (response === 0) parent?.hide();
  }

  async function failed() {
    if (phase !== "waiting") return;
    phase = "deciding";
    hideProgress();
    const parent = getWindow();
    const options = {
      type: "warning",
      title: "NonoClaw",
      message: "未能确认 VM 文件已同步",
      detail: "强制退出可能导致宿主机缺少最新修改。取消退出会保留当前项目，已停止的任务不会自动恢复。",
      buttons: ["重新同步", "取消退出", "强制退出"],
      defaultId: 0, cancelId: 1, noLink: true,
    };
    const { response } = await dialog.showMessageBox(...(parent ? [parent] : []), options)
      .catch(() => ({ response: 1 }));
    if (phase !== "deciding") return;
    if (response === 0) request("quit");
    else if (response === 2) request("force");
    else phase = "idle";
  }

  proc.once("exit", (code, signal) => {
    const clean = phase === "waiting" && code === 0 && !signal;
    phase = "exited";
    hideProgress();
    if (!clean && getWindow()) {
      dialog.showErrorBox("NonoClaw", "后端意外退出，无法确认 VM 文件已同步。请重新启动并检查项目。");
    }
    app.quit();
  });

  return (event, allowBackground = false) => {
    if (phase === "exited") return;
    event.preventDefault();
    if (phase !== "idle") return;
    const parent = getWindow();
    if (parent && !parent.canCloseSettings()) return;
    request(allowBackground ? "close" : "quit");
  };
};
