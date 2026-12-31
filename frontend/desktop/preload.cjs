// The network renderer can only open fixed destinations. It cannot read or
// write settings. Only the isolated preferences page has that capability.
const { contextBridge, ipcRenderer } = require("electron");
if (process.isMainFrame) {
  contextBridge.exposeInMainWorld("nonoDesktop", {
    mobileTunnel: action => ipcRenderer.invoke("mobile-tunnel", action),
    chooseFolder: () => ipcRenderer.invoke("choose-folder"),
    settings: () => ipcRenderer.invoke("open-preferences"),
    wiki: () => ipcRenderer.invoke("open-wiki"),
  });
}
