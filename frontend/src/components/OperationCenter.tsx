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
  const history = useStore((s) => s.operationHistory);
  const nextOffset = useStore((s) => s.operationHistoryNextOffset);
  const clearHistory = useStore((s) => s.clearOperationHistory);
  const [pageOffset, setPageOffset] = useState<number | null>(null);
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
  useEffect(() => setPageOffset(null), [operation?.projectRoot]);
  if (!operation) return null;
  const terminal = operation.status === "success" || operation.status === "failure" || operation.status === "info";
  const unconfirmed = operation.label === "上次操作未确认";
  const loadMore = () => {
    const offset = nextOffset ?? pageOffset ?? history.length;
    window.dispatchEvent(new CustomEvent("nonoclaw:operation-history-page", { detail: { offset } }));
    setPageOffset(offset + 24);
  };
  return <>
    <div className={`operation-center operation-center--${operation.status}${unconfirmed ? " operation-center--unconfirmed" : ""}${visible ? "" : " operation-center--collapsed"}`} role="status" aria-live="polite">
      <span className="operation-center__icon"><Icon name={terminal ? (operation.status === "failure" || unconfirmed ? "warning" : "check") : "loader"} size={15}/></span>
      <span className="operation-center__body">
        <strong>{visible ? operation.label : "最近操作"}</strong>
        {visible && operation.detail && <small title={operation.detail}>{operation.detail}</small>}
      </span>
      <span className="operation-center__state">{visible ? labels[operation.status] || operation.status : `${history.length} 条记录`}</span>
      {history.length > 0 && <details className="operation-center__history">
        <summary aria-label="查看操作记录"><Icon name="more" size={14}/></summary>
        <div className="operation-center__history-popover">
          <div className="operation-center__history-heading">
            <strong>最近操作</strong>
            <button type="button" onClick={clearHistory}>清理</button>
          </div>
          {history.slice(0, 8).map((entry) => <div className="operation-center__history-row" key={entry.id}>
            <span className={`operation-center__history-dot operation-center__history-dot--${entry.status}`} />
            <span>{entry.label}</span>
            <small>{labels[entry.status] || entry.status}</small>
          </div>)}
          {nextOffset !== null && <button type="button" className="operation-center__history-more" onClick={loadMore}>加载更早操作</button>}
        </div>
      </details>}
    </div>
  </>;
}
