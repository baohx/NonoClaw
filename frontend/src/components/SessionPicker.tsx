import { sessionLabel } from "../sessionLabel";
import { useState } from "react";
import type { SessionInfoWire } from "../types";

interface Props {
  sessions: SessionInfoWire[];
  currentId: string;
  onNew: () => void;
  onResume: (id: string) => void;
  onClose: () => void;
}

/** Format an RFC3339 timestamp in the browser's local timezone as YYYY-MM-DD HH:mm. */
function formatLocalDate(started: string | null): string | null {
  if (!started) return null;
  const d = new Date(started);
  if (isNaN(d.getTime())) return null;
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  const hh = String(d.getHours()).padStart(2, "0");
  const mi = String(d.getMinutes()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd} ${hh}:${mi}`;
}

export default function SessionPicker({ sessions, currentId, onNew, onResume, onClose }: Props) {
  const [query, setQuery] = useState("");
  const sorted = sessions.filter(s => [s.title, s.summary, s.id].some(value =>
    value?.toLowerCase().includes(query.trim().toLowerCase()))).sort((a, b) => {
    const ta = a.started ? new Date(a.started).getTime() : 0;
    const tb = b.started ? new Date(b.started).getTime() : 0;
    return tb - ta;
  });

  return (
    <div className="dialog-overlay top" onKeyDown={e => { if (e.key === "Escape") onClose(); }} onClick={onClose}>
      <div className="dialog" onClick={(e) => e.stopPropagation()} style={{ maxWidth: 500 }}>
        <input autoFocus className="desk-search" placeholder="搜索对话标题、摘要或 ID" value={query}
          onChange={e => setQuery(e.target.value)}
          onKeyDown={e => { if (e.key === "Enter" && !e.nativeEvent.isComposing && sorted[0]) onResume(sorted[0].id); }}/>
        {sorted.length === 0 && (
          <div style={{ color: "var(--faint)", fontSize: 13, padding: "6px 2px" }}>
            没有匹配的对话
          </div>
        )}
        <div className="sp-list">
          {sorted.map((s) => {
            const active = s.id === currentId;
            const date = formatLocalDate(s.started);
            return (
              <button
                key={s.id}
                className={`sp-row${active ? " active" : ""}`}
                onClick={() => onResume(s.id)}
              >
                <div className="sp-row__top">
                  <span className="sp-row__date">{date ?? s.id.slice(0, 8)}</span>
                  <span className="sp-row__count">{s.message_count} 条消息</span>
                  {active && <span className="sp-tag">当前</span>}
                </div>
                <div className="sp-row__sum">{sessionLabel(s)}</div>
              </button>
            );
          })}
        </div>
        <div className="dialog__actions">
          <button className="btn btn--ghost" onClick={onNew}>新对话</button>
          <button className="btn btn--ghost" onClick={onClose}>
            关闭
          </button>
        </div>
      </div>
    </div>
  );
}
