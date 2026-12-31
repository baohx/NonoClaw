import { Fragment, memo, useEffect, useMemo, useRef, useState } from "react";
import type { ChatMessage, ClientMsg, SubagentRun, SubagentTool } from "../types";
import { useStore } from "../store";
import Markdown from "./Markdown";
import { createRenderedExportArtifact, type ExportFormat } from "../export";
import { formatToolInput } from "../format";
import { changeTotals, collectFileChanges, type FileChangeSummary } from "../changeSummary";
import { thinkingTail } from "../thinkingStream";

/** F3 Message Fork: branch the session before this user message via the
 * REST fork endpoint, then switch to the new session. */
async function forkAtMessage(msg: ChatMessage, send: (m: ClientMsg) => void) {
  const state = useStore.getState();
  const sessionId = state.sessionId;
  if (!sessionId || msg.srcIndex === undefined) return;
  if (!window.confirm("Fork：将在此消息前分支新会话（复制之前的对话），并切换过去？")) return;
  try {
    const res = await fetch(
      `/api/sessions/${encodeURIComponent(sessionId)}/fork`,
      {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ at_index: msg.srcIndex, title: `fork @${msg.srcIndex}` }),
      },
    );
    if (!res.ok) {
      const body = await res.json().catch(() => ({}));
      throw new Error(body.error || `fork failed (${res.status})`);
    }
    const body = await res.json() as { session_id: string };
    state.requestResume(body.session_id, send);
  } catch (reason) {
    window.alert(reason instanceof Error ? reason.message : "fork failed");
  }
}

interface Props {
  toolsHidden: boolean;
  send: (message: ClientMsg) => void;
}

export default function ChatView({ toolsHidden, send }: Props) {
  // ChatView owns the message subscription: App.tsx stays out of the
  // streaming hot path entirely (one re-rendering subtree per frame).
  const messages = useStore((s) => s.messages);
  const projectRoot = useStore((s) => s.fileTreeRoot);
  // Rebuild only when the structure the summaries depend on changes; the
  // fingerprint stays stable while streaming deltas append content.
  const fingerprint = useMemo(() => summaryFingerprint(messages), [messages]);
  const summariesAfterIndex = useMemo(
    () => buildTurnSummaries(messages, projectRoot),
    [fingerprint, projectRoot, messages],
  );

  if (!toolsHidden) {
    return (
      <div>
        {messages.length === 0 && <WelcomeMessage />}
        {messages.map((msg, index) => (
          <Fragment key={msg.id}>
            <MessageCard
              msg={msg}
              send={send}
              isLastAssistant={msg.role === "assistant" && !msg.streaming && msg.content.trim().length > 0}
            />
            {summariesAfterIndex.get(index)?.map((changes) => <ChangeSummary key={`changes-${index}`} changes={changes} />)}
          </Fragment>
        ))}
      </div>
    );
  }

  // toolsHidden: group consecutive tool messages into a single placeholder.
  const rendered: React.ReactNode[] = [];
  let toolGroupCount = 0;
  let toolGroupFirstId = "";
  let groupKeyIndex = 0;
  for (let i = 0; i < messages.length; i++) {
    const msg = messages[i];
    if (msg.role !== "tool") {
      toolGroupCount = 0;
      toolGroupFirstId = "";
      rendered.push(
        <Fragment key={msg.id}>
          <MessageCard
            msg={msg}
            send={send}
            isLastAssistant={msg.role === "assistant" && !msg.streaming && msg.content.trim().length > 0}
          />
          {summariesAfterIndex.get(i)?.map((changes) => <ChangeSummary key={`changes-${i}`} changes={changes} />)}
        </Fragment>
      );
      continue;
    }
    // This is a tool message — count it in the current group.
    toolGroupCount++;
    if (toolGroupFirstId === "") toolGroupFirstId = msg.id;
    // Peek ahead: if the next message is also a tool, skip rendering the placeholder.
    const nextMsg = messages[i + 1];
    if (nextMsg && nextMsg.role === "tool") continue;
    // This is the last tool in a consecutive group — render a single placeholder.
    rendered.push(
      <Fragment key={`tool-group-${groupKeyIndex++}`}>
        <div id={`msg-${toolGroupFirstId}`} className="msg msg-enter tool-hidden-placeholder">
          <button onClick={() => useStore.getState().setToolsHidden(false)}>
            查看工具调用 · {toolGroupCount} ›
          </button>
        </div>
        {summariesAfterIndex.get(i)?.map((changes) => <ChangeSummary key={`changes-${i}`} changes={changes} />)}
      </Fragment>
    );
  }

  return (
    <div>
      {messages.length === 0 && <WelcomeMessage />}
      {rendered}
    </div>
  );
}

