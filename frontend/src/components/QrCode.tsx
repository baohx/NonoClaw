import { useEffect, useRef, useState } from "react";
import QRCode from "qrcode";

export default function QrCode({ url }: { url: string }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!canvasRef.current) return;
    QRCode.toCanvas(canvasRef.current, url, { width: 280, margin: 4 })
      .catch(() => setFailed(true));
  }, [url]);

  if (failed) return <p>二维码生成失败，请复制链接。</p>;
  return <canvas ref={canvasRef} aria-label="手机访问二维码"
    style={{ display: "block", margin: "16px auto", maxWidth: "100%", height: "auto", borderRadius: 12 }} />;
}
