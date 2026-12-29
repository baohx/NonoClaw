import { useEffect, useState } from "react";
import { useStore } from "../store";
import { Icon } from "./Icon";

const labels: Record<string, string> = {
  active: "进行中",
  waiting: "等待中",
  cancelling: "停止中",
  success: "已完成",
  failure: "失败",
  info: "已停止",
};

/** Global status surface for operations that outlive a single panel. */
export default function OperationCenter() {
  const operation = useStore((s) => s.operation);
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!operation) {
      setVisible(false);
      return;
    }
    setVisible(true);
    if (operation.status === "success" || operation.status === "failure" || operation.status === "info") {
      const timer = window.setTimeout(() => setVisible(false), 6000);
      return () => window.clearTimeout(timer);
    }
  }, [operation]);
  if (!operation || !visible) return null;
  const terminal = operation.status === "success" || operation.status === "failure" || operation.status === "info";
  return (
    <div className={`operation-center operation-center--${operation.status}`} role="status" aria-live="polite">
      <span className="operation-center__icon"><Icon name={terminal ? (operation.status === "failure" ? "warning" : "check") : "loader"} size={15}/></span>
      <span className="operation-center__body">
        <strong>{operation.label}</strong>
        {operation.detail && <small title={operation.detail}>{operation.detail}</small>}
      </span>
      <span className="operation-center__state">{labels[operation.status] || operation.status}</span>
    </div>
  );
}
