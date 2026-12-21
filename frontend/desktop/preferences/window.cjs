const { BrowserWindow, dialog, shell } = require("electron");
const path = require("node:path");
const { pathToFileURL } = require("node:url");
const { execFileSync } = require("node:child_process");
const storage = require("./storage.cjs");

module.exports = function bindDesktop(parent, origin, bin, env, home) {
  let settings;
  let dirty = false;
  const file = path.join(home, "settings.json");
  function backend(action, input = "") {
    try {
      const data = execFileSync(bin, ["--desktop-config", action], {
        env,
        encoding: "utf8",
        input,
        timeout: 10000,
        stdio: ["pipe", "pipe", "pipe"],
        windowsHide: true,
      });
      return JSON.parse(data);
    } catch {
      throw Error("无法调用本地配置服务，请确认桌面端和 CLI 为同一版本。");
    }
  }

  function local(event) {
    if (
      event.senderFrame !== parent.webContents.mainFrame ||
      new URL(event.senderFrame.url).origin !== origin
    )
      throw Error("无效窗口");
  }
  parent.webContents.ipc.handle("open-wiki", async (event) => {
    local(event);
    const root = backend("wiki").path;
    if (path.resolve(root) !== path.resolve(home, "wiki"))
      throw Error("知识库路径不一致");
    const note = path.join(root, "index.md");
    try {
      if (
        !(await require("electron").app.getApplicationNameForProtocol(
          "obsidian://",
        ))
      ) {
        shell.showItemInFolder(note);
        return "未检测到 Obsidian，已定位到知识库。";
      }
      await shell.openExternal(
        "obsidian://open?path=" + encodeURIComponent(note),
      );
    } catch {
      shell.showItemInFolder(note);
      return "请用 Obsidian 将这个目录作为仓库打开。";
    }
  });
  parent.webContents.ipc.handle("open-preferences", async (event) => {
    local(event);
    if (settings && !settings.isDestroyed()) {
      settings.focus();
      return;
    }
    const light = parent.getBackgroundColor().toLowerCase() === "#ffffff";
    const page = pathToFileURL(path.join(__dirname, "index.html"));
    page.searchParams.set("theme", light ? "light" : "dark");
    const win = (settings = new BrowserWindow({
      parent,
      width: 1010,
      height: 770,
      minWidth: 720,
      minHeight: 500,
      title: "NonoClaw · 全局设置",
      autoHideMenuBar: true,
      backgroundColor: light ? "#ffffff" : "#212121",
      webPreferences: {
        sandbox: true,
        contextIsolation: true,
        nodeIntegration: false,
        preload: path.join(__dirname, "preload.cjs"),
      },
    }));
    const wc = win.webContents;
    wc.setWindowOpenHandler(() => ({ action: "deny" }));
    wc.on("will-navigate", (e) => e.preventDefault());
    function check(e) {
      if (e.senderFrame !== wc.mainFrame || e.senderFrame.url !== page.href)
        throw Error("无效设置页面");
    }
    dirty = false;
    wc.ipc.on("settings-dirty", (e, value) => {
      check(e);
      dirty = value;
    });
    win.on("close", e => {
      if (!canCloseSettings()) e.preventDefault();
    });
    wc.ipc.handle("settings-load", (e) => {
      check(e);
      return { ...backend("schema"), ...storage.read(file), file };
    });
    wc.ipc.handle("settings-save", (e, text, revision) => {
      check(e);
      const result = backend("validate", text);
      if (result.error) throw Error(result.error);
      const errors = result.diagnostics.filter((d) => d.severity === "error");
      if (errors.length) throw Error(errors.map((d) => d.message).join(" · "));
      const warnings = result.diagnostics.filter((d) => d.severity === "warning");
      if (
        warnings.length &&
        dialog.showMessageBoxSync(win, {
          type: "warning",
          message: "配置检查有提示，仍要保存吗？",
          detail: warnings.map((d) => d.message).join("\n"),
          buttons: ["继续编辑", "保存"],
          cancelId: 0,
        }) === 0
      )
        return null;
      const next = storage.save(file, text, revision);
      dirty = false;
      return {
        revision: next,
        info: result.diagnostics.filter((d) => d.severity === "info").map((d) => d.message),
      };
    });
    await win.loadURL(page.href);
  });

  function canCloseSettings() {
    if (!dirty || !settings || settings.isDestroyed()) return true;
    return dialog.showMessageBoxSync(settings, {
      type: "question",
      message: "放弃尚未保存的修改？",
      buttons: ["继续编辑", "放弃"],
      cancelId: 0,
    }) === 1;
  }
  return () => {
    if (!canCloseSettings()) return false;
    if (settings && !settings.isDestroyed()) settings.destroy();
    return true;
  };
};