function buildTurnSummaries(messages: ChatMessage[], projectRoot: string): Map<number, FileChangeSummary[][]> {
  const result = new Map<number, FileChangeSummary[][]>();
  let turnStart = -1;
  const flush = (endIndex: number) => {
    if (turnStart < 0 || endIndex < turnStart) return;
    const changes = collectFileChanges(messages.slice(turnStart, endIndex + 1), projectRoot);
    if (changes.length > 0) result.set(endIndex, [changes]);
  };
  for (let index = 0; index < messages.length; index++) {
    if (messages[index].role !== "user") continue;
    flush(index - 1);
    turnStart = index + 1;
  }
  flush(messages.length - 1);
  return result;
}

/**
 * Structural fingerprint of everything buildTurnSummaries/collectFileChanges
 * can possibly look at: message count, message ids, and per-tool completion
 * state. Streaming deltas mutate only content/thinking of the streaming
 * message (same id, same tool state), so the fingerprint — and the memoized
 * summary map — is stable across the per-frame hot path. */
function summaryFingerprint(messages: ChatMessage[]): string {
  let fp = String(messages.length);
  for (const msg of messages) {
    if (msg.role === "tool") {
      fp += `|${msg.id}:${msg.toolOk === true ? 1 : 0}:${msg.content.length}`;
    } else {
      fp += `|${msg.id}`;
    }
  }
  return fp;
}

function WelcomeMessage() {
  return <h1 className="desk-welcome">今天想做什么？</h1>;
}

/**
 * A Codex-like turn summary. It is derived from successful Edit/Write tool
 * calls, so reads, searches and shell commands never inflate the change list.
 */
function ChangeSummary({ changes }: { changes: FileChangeSummary[] }) {
  const [showAll, setShowAll] = useState(false);
  const [reviewOpen, setReviewOpen] = useState(false);
  const totals = changeTotals(changes);
  const visible = showAll ? changes : changes.slice(0, 3);
  return (
    <section className="change-summary" aria-label="本轮文件变更">
      <div className="change-summary__head">
        <span className="change-summary__icon" aria-hidden="true">⊞</span>
        <div className="change-summary__title">
          <strong>已编辑 {changes.length} 个文件</strong>
          <span><b className="change-summary__add">+{formatCount(totals.additions)}</b> <b className="change-summary__del">-{formatCount(totals.deletions)}</b></span>
        </div>
        <div className="change-summary__actions">
          <button type="button" onClick={() => setReviewOpen(true)}>查看变更</button>
        </div>
      </div>
      <div className="change-summary__files">
        {visible.map((change) => (
          <button type="button" className="change-summary__file" key={change.path} onClick={() => setReviewOpen(true)}>
            <span title={change.path}>{change.path}</span>
            <b><em>+{formatCount(change.additions)}</em> <i>-{formatCount(change.deletions)}</i></b>
          </button>
        ))}
      </div>
      {changes.length > 3 && (
        <button type="button" className="change-summary__more" onClick={() => setShowAll((value) => !value)}>
          {showAll ? "收起文件" : `再显示 ${changes.length - 3} 个文件`} <span aria-hidden="true">›</span>
        </button>
      )}
      {reviewOpen && <ChangeReview changes={changes} onClose={() => setReviewOpen(false)} />}
    </section>
  );
}

