import { useEffect, useRef, useState } from "react";
import type Rfb from "@novnc/novnc";
import { getBrowserAccessToken } from "../security";

interface VmScreenInstance {
  name: string;
  backend: string;
  state: string;
  reachable: boolean;
  vnc: string | null;
}

interface VmScreenList {
  instances: VmScreenInstance[];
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
  const holder = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    let alive = true;
    (async () => {
      try {
        const res = await fetch(vmScreenUrl("/api/vm/screen"));
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data: VmScreenList = await res.json();
        if (!alive) return;
        setList(data);
        const first = data.instances.find((i) => i.reachable);
        if (first) setSelected(first.name);
      } catch (e) {
        if (!alive) return;
        setError(e instanceof Error ? e.message : String(e));
      }
    })();
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    if (!selected || !holder.current) return;
    let client: Rfb | null = null;
    let cancelled = false;
    setStatus("Connecting…");
    import("@novnc/novnc").then(({ default: RFB }) => {
      if (cancelled || !holder.current) return;
      client = new RFB(holder.current, wsUrl(selected), {
        wsProtocols: ["binary"],
      });
      client.scaleViewport = true;
      const onConnect = () => setStatus(null);
      const onDisconnect = (e: CustomEvent) => {
        const detail = e.detail as { clean?: boolean } | undefined;
        setStatus(detail?.clean ? "Disconnected." : "Connection lost.");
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
        className="dialog vm-screen-drawer"
        style={{ maxWidth: 1060, height: "88vh", display: "flex", flexDirection: "column" }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="dialog__eyebrow mint">vm screen</div>
        <div className="api-log-header">
          <div className="dialog__title">VM Screen Viewer</div>
          <div className="api-log-header__actions">
            <button className="btn btn--ghost" onClick={onClose}>
              Close
            </button>
          </div>
        </div>

        {error && <div className="api-log-error">{error}</div>}

        <div className="vm-screen-body">
          <div className="vm-screen-list">
            {list?.instances.map((i) => (
              <button
                key={i.name}
                className={`api-log-entry${selected === i.name ? " api-log-entry--active" : ""}${
                  i.reachable ? "" : " vm-screen-entry--off"
                }`}
                onClick={() => setSelected(i.reachable ? i.name : null)}
                disabled={!i.reachable}
                title={i.vnc ?? undefined}
              >
                <span className="vm-screen-entry__name">{i.name}</span>
                <span className="vm-screen-entry__meta">
                  <span>{i.backend}</span>
                  <span>{i.state}</span>
                </span>
              </button>
            ))}
            {list && list.instances.length === 0 && (
              <div className="api-log-note">No VM instances. Start one with the vm tool first.</div>
            )}
          </div>
          <div className="vm-screen-view">
            {status && <div className="vm-screen-status">{status}</div>}
            <div ref={holder} className="vm-screen-canvas" />
          </div>
        </div>
      </div>
    </div>
  );
}
