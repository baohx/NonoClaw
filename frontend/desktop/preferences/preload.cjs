const { contextBridge, ipcRenderer } = require("electron");
contextBridge.exposeInMainWorld("preferences", {
  load: () => ipcRenderer.invoke("settings-load"),
  save: (text, revision) => ipcRenderer.invoke("settings-save", text, revision),
  dirty: (value) => ipcRenderer.send("settings-dirty", value === true),
});