function ChangeReview({ changes, onClose }: { changes: FileChangeSummary[]; onClose: () => void }) {
  const [selectedPath, setSelectedPath] = useState(changes[0]?.path || "");
  const selected = changes.find((change) => change.path === selectedPath) || changes[0];
  const totals = changeTotals(changes);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);
  return (
    <div className="change-review" role="dialog" aria-modal="true" aria-label="文件变更">
      <button className="change-review__backdrop" aria-label="关闭变更查看" onClick={onClose} />
      <div className="change-review__panel">
        <header className="change-review__header">
          <div>
            <strong>本轮变更</strong>
            <span>{changes.length} 个文件 · <b className="change-summary__add">+{formatCount(totals.additions)}</b> <b className="change-summary__del">-{formatCount(totals.deletions)}</b></span>
          </div>
          <button type="button" onClick={onClose}>关闭</button>
        </header>
        <div className="change-review__body">
          <nav className="change-review__files" aria-label="变更文件列表">
            {changes.map((change) => (
              <button
                type="button"
                key={change.path}
                className={change.path === selected?.path ? "is-selected" : ""}
                onClick={() => setSelectedPath(change.path)}
              >
                <span title={change.path}>{change.path}</span>
                <b><em>+{formatCount(change.additions)}</em> <i>-{formatCount(change.deletions)}</i></b>
              </button>
            ))}
          </nav>
          <section className="change-review__diff" aria-label={selected?.path || "代码差异"}>
            {selected && (
              <>
                <div className="change-review__diff-head">
                  <code>{selected.path}</code>
                  {selected.approximate && <small>部分行数为估算值</small>}
                </div>
                <pre>
                  {selected.patch.length > 0
                    ? selected.patch.map((line, index) => (
                      <span key={`${index}-${line}`} className={line.startsWith("+") ? "is-add" : line.startsWith("-") ? "is-del" : ""}>{line}{"\n"}</span>
                    ))
                    : <span className="is-empty">没有可展开的文本差异</span>}
                </pre>
                {selected.truncated && <small className="change-review__note">差异过长，已限制显示范围。</small>}
              </>
            )}
          </section>
        </div>
      </div>
    </div>
  );
}

function formatCount(value: number | null): string {
  return value === null ? "?" : value.toLocaleString();
}

// ── Clipboard helper ────────────────────────────────────────────────────────
function copyText(text: string) {
  if (navigator.clipboard && window.isSecureContext) {
    navigator.clipboard.writeText(text);
  } else {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed"; ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    document.execCommand("copy");
    document.body.removeChild(ta);
  }
}

// ── Export helpers ──────────────────────────────────────────────────────────

// Export artifacts are generated locally and structurally validated before download.

async function exportResponse(content: string, format: "md" | ExportFormat, renderedElement: HTMLElement | null) {
  if (format === "md") {
    const blob = new Blob([content], { type: "text/markdown;charset=utf-8" });
    downloadBlob(blob, "nonoclaw-export.md");
    return;
  }
  if (!renderedElement) throw new Error("The rendered response is not available for export");
  const renderedContent = renderedElement.querySelector<HTMLElement>(".markdown-body") ?? renderedElement;
  const artifact = await createRenderedExportArtifact(format, renderedContent);
  downloadBlob(new Blob([artifact.bytes], { type: artifact.mime }), artifact.filename);
}

function downloadBlob(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}

// ── Message card ────────────────────────────────────────────────────────────

