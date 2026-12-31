import { version } from "../../package.json";
import { openDesktop } from "../desktop";
import { toggleTheme, useTheme } from "../theme";
import { sessionLabel } from "../sessionLabel";
import { useEffect, useRef, useState } from "react";
import { useStore } from "../store";
import { Icon, Paw } from "./Icon";

interface Props {
  onNew: () => void;
  onOpenSessions: () => void;
  onShowQr: () => void;
  onWorkspace: () => void;
}

export default function StatusBar({ onNew, onOpenSessions, onShowQr, onWorkspace }: Props) {
  const dark = useTheme() === "dark";
  const themeLabel = dark ? "切换到浅色主题" : "切换到深色主题";
  const [open, setOpen] = useState(false);
  const menu = useRef<HTMLDivElement>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const leftHidden = useStore(s => s.leftRailCollapsed);
  const rightHidden = useStore(s => s.insightCollapsed);
  const title = useStore(s => {
    const session = s.sessions.find(item => item.id === s.sessionId);
    return session ? sessionLabel(session) : "新对话";
  });
  const status = useStore(s => s.connectionStatus);
  const label = useStore(s => s.breathLabel);
  const compacting = useStore(s => s.compacting);
  const mobile = useStore(s => s.hasMobileAccessToken);
  const hidden = useStore(s => s.toolsHidden);
  const tokens = useStore(s => s.inputTokens + s.cacheReadTokens + s.cacheWriteTokens + s.outputTokens);
  const state = useStore.getState;
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!menu.current?.contains(event.target as Node)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.preventDefault(); setOpen(false); toggle.current?.focus(); }
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  return <header className="deskbar">
    <div className={leftHidden ? "desk-brand folded" : "desk-brand"}>
      {!leftHidden && <strong><Paw size={20}/><span className="desk-name">NonoClaw <span className="desk-version">v{version}</span></span></strong>}
      <button title="切换侧栏" aria-label="切换侧栏" onClick={() => state().toggleLeftRail()}><Icon name="panel"/></button>
    </div>
    <div className="desk-title" title={title}>{title}</div>
    {status !== "connected" || compacting || (label && label !== "idle" && label !== "Ready") ?
      <span className="desk-state">{status !== "connected" ? "正在连接…" : compacting ? "压缩中…" : label}</span> : null}
    {leftHidden && <button title="新对话" onClick={onNew}><Icon name="write"/></button>}
    <button title={themeLabel} aria-label={themeLabel} onClick={toggleTheme}>
      <Icon name={dark ? "sun" : "moon"}/>
    </button>
    <button title="运行详情" aria-label="运行详情" aria-pressed={!rightHidden} onClick={() => state().toggleInsight()}><Icon name="panel"/></button>
    <div ref={menu} className="desk-more">
      <button ref={toggle} title="更多" aria-label="更多" aria-expanded={open} onClick={() => setOpen(!open)}><Icon name="more"/></button>
      {open && <div className="desk-menu" onClick={() => setOpen(false)}>
        <button onClick={onOpenSessions}><Icon name="search"/>搜索对话</button>
        <button onClick={onWorkspace}><Icon name="files"/>项目文件与 Git</button>
        <button onClick={() => state().setToolsHidden(!hidden)}><Icon name="tool"/>{hidden ? "展开工具调用" : "收起工具调用"}</button>
        <hr/>
        <button onClick={() => state().setShowGovernance(true)}><Icon name="branch"/>执行轨迹</button>
        <button onClick={() => state().setShowApiLog(true)}><Icon name="log"/>API 日志</button>
        <button onClick={() => state().setShowVmScreen(true)}><Icon name="screen"/>虚拟机屏幕</button>
        <button onClick={() => state().setShowVideoStudio(true)}><Icon name="video"/>视频工作室</button>
        {(mobile || window.nonoDesktop?.mobileTunnel) && <button onClick={onShowQr}><Icon name="phone"/>手机访问</button>}
        {window.nonoDesktop && <>
          <hr/>
          <button onClick={() => openDesktop("wiki")}><Icon name="book"/>知识库</button>
          <button onClick={() => openDesktop("settings")}><Icon name="settings"/>全局设置</button>
        </>}
        <hr/><small>本次会话 · {tokens.toLocaleString()} tokens</small>
        <small>NonoClaw v{version}</small>
      </div>}
    </div>
  </header>;
}
