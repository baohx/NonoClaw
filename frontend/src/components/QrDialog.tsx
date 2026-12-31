import { useCallback, useEffect, useRef, useState } from "react";
import type { TunnelAction, TunnelStatus } from "../desktop";
import { mobileAccessUrl } from "../security";
import { useStore } from "../store";
import QrCode from "./QrCode";

export default function QrDialog({ onClose }: { onClose: () => void }) {
  const tunnel = window.nonoDesktop?.mobileTunnel;
  const session = useStore(s => s.sessionId);
  const authorized = useStore(s => s.hasMobileAccessToken);
  const publicUrl = useStore(s => s.projectInfo?.public_url);
  const [status, setStatus] = useState<TunnelStatus>({ state: "starting" });
  const [copyNote, setCopyNote] = useState("");
  const request = useRef(0);
  const timer = useRef<number>();

  const control = useCallback(async function send(action: TunnelAction) {
    if (!tunnel) return;
    const id = ++request.current;
    window.clearTimeout(timer.current);
    if (action !== "status") {
      setStatus({ state: "starting", message: action === "stop" ? "正在关闭隧道…" : undefined });
    }
    try {
      const next = await tunnel(action);
      if (request.current !== id) return;
      setStatus(next);
      if (next.state === "starting" || next.state === "ready") {
        timer.current = window.setTimeout(() => send("status"), 1500);
      }
    } catch {
      if (request.current === id) setStatus({ state: "error", message: "无法确认隧道状态，请重试或退出桌面端。" });
    }
  }, [tunnel]);

  useEffect(() => {
    void control("start");
    return () => {
      ++request.current;
      window.clearTimeout(timer.current);
    };
  }, [control]);

  const origin = tunnel ? (status.state === "ready" ? status.origin : "") : publicUrl || window.location.origin;
  const url = authorized ? mobileAccessUrl(origin, session) : "";
  useEffect(() => { setCopyNote(""); }, [url]);

  async function copy() {
    try {
      if (navigator.clipboard && window.isSecureContext) await navigator.clipboard.writeText(url);
      else {
        const input = document.createElement("textarea");
        input.value = url;
        input.style.opacity = "0";
        document.body.appendChild(input);
        try {
          input.select();
          if (!document.execCommand("copy")) throw new Error();
        } finally { input.remove(); }
      }
      setCopyNote("已复制");
    } catch { setCopyNote("复制失败，请重试"); }
  }

  const message = tunnel && status.state !== "ready"
    ? status.message || { off: "隧道已关闭", starting: "正在连接 Cloudflare 并验证公网访问…", error: "连接失败，请重新连接。" }[status.state]
    : url ? "用手机扫码打开当前会话。链接含访问凭证，请勿转发。"
    : !authorized ? "等待本机授权…" : "手机无法访问此地址。请使用局域网地址或通过 --tunnel 启动。";

  return (
    <div className="dialog-overlay" onClick={onClose}>
      <div className="dialog" role="dialog" aria-modal="true" aria-label="手机访问"
        style={{ maxWidth: 432, textAlign: "center" }} onClick={e => e.stopPropagation()}>
        <div className="dialog__title">手机访问</div>
        <p className="dialog__body" role="status">{message}</p>
        {url && <QrCode key={url} url={url} />}
        {tunnel && status.state !== "off" &&
          <p style={{ color: "var(--muted)", fontSize: 12 }}>收起不会关闭隧道。停止分享请关闭隧道或退出桌面端。</p>}
        <div className="dialog__actions" style={{ justifyContent: "center", flexWrap: "wrap" }}>
          <button className="btn btn--ghost" onClick={onClose}>收起</button>
          {tunnel && status.state !== "off" &&
            <button className="btn btn--ghost" onClick={() => control("stop")}>关闭隧道</button>}
          {tunnel && status.state !== "starting" &&
            <button className="btn" onClick={() => control(status.state === "off" ? "start" : "restart")}>
              {status.state === "off" ? "开启隧道" : "重新连接"}
            </button>}
          {url && <button className="btn btn--primary" onClick={copy}>{copyNote || "复制链接"}</button>}
        </div>
      </div>
    </div>
  );
}