const MessageCard = memo(function MessageCard({
  msg,
  isLastAssistant,
  send,
}: {
  msg: ChatMessage;
  isLastAssistant: boolean;
  send: (m: ClientMsg) => void;
}) {
  const [showExport, setShowExport] = useState(false);
  const [exporting, setExporting] = useState<ExportFormat | null>(null);
  const renderedRef = useRef<HTMLDivElement>(null);
  const located = useStore((s) => s.locatedMessageId === msg.id);

  if (msg.role === "system") {
    return (
      <div className="msg msg--system msg-enter">
        <span className="msg__line">{msg.content}</span>
      </div>
    );
  }
  if (msg.role === "tool") {
    return (
      <div id={`msg-${msg.id}`} className={`msg msg-enter${located ? " msg--located" : ""}`}>
        <ToolCard msg={msg} />
      </div>
    );
  }

  const time = (() => {
    if (!msg.timestamp) return "";
    const d = new Date(msg.timestamp);
    if (isNaN(d.getTime())) return "";
    const yyyy = d.getFullYear();
    const mm = String(d.getMonth() + 1).padStart(2, "0");
    const dd = String(d.getDate()).padStart(2, "0");
    const hh = String(d.getHours()).padStart(2, "0");
    const mi = String(d.getMinutes()).padStart(2, "0");
    return `${yyyy}-${mm}-${dd} ${hh}:${mi}`;
  })();

  const isUser = msg.role === "user";
  return (
    <div id={`msg-${msg.id}`} className={`msg msg-enter msg--${isUser ? "user" : "assistant"}${located ? " msg--located" : ""}`}>
      <div className={`msg__role msg__role--${isUser ? "user" : "assistant"}`}>
        <span className="msg__role-mark" />
        {isUser ? "你" : "NonoClaw"}
        {time && <span className="msg__time">{time}</span>}
        {/* User message: copy + fork buttons */}
        {isUser && (
          <>
            <button
              className="msg-action"
              title="Copy"
              onClick={() => copyText(msg.content)}
            >
              ⧉
            </button>
            <button
              className="msg-action"
              title="Fork: 从这条消息之前分支一个新会话（不含此消息），可改写后重发"
              onClick={() => forkAtMessage(msg, send)}
            >
              ⟲
            </button>
          </>
        )}
        {/* Last assistant message: copy + export md */}
        {!isUser && isLastAssistant && (
          <>
            <button className="msg-action" title="Copy markdown" onClick={() => copyText(msg.content)}>⧉</button>
            <button className="msg-action" title="Export this completed turn" aria-expanded={showExport} onClick={() => setShowExport((value) => !value)}>↓</button>
            {showExport && (
              <span className="msg-export-options" role="menu" aria-label="Export format">
                {(["md", "docx", "pdf"] as const).map((format) => (
                  <button key={format} role="menuitem" disabled={exporting !== null} onClick={async () => {
                    const richFormat = format === "md" ? null : format;
                    try {
                      setExporting(richFormat);
                      await exportResponse(msg.content, format, renderedRef.current);
                      setShowExport(false);
                    } catch (reason) {
                      window.alert(reason instanceof Error ? reason.message : "Rendered export failed");
                    } finally {
                      setExporting(null);
                    }
                  }}>{exporting === format ? `${format.toUpperCase()}…` : format.toUpperCase()}</button>
                ))}
              </span>
            )}
          </>
        )}
      </div>
      <div className="msg__inner">
        <div ref={renderedRef} className="msg__bubble">
          {isUser ? (
            <>
              {msg.attachments && msg.attachments.length > 0 && (
                <div className="msg__attachments" aria-label="Attachments">
                  {msg.attachments.map((attachment, index) => (
                    attachment.previewUrl ? (
                      <img
                        key={`${attachment.filename}-${index}`}
                        src={attachment.previewUrl}
                        alt={attachment.filename}
                        className="msg__image"
                        title={attachment.filename}
                        onClick={() => window.open(attachment.previewUrl, "_blank")}
                      />
                    ) : (
                      <span
                        key={`${attachment.filename}-${index}`}
                        className="msg__attachment"
                        title={attachment.filename}
                      >
                        <span className="msg__attachment-icon" aria-hidden="true">↗</span>
                        <span className="msg__attachment-name">{attachment.filename}</span>
                      </span>
                    )
                  ))}
                </div>
              )}
              <span className="msg__user-text">{msg.content}</span>
            </>
          ) : (
            <>
              {!isUser && msg.thinking && msg.thinking.trim().length > 0 && (
                <ThinkingPanel text={msg.thinking} streaming={msg.streaming === true} />
              )}
              {msg.streaming
                ? <StreamingText text={msg.content} />
                : <Markdown content={msg.content} />}
            </>
          )}
        </div>
      </div>
    </div>
  );
});

function StreamingText({ text }: { text: string }) {
  return (
    <>
      <pre className="stream-plain">{text}</pre>
      <span className="stream-caret" />
    </>
  );
}

