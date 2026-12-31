import { useEffect, useRef, useState } from "react";
import type Rfb from "@novnc/novnc";
import { getBrowserAccessToken } from "../security";
import { useStore } from "../store";

interface VmScreenInstance {
  name: string;
  backend: string;
  state: string;
  reachable: boolean;
  vnc: string | null;
}

interface VmScreenList {
  instances: VmScreenInstance[];
  conflicts?: { files: Record<string, string>; recovery: string } | null;
}

function vmScreenUrl(path: string): string {
  const token = getBrowserAccessToken(window.location.search);
  return token ? `${path}?token=${encodeURIComponent(token)}` : path;
}

function wsUrl(name: string): string {
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  const token = getBrowserAccessToken(window.location.search);
  const params = new URLSearchParams({ name });
  if (token) params.set("token", token);
  return `${proto}//${window.location.host}/api/vm/screen/ws?${params}`;
}

export default function VmScreenDrawer({ onClose }: { onClose: () => void }) {
  const [list, setList] = useState<VmScreenList | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [size, setSize] = useState(96);
  const [maximized, setMaximized] = useState(false);
  const openError = useStore((s) => s.vmScreenError);
  const clearOpenError = useStore((s) => s.setVmScreenError);
  const holder = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    let alive = true;
    let timer: number | undefined;
    async function refresh() {
      try {
        const res = await fetch(vmScreenUrl("/api/vm/screen"));
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data: VmScreenList = await res.json();
        if (!alive) return;
        setError(null);
        setList(data);
        const first = data.instances.find((i) => i.reachable);
        if (first) setSelected(current => current ?? first.name);
      } catch (e) {
        if (!alive) return;
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        if (alive) timer = window.setTimeout(refresh, 4000);
      }
    }
    void refresh();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, []);

  useEffect(() => {
    if (!selected || !holder.current) return;
    let client: Rfb | null = null;
    let cancelled = false;
    setStatus("正在连接…");
    import("@novnc/novnc").then(({ default: RFB }) => {
      if (cancelled || !holder.current) return;
      client = new RFB(holder.current, wsUrl(selected), {
        wsProtocols: ["binary"],
      });
      client.scaleViewport = true;
      const onConnect = () => setStatus(null);
      const onDisconnect = (e: CustomEvent) => {
        const detail = e.detail as { clean?: boolean } | undefined;
        setStatus(detail?.clean ? "已断开连接" : "连接中断");
      };
      client.addEventListener("connect", onConnect);
      client.addEventListener("disconnect", onDisconnect);
    });
    return () => {
      cancelled = true;
      if (client) {
        client.disconnect();
        if (holder.current) holder.current.innerHTML = "";
      }
    };
  }, [selected]);

  return (
    <div className="dialog-overlay" onClick={onClose}>
      <div
        className={`dialog vm-screen-drawer${maximized ? " is-maximized" : ""}`}
        style={{ width: maximized ? "100%" : `${size}%`, maxHeight: maximized ? "100%" : `${size}%` }}
        role="dialog"
        aria-modal="true"
        aria-label="VM Screen Viewer"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="vm-screen-toolbar">
          <strong>VM Screen Viewer</strong>
          {!!list?.instances.length && (
            <select
              aria-label="虚拟机实例"
              value={selected ?? ""}
              onChange={(e) => setSelected(e.target.value)}
            >
              {!selected && <option value="" disabled>没有运行中的实例</option>}
              {list.instances.map((i) => (
                <option key={i.name} value={i.name} disabled={!i.reachable} title={i.vnc ?? undefined}>
                  {i.name} · {i.backend} · {i.state}
                </option>
              ))}
            </select>
          )}
          <div className="vm-screen-controls">
            <label>
              <input
                aria-label="查看器大小"
                type="range"
                min={60}
                max={100}
                step={2}
                value={maximized ? 100 : size}
                onChange={(e) => {
                  setMaximized(false);
                  setSize(e.target.valueAsNumber);
                }}
              />
              {maximized ? 100 : size}%
            </label>
            <button onClick={() => { setSize(96); setMaximized(false); }}>适应窗口</button>
            <button onClick={() => setMaximized(!maximized)}>
              {maximized ? "还原" : "铺满窗口"}
            </button>
            <button aria-label="关闭虚拟机屏幕" title="关闭" onClick={onClose}>×</button>
          </div>
        </div>
        {selected === "default" && list?.conflicts && (
          <details className="vm-sync-conflicts">
            <summary>有 {Object.keys(list.conflicts.files).length} 个历史冲突待自动同步，点击查看备份位置</summary>
            <p>同步时会先备份虚拟机版本，再按宿主机内容更新，无需手动合并。</p>
            {Object.entries(list.conflicts.files).map(([path, id]) => (
              <div key={path}><strong>{path}</strong> <code>{list.conflicts!.recovery}/{id}</code></div>
            ))}
          </details>
        )}
        <div className="vm-screen-view">
          <div ref={holder} className="vm-screen-canvas" />
          {openError && (
            <div className="vm-screen-status" role="alert">
              {openError}
              <button onClick={() => clearOpenError(null)}>知道了</button>
            </div>
          )}
          {!openError && ((error && !selected) || status || !selected) && (
            <div className="vm-screen-status" role="status">
              {error || status || (!list ? "正在加载…" : "暂无运行中的虚拟机，请先启动实例。")}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
