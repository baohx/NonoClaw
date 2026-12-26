import { checkProgress, executionPrompt, record, type Execution, type Evidence } from "./sddDelivery";
import { useCallback, useEffect, useRef, useState } from "react";
import { useStore } from "./store";
import { sddCollaborationPrompt, sddCommand, sddPrompt, type SddAction, type SddIntent, type SddResult, type SddView } from "./sdd";

export function useSdd(cwd: string, request: (cwd: string, action: SddAction, afterRun?: boolean) => Promise<SddResult>,
  execute: (cwd: string, prompt: string, signal: AbortSignal) => Promise<Evidence>) {
  const [panel, setPanel] = useState<{ cwd: string; intent: SddIntent }>();
  const [created, setCreated] = useState("");
  const [view, setView] = useState<SddView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const controller = useRef<AbortController | null>(null);
  const [progress, setProgress] = useState("");
  const [running, setRunning] = useState(false);
  const serial = useRef(0);

  const close = useCallback(() => {
    controller.current?.abort();
    controller.current = null;
    setRunning(false);
    setProgress("");
    serial.current++;
    setPanel(undefined);
    setView(null);
    setError("");
    setBusy(false);
  }, []);
  useEffect(() => { close(); }, [cwd, close]);

  // Closing the panel is only a view change. Project/session changes still
  // use close() above and remain a hard boundary that stops the run.
  const dismiss = useCallback(() => {
    setPanel(undefined);
    setError("");
  }, []);

  const draft = useCallback((prompt: string) => {
    if (!prompt) return;
    const state = useStore.getState();
    if (state.draft.trim() && state.draft !== prompt && !window.confirm("替换输入框中尚未发送的草稿？")) return;
    state.setDraft(prompt);
    dismiss();
    requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>(".composer__textarea")?.focus());
  }, [dismiss]);

  const run = useCallback(async (action: SddAction, intent?: SddIntent) => {
    setProgress("");
    const ticket = ++serial.current;
    setBusy(true);
    setProgress("");
    setError("");
    const current = () => ticket === serial.current && useStore.getState().fileTreeRoot === cwd;
    let result = await request(cwd, action);
    if (!current()) return false;
    if (intent?.init && result.view && !result.view.enabled) {
      setView(result.view);
      result = await request(cwd, {kind: "init", version: result.view.version});
      if (!current()) return false;
    }
    setBusy(false);
    if (!result.view) {
      setError(result.error || "读取需求失败，请刷新。");
      return false;
    }
    setView(result.view);
    if (intent?.error) setError(intent.error);
    if (intent?.resume) draft(sddPrompt(result.view));
    if (intent?.collaborate) draft(sddCollaborationPrompt(result.view));
    return true;
  }, [cwd, request, draft]);

  const open = useCallback((intent: SddIntent = {}) => {
    setPanel({cwd, intent});
    setView(null);
    void run({kind: "status"}, intent);
  }, [cwd, run]);

  // The create acknowledgement precedes project activation and VM preparation.
  useEffect(() => {
    if (!created || cwd !== created) return;
    setCreated("");
    open({init: true});
  }, [created, cwd, open]);

  const handle = useCallback((text: string) => {
    const intent = sddCommand(text);
    if (!intent) return false;
    open(intent);
    return true;
  }, [open]);

  async function onExecute(mode: Execution) {
    if (!view || busy || controller.current) return;
    const job = new AbortController();
    controller.current = job;
    const start = useStore.getState();
    const current = () => {
      const state = useStore.getState();
      if (job.signal.aborted || state.fileTreeRoot !== cwd || start.sessionId !== state.sessionId ||
          state.connectionGeneration !== start.connectionGeneration) throw new Error("已停止，请刷新核对。");
    };
    const read = async (action: SddAction, afterRun = false) => {
      current();
      const response = await request(cwd, action, afterRun);
      current();
      if (!response.view) throw new Error(response.error || "读取需求失败。");
      setView(response.view);
      return response.view;
    };
    setError("");
    setRunning(true);
    setProgress("核对需求版本…");
    try {
      let before = await read({kind: "status"});
      if (view.version !== before.version) throw new Error("需求已有更新，请重新核对。");
      do {
        current();
        const prompt = executionPrompt(before, mode);
        const item = before.items.find(i => i.id === before.active)!;
        setProgress(mode === "verify" ? "正在执行验收…" : mode === "review" ? "正在审查代码…" :
          `正在执行任务 ${item.done + 1}/${item.total}…`);
        const result = await execute(cwd, prompt, job.signal);
        current();
        if (mode === "verify" || mode === "review") {
          const {text, pass} = record(before, mode, result);
          await read({kind: "save", version: before.version, id: before.active, doc: "acceptance", text}, true);
          setProgress(pass ? "已写入通过记录，请人工确认。" : "未通过，请查看验收记录。");
          break;
        }
        const after = await read({kind: "status"}, true);
        checkProgress(before, after);
        setProgress(`任务已完成 ${item.done + 1}/${item.total}。`);
        before = after;
        if (item.done + 1 === item.total) break;
      } while (mode === "all");
    } catch (e) {
      if (controller.current === job) {
        setProgress("");
        setError(e instanceof Error ? e.message : "执行中断，请核对。");
      }
    } finally {
      if (controller.current === job) {
        controller.current = null;
        setRunning(false);
      }
    }
  }

  return {
    open, handle, setCreated,
    background: !panel && running ? {
      progress,
      open,
      stop: () => controller.current?.abort(),
    } : null,
    props: panel?.cwd === cwd ? {
      running, progress, onExecute, onStop: () => controller.current?.abort(),
      view, error, busy, onClose: dismiss, onDraft: draft,
      initialTitle: panel.intent.title, initialDoc: panel.intent.doc,
      onAction: (action: SddAction) => run({ ...action, version: view?.version }),
    } : null,
  };
}