/** Collapsible extended-thinking panel above assistant content.
 * While streaming, only the bounded tail of the accumulated text is in
 * the DOM (constant per-frame reconcile cost regardless of thinking
 * length); the full text renders once, as Markdown, when the stream
 * finishes. */
function ThinkingPanel({ text, streaming }: { text: string; streaming: boolean }) {
  const [open, setOpen] = useState(false);
  // Auto-collapse when the stream finishes (unless the user is reading it).
  useEffect(() => {
    if (!streaming) setOpen(false);
  }, [streaming]);
  const tail = streaming ? thinkingTail(text) : null;
  return (
    <details className="thinking" open={open || streaming} onToggle={(e) => setOpen((e.target as HTMLDetailsElement).open)}>
      <summary className="thinking__summary">
        {streaming ? "thinking…" : "thinking"}
        <span className="thinking__len">{text.length.toLocaleString()} chars</span>
      </summary>
      {streaming && tail
        ? <pre className="thinking__body">
            {tail.clipped > 0 && <span className="thinking__clipped">… 已省略前 {tail.clipped.toLocaleString()} 字符（流式显示尾部）</span>}
            {tail.text}
          </pre>
        : <div className="thinking__body"><Markdown content={text} /></div>}
    </details>
  );
}

/** Extract a one-line summary from a tool's input for display. */
function toolInputPreview(name: string, input: unknown): string {
  if (!input || typeof input !== "object") return "";
  const obj = input as Record<string, unknown>;
  // Show the most relevant field for each tool.
  const key = name === "Bash" ? "command" :
    name === "WebFetch" ? "url" :
    name === "WebSearch" ? "query" :
    name === "Grep" ? "pattern" :
    name === "Glob" ? "pattern" :
    name === "TodoWrite" ? undefined :
    Object.keys(obj)[0];
  if (!key || !(key in obj)) return "";
  const val = String(obj[key]);
  const max = 200;
  return val.length > max ? val.slice(0, max) + "…" : val;
}

const EMPTY_CHILD_IDS: string[] = [];

const ToolCard = memo(function ToolCard({ msg }: { msg: ChatMessage }) {
  const name = msg.toolName || "tool";
  const supportsChildren = name === "Agent" || name === "Coordinator";
  const parentToolId = msg.id.startsWith("tool-") ? msg.id.slice(5) : msg.id;
  const childIds = useStore((state) => supportsChildren
    ? state.childIdsByParentToolId[parentToolId] ?? EMPTY_CHILD_IDS
    : EMPTY_CHILD_IDS);
  const childRunsById = useStore((state) => state.subagentRunsById);
  const children = childIds.map((id) => childRunsById[id]).filter((run): run is SubagentRun => !!run);
  const childRunning = children.some((child) => child.status === "running" || child.status === "waiting_permission");
  const [collapsed, setCollapsed] = useState(true);
  const manuallyToggled = useRef(false);
  const prevStreaming = useRef(msg.streaming);

  // Child-bearing tools default open while active and fold after completion;
  // once the user chooses a state, live events never override it.
  useEffect(() => {
    if (!manuallyToggled.current) {
      if (supportsChildren && children.length > 0) setCollapsed(!childRunning);
      else if (prevStreaming.current && !msg.streaming) setCollapsed(true);
    }
    prevStreaming.current = msg.streaming;
  }, [childRunning, children.length, msg.streaming, supportsChildren]);

  const running = msg.streaming;
  const failed = msg.toolOk === false;
  const statusClass = running ? "run" : failed ? "err" : "ok";
  const statusSym = running ? "CHECKING" : failed ? "FAILURE" : "SUCCESS";
  const inputPreview = toolInputPreview(name, msg.toolInput);
  const toggle = () => {
    manuallyToggled.current = true;
    setCollapsed((value) => !value);
  };

  return (
    <div className="toolcard">
      <div className="toolcard__head" onClick={toggle}>
        <span className={`toolcard__status ${statusClass}`}>{statusSym}</span>
        <span className="toolcard__name">{name}</span>
        {inputPreview && <code className="toolcard__cmd">{inputPreview}</code>}
        {children.length > 0 && <span className="toolcard__child-count">{children.length} child{children.length === 1 ? "" : "ren"}</span>}
        <span className="toolcard__chev">{collapsed ? "▸" : "▾"}</span>
      </div>
      {!collapsed && (
        <div className="toolcard__details">
          <strong>Command</strong>
          <pre className="toolcard__pre">{formatToolInput(msg.toolInput)}</pre>
          <strong>Result</strong>
          <pre className="toolcard__pre">{restoreNewlines(msg.content)}</pre>
          {supportsChildren && children.length > 0 && (
            <div className="subagents" aria-label="Subagent runs">
              {children.map((child) => <SubagentRunCard key={child.id} run={child} />)}
            </div>
          )}
        </div>
      )}
    </div>
  );
});

const SubagentRunCard = memo(function SubagentRunCard({ run }: { run: SubagentRun }) {
  const running = run.status === "running" || run.status === "waiting_permission";
  const [collapsed, setCollapsed] = useState(!running);
  const manual = useRef(false);
  const wasRunning = useRef(running);

  useEffect(() => {
    if (!manual.current) {
      if (running) setCollapsed(false);
      else if (wasRunning.current) setCollapsed(true);
    }
    wasRunning.current = running;
  }, [running]);

  const failed = run.status === "failed" || run.status === "interrupted";
  const statusClass = running ? "run" : failed ? "err" : "ok";
  return (
    <section className="subagent">
      <button className="subagent__head" type="button" onClick={() => {
        manual.current = true;
        setCollapsed((value) => !value);
      }}>
        <span className={`subagent__dot ${statusClass}`} />
        <span className="subagent__index">#{run.index + 1}</span>
        <span className="subagent__description">{run.description}</span>
        {run.profile && <span className="subagent__profile">{run.profile}</span>}
        <span className={`subagent__status ${statusClass}`}>{run.status.replace("_", " ")}</span>
        <span className="toolcard__chev">{collapsed ? "▸" : "▾"}</span>
      </button>
      {!collapsed && (
        <div className="subagent__body">
          {run.toolOrder.length > 0 && (
            <div className="subagent__tools">
              {run.toolOrder.map((id) => run.toolsById[id] && <SubagentToolCard key={id} tool={run.toolsById[id]} />)}
            </div>
          )}
          {(run.output || run.outputTruncated) && (
            <div className="subagent__output">
              <strong>{running ? "Streaming output" : "Final output"}</strong>
              {running ? <StreamingText text={run.output} /> : <Markdown content={run.output} />}
              {run.outputTruncated && <div className="subagent__truncated">Output truncated in browser state.</div>}
            </div>
          )}
        </div>
      )}
    </section>
  );
});

const SubagentToolCard = memo(function SubagentToolCard({ tool }: { tool: SubagentTool }) {
  // Child tool payloads/results are intentionally opt-in, even after success.
  const [collapsed, setCollapsed] = useState(true);
  const running = ["pending", "queued", "validated", "permission_allowed", "running"].includes(tool.status);
  const failed = tool.ok === false || tool.status.includes("failed") || tool.status.includes("denied");
  return (
    <div className="subtool">
      <button className="subtool__head" type="button" onClick={() => setCollapsed((value) => !value)}>
        <span className={`subagent__dot ${running ? "run" : failed ? "err" : "ok"}`} />
        <span className="subtool__name">{tool.name}</span>
        <span className="subtool__status">{tool.status.replace("_", " ")}</span>
        {tool.permission && <span className="subtool__permission">permission: {tool.permission}</span>}
        <span className="toolcard__chev">{collapsed ? "▸" : "▾"}</span>
      </button>
      {!collapsed && (
        <div className="subtool__details">
          {tool.input !== undefined && <pre className="toolcard__pre">{formatToolInput(tool.input)}</pre>}
          <pre className="toolcard__pre">{restoreNewlines(tool.result || (running ? "Waiting for result…" : "[no output]"))}</pre>
          {tool.truncated && <div className="subagent__truncated">Tool result truncated.</div>}
        </div>
      )}
    </div>
  );
});

function restoreNewlines(s: string): string {
  return s.replace(/ ?⏎ ?/g, "\n");
}
