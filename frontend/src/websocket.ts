import { collectTools, type Evidence } from "./sddDelivery";
import type { SddAction, SddResult } from "./sdd";
import { useCallback, useEffect, useRef, useState } from "react";
import { breathController } from "./breath";
import { clearMobileAccessToken, getBrowserAccessToken, sanitizeBrowserText, sanitizeProjectInfo, setBrowserHistoryRedaction, setMobileAccessToken } from "./security";
import { useStore } from "./store";
import { acceptScopedEnvelope } from "./store/transitions";
import { traceEntryFromEvent, traceTerminalEntry } from "./trace";
import type { ClientMsg, GitResult, OperationInput, OperationState, ProjectChangeRequest, ProjectChangeResult, ProjectSwitchNotice, ScopedSubagentEvent, ServerMsg, SwitchProjectRequest } from "./types";

const RECONNECT_DELAY_MS = 500;
const MAX_RECONNECT_DELAY_MS = 10_000;
const STALE_AFTER_MS = 12_000;
const FOREGROUND_STALE_AFTER_MS = 8_000;
const SUPPORTED_PROTOCOL_VERSION = 1;

interface SocketRuntime {
  socket: WebSocket | null;
  delivery?: { receive: (msg: ServerMsg) => void; interrupt: () => void };
  sddPending?: { cwd: string; id: number; finish: (result: SddResult) => void };
  gitPending?: { cwd: string; finish: (result: GitResult) => void };
  projectPending?: { request: ProjectChangeRequest; finish: (result: ProjectChangeResult) => void };
  awaitingTree?: boolean;
  reconnectTimer: ReturnType<typeof setTimeout> | null;
  reconnectDelay: number;
  mounted: boolean;
  lastMessageAt: number;
  firstConnect: boolean;
  opening: boolean;
}

export function encodeGitAction(request: Extract<ClientMsg, { type: "git_action" }>): string {
  // The guest generates an ID when plain HTTP lacks randomUUID.
  const request_id = request.request_id ?? globalThis.crypto?.randomUUID?.();
  const retry_key = request.retry_key ?? request_id;
  return JSON.stringify({ ...request, request_id, retry_key });
}

function websocketUrl(url: string, resume: boolean): string {
  const params = new URLSearchParams(window.location.search);
  const token = getBrowserAccessToken(window.location.search);
  const session = (resume && useStore.getState().sessionId) || params.get("session");
  if (!token && !session) return url;
  const query = new URLSearchParams();
  if (token) query.set("token", token);
  if (session) query.set("session", session);
  return `${url}?${query.toString()}`;
}

type SwitchAction = "cancel" | "stop" | "retry" | "force-sync";

export function switchResponse(notice: ProjectSwitchNotice, action: SwitchAction): SwitchProjectRequest | null {
  const request = { type: "switch_project", path: notice.path } as const;
  if (notice.type === "project_switch_blocked") {
    return action === "stop" ? { ...request, force: true } : null;
  }
  if (notice.status !== "failed") return null;
  if (action === "retry") return request;
  return action === "force-sync" ? { ...request, force_sync: true } : null;
}

function interruptWrites(runtime: SocketRuntime) {
  runtime.delivery?.interrupt();
  runtime.awaitingTree = false;
  runtime.projectPending?.finish({ type: "error", message: "连接中断，操作结果未知。请先返回项目列表核对项目和工作区模式。" });
  const sdd = runtime.sddPending;
  if (sdd) sdd.finish({ type: "sdd_result", cwd: sdd.cwd, request_id: sdd.id, view: null,
    error: "连接中断，请刷新需求后核对结果。" });
  const pending = runtime.gitPending;
  runtime.gitPending = undefined;
  if (pending) pending.finish({ type: "git_result", cwd: pending.cwd, ok: false, view: null,
    message: "连接中断，操作结果未知。请先检查仓库状态后再操作。" });
}

export function useWebSocket(url: string) {
  const [workspaceError, setWorkspaceError] = useState("");
  const [retrying, setRetrying] = useState(false);
  const [blockedSwitch, setBlockedSwitch] = useState<(ProjectSwitchNotice & { socket: WebSocket }) | null>(null);
  const runtimeRef = useRef<SocketRuntime>({
    socket: null,
    reconnectTimer: null,
    reconnectDelay: RECONNECT_DELAY_MS,
    mounted: false,
    lastMessageAt: 0,
    firstConnect: false,
    opening: false,
  });

  const connect = useCallback(() => {
    const runtime = runtimeRef.current;
    if (!runtime.mounted || runtime.opening) return;
    if (runtime.socket?.readyState === WebSocket.OPEN
      || runtime.socket?.readyState === WebSocket.CONNECTING) return;
    if (runtime.reconnectTimer) {
      clearTimeout(runtime.reconnectTimer);
      runtime.reconnectTimer = null;
    }

    setBlockedSwitch(null);
    runtime.opening = true;
    const generation = useStore.getState().beginConnection();
    breathController.consumeConnection("connecting");

    void (async () => {
      try {
        // A remote/mobile launch already carries its explicit QR token. A
        // direct local page first obtains an independent HttpOnly ticket; the
        // custom header prevents a cross-site form from minting that cookie.
        if (!getBrowserAccessToken(window.location.search)) {
          const response = await fetch("/api/auth/bootstrap", {
            method: "POST",
            credentials: "same-origin",
            cache: "no-store",
            headers: { "X-NonoClaw-Bootstrap": "1" },
          });
          if (!response.ok) throw new Error("local authentication bootstrap failed");
        }

        const current = runtimeRef.current;
        if (!current.mounted
          || generation !== useStore.getState().connectionGeneration) {
          current.opening = false;
          return;
        }

        let initialSnapshot = true;
        let initialInfo = true;
        const socket = new WebSocket(websocketUrl(url, current.firstConnect));
        current.socket = socket;
        current.opening = false;
        current.lastMessageAt = Date.now();

        socket.onopen = () => {
          const latest = runtimeRef.current;
          if (!latest.mounted || latest.socket !== socket
            || !useStore.getState().markConnected(generation)) {
            try { socket.close(); } catch {}
            return;
          }
          latest.firstConnect = true;
          latest.lastMessageAt = Date.now();
          latest.reconnectDelay = RECONNECT_DELAY_MS;
          breathController.consumeConnection("connected");

          // Remove a queued command only after this generation successfully sends
          // it. A failed send remains queued for the next generation.
          for (const entry of [...useStore.getState().outboundQueue]) {
            try {
              socket.send(JSON.stringify(entry.message));
              useStore.getState().acknowledgeOutbound(entry.id);
            } catch {
              try { socket.close(); } catch {}
              break;
            }
          }
        };

        socket.onmessage = (event) => {
          const latest = runtimeRef.current;
          if (!latest.mounted || latest.socket !== socket
            || generation !== useStore.getState().connectionGeneration) return;
          latest.lastMessageAt = Date.now();
          try {
            const message = JSON.parse(event.data as string) as ServerMsg;
            const change = latest.projectPending;
            if (change && message.type === "error" && message.operation === change.request.type) {
              change.finish({ type: "error", message: sanitizeBrowserText(message.message || "项目操作失败") });
              return;
            }
            if (message.type === "projects_list" && message.created_path && change?.request.type === "create_project") {
              change.finish({ type: "created", path: message.created_path });
            }
            if (message.type === "workspace_migration") {
              if (change?.request.type !== "migrate_workspace" || message.cwd !== change.request.cwd
                || message.mode !== (change.request.action === "migrate" ? "native" : "hybrid")
                || typeof message.archive !== "string") return;
              latest.awaitingTree = true;
              setWorkspaceError("");
              change.finish(message);
              return;
            }
            if (message.type === "info" && (initialInfo || message.project_root !== useStore.getState().fileTreeRoot)) {
              initialInfo = false;
              latest.awaitingTree = true;
              setWorkspaceError("");
            }
            if (message.type === "file_tree") {
              latest.awaitingTree = false;
              setWorkspaceError("");
              setRetrying(false);
            }
            if (message.type === "error" && message.operation === "native_workspace") {
              setWorkspaceError(sanitizeBrowserText(message.message || "VM 工作区暂不可用"));
              return;
            }
            if (message.type === "sdd_result") {
              const sdd = latest.sddPending;
              if (sdd && sdd.cwd === message.cwd && sdd.id === message.request_id) sdd.finish(message);
              return;
            }
            const pending = latest.gitPending;
            if (message.type === "git_result" || (message.type === "error" && message.operation === "git_action")) {
              if (!pending || (message.type === "git_result" && pending.cwd !== message.cwd)) return;
              latest.gitPending = undefined;
              pending.finish(message.type === "git_result" ? message : {
                type: "git_result", cwd: pending.cwd, ok: false, view: null, message: message.message,
              });
              socket.send(JSON.stringify({ type: "git_refresh" }));
              socket.send(JSON.stringify({ type: "file_tree" }));
              return;
            }
            if (message.type === "project_switch_blocked" || message.type === "project_sync") {
              const now = Date.now();
              const current = useStore.getState().operation;
              if (message.type === "project_sync") {
                useStore.getState().setOperation({
                  kind: "project_sync",
                  status: message.status === "syncing" ? "active" : message.status === "failed" ? "failure" : "success",
                  label: message.status === "syncing" ? "正在同步项目" : message.status === "failed" ? "项目同步失败" : "项目同步完成",
                  detail: message.path,
                  startedAt: current?.startedAt ?? now,
                  updatedAt: now,
                });
              } else {
                useStore.getState().setOperation({
                  kind: "run",
                  status: "waiting",
                  label: "等待停止任务后切换项目",
                  detail: message.active_summary || `${message.active_runs} 个任务仍在运行或排队`,
                  startedAt: current?.startedAt ?? now,
                  updatedAt: now,
                });
              }
              setBlockedSwitch(message.type === "project_sync" && message.status === "completed"
                ? null : { ...message, socket });
              return;
            }
            if (message.type === "error" && message.operation === "switch_project") setBlockedSwitch(null);
            if (initialSnapshot && message.type === "messages_loaded") {
              initialSnapshot = false;
              // A new transport replays from a fresh baseline, even when the
              // session revision did not advance during the disconnect.
              discardPendingDeltas();
              useStore.setState({ sessionRevision: -1, snapshotRevision: -1,
                runSequences: {}, terminalRuns: {}, runOrder: [] });
            }
            latest.delivery?.receive(message);
            dispatchServerMessage(message);
          } catch {
            // Never echo malformed frames: they may contain prompts, credentials,
            // attachment data, or unsafe upstream errors.
            console.error("[ws] message rejected");
          }
        };

        socket.onclose = () => {
          const latest = runtimeRef.current;
          if (!latest.mounted || latest.socket !== socket
            || !useStore.getState().markDisconnected(generation)) return;
          interruptWrites(latest);
          const currentOperation = useStore.getState().operation;
          if (currentOperation && (currentOperation.status === "active" || currentOperation.status === "cancelling")) {
            useStore.getState().setOperation({
              ...currentOperation,
              status: "waiting",
              label: "连接中断，正在恢复",
              detail: "当前任务状态会在重连后核对",
              updatedAt: Date.now(),
            });
          }
          setRetrying(false);
          latest.socket = null;
          setBlockedSwitch(null);
          breathController.consumeConnection("disconnected");
          if (latest.reconnectTimer) return;
          const delay = latest.reconnectDelay;
          latest.reconnectTimer = setTimeout(() => {
            const next = runtimeRef.current;
            next.reconnectTimer = null;
            next.reconnectDelay = Math.min(next.reconnectDelay * 1.5, MAX_RECONNECT_DELAY_MS);
            connect();
          }, delay);
        };

        socket.onerror = () => {
          if (runtimeRef.current.socket !== socket) return;
          try { socket.close(); } catch {}
        };
      } catch {
        const current = runtimeRef.current;
        current.opening = false;
        if (!current.mounted
          || generation !== useStore.getState().connectionGeneration
          || !useStore.getState().markDisconnected(generation)) return;
        breathController.consumeConnection("disconnected");
        if (current.reconnectTimer) return;
        const delay = current.reconnectDelay;
        current.reconnectTimer = setTimeout(() => {
          const next = runtimeRef.current;
          next.reconnectTimer = null;
          next.reconnectDelay = Math.min(next.reconnectDelay * 1.5, MAX_RECONNECT_DELAY_MS);
          connect();
        }, delay);
      }
    })();
  }, [url]);

  /** Restart at most once: a generation already CONNECTING owns recovery. */
  const forceReconnect = useCallback(() => {
    const runtime = runtimeRef.current;
    runtime.reconnectDelay = RECONNECT_DELAY_MS;
    if (runtime.reconnectTimer) {
      clearTimeout(runtime.reconnectTimer);
      runtime.reconnectTimer = null;
    }
    if (runtime.socket?.readyState === WebSocket.CONNECTING) return;
    interruptWrites(runtime);
    setRetrying(false);
    const previous = runtime.socket;
    runtime.socket = null;
    try { previous?.close(); } catch {}
    connect();
  }, [connect]);

  // A write belongs to exactly one live connection. Losing its response
  // requires inspecting the repository again, never replaying the command.
  function gitAction(request: Extract<ClientMsg, { type: "git_action" }>): Promise<GitResult> {
    const runtime = runtimeRef.current;
    const socket = runtime.socket;
    const state = useStore.getState();
    if (runtime.gitPending || runtime.projectPending || socket?.readyState !== WebSocket.OPEN || state.fileTreeRoot !== request.cwd
      || state.projectInfo?.git?.source !== "vm") {
      return Promise.resolve({ type: "git_result", cwd: request.cwd, ok: false, view: null,
        message: "项目已切换、连接不可用或操作进行中，请稍后检查仓库。" });
    }
    const startedAt = Date.now();
    useStore.getState().setOperation({ kind: "git", status: "active", label: "正在执行 Git 操作", detail: request.action.kind, startedAt, updatedAt: startedAt });
    return new Promise((finish) => {
      const waitsForAlignment = ["align", "inspect", "alignment_status"].includes(request.action.kind);
      const deadline = window.setTimeout(() => {
        if (runtime.socket === socket && runtime.gitPending === pending) forceReconnect();
      }, waitsForAlignment ? 610_000 : 310_000);
      const pending = { cwd: request.cwd, finish: (result: GitResult) => {
        window.clearTimeout(deadline);
        const now = Date.now();
        useStore.getState().setOperation({ kind: "git", status: result.ok ? "success" : "failure", label: result.ok ? "Git 操作完成" : "Git 操作失败", detail: result.message, startedAt, updatedAt: now });
        finish(result);
      } };
      runtime.gitPending = pending;
      try { socket.send(encodeGitAction(request)); } catch { interruptWrites(runtime); }
    });
  }

  function executeSdd(cwd: string, prompt: string, signal: AbortSignal): Promise<Evidence> {
    const runtime = runtimeRef.current;
    const socket = runtime.socket;
    const state = useStore.getState();
    if (signal.aborted || runtime.delivery || runtime.projectPending || runtime.awaitingTree || runtime.gitPending ||
        socket?.readyState !== WebSocket.OPEN || state.fileTreeRoot !== cwd || !state.sessionId ||
        state.cancelling || state.compacting || state.multiRun || state.agentRunning) {
      return Promise.reject(new Error("请先确认当前项目连接，并等待其他操作结束。"));
    }
    return new Promise((resolve, reject) => {
      const evidence: Evidence = { run: "", summary: "", tests: [], failed: false, inspected: false };
      const observe = collectTools(evidence);
      const finish = (error?: string) => {
        runtime.delivery = undefined;
        signal.removeEventListener("abort", cancel);
        if (error) reject(new Error(error));
        else resolve(evidence);
      };
      const cancel = () => {
        const current = useStore.getState();
        if (current.sessionId === state.sessionId && (!current.activeRunId || current.activeRunId === evidence.run)) {
          try { socket.send(JSON.stringify({type: "cancel"})); } catch { /* no replay */ }
        }
        finish("已停止连续执行，请核对当前任务状态。");
      };
      runtime.delivery = {
        interrupt: () => finish("连接中断，已停止后续任务。请核对当前运行。"),
        receive: msg => {
          const current = useStore.getState();
          if (current.sessionId !== state.sessionId || current.fileTreeRoot !== cwd || msg.type === "run_queued") {
            return finish("项目、会话或运行队列发生变化，请核对当前任务。");
          }
          if (msg.type === "run_attached") {
            if (msg.session_id !== state.sessionId || msg.prompt !== null || evidence.run) return finish("检测到其他运行。");
            evidence.run = msg.run_id;
          } else if (msg.type === "error" && (!msg.run_id || msg.run_id === evidence.run)) {
            finish(sanitizeBrowserText(msg.message));
          } else if ((msg.type === "done" || msg.type === "event") && evidence.run &&
                     msg.run_id === evidence.run && msg.session_id === state.sessionId) {
            if (msg.type === "event") return observe(msg.event);
            if (current.cancelling || msg.stop_reason !== "end_turn") return finish("运行未正常结束，已停止。");
            evidence.summary = msg.text;
            finish();
          }
        },
      };
      signal.addEventListener("abort", cancel);
      const selected = state.availableModels.find(m => m.name === state.model);
      try {
        socket.send(JSON.stringify({type: "run", prompt, model: selected?.name, harness_mode: state.harnessMode,
          reasoning_effort: selected?.reasoning_efforts?.includes(state.reasoningEffort ?? "") ? state.reasoningEffort : undefined}));
      } catch { return interruptWrites(runtime); }
      state.setAgentRunning(true);
      const startedAt = Date.now();
      state.setOperation({ kind: "run", status: "active", label: "SDD 正在执行", detail: "需求与开发流程", startedAt, updatedAt: startedAt });
      state.addMessage({id: "sdd-" + Date.now(), role: "user", content: prompt});
    });
  }

  const sequence = useRef(0);
  const sddAction = useCallback((cwd: string, action: SddAction, afterRun = false): Promise<SddResult> => {
    const runtime = runtimeRef.current;
    const socket = runtime.socket;
    const id = ++sequence.current;
    if (runtime.sddPending || runtime.projectPending || socket?.readyState !== WebSocket.OPEN
        || cwd !== useStore.getState().fileTreeRoot) {
      return Promise.resolve({ type: "sdd_result", cwd, request_id: id, view: null,
        error: "请确认项目连接，待当前操作完成后再刷新。" });
    }
    return new Promise(resolve => {
      const timer = window.setTimeout(forceReconnect, 120_000);
      runtime.sddPending = { cwd, id, finish: result => {
        window.clearTimeout(timer);
        runtime.sddPending = undefined;
        resolve(result);
      }};
      try { socket.send(JSON.stringify({ type: "sdd_action", cwd, request_id: id, after_run: afterRun, action })); }
      catch { interruptWrites(runtime); }
    });
  }, [forceReconnect]);

  function changeProject(request: ProjectChangeRequest): Promise<ProjectChangeResult> {
    const runtime = runtimeRef.current;
    const socket = runtime.socket;
    const state = useStore.getState();
    if (runtime.projectPending || runtime.gitPending || socket?.readyState !== WebSocket.OPEN
      || (request.type === "migrate_workspace" && (request.cwd !== state.fileTreeRoot
          || state.agentRunning || state.multiRun || state.compacting || getBrowserAccessToken(window.location.search)))) {
      return Promise.resolve({ type: "error", message: "请在本机连接当前项目，等待任务结束后再操作。" });
    }
    const startedAt = Date.now();
    useStore.getState().setOperation({ kind: "project_sync", status: "active", label: request.type === "create_project" ? "正在创建项目" : "正在迁移工作区", detail: "准备项目状态", startedAt, updatedAt: startedAt });
    return new Promise(resolve => {
      // Drop the transport on timeout so a late acknowledgement cannot
      // complete a subsequent request on the same connection.
      const timer = window.setTimeout(forceReconnect, request.type === "create_project" ? 120_000 : 1_800_000);
      runtime.projectPending = { request, finish: result => {
        window.clearTimeout(timer);
        runtime.projectPending = undefined;
        const now = Date.now();
        useStore.getState().setOperation({ kind: "project_sync", status: result.type === "error" ? "failure" : "success", label: result.type === "error" ? "项目操作失败" : "项目操作完成", detail: result.type === "error" ? result.message : undefined, startedAt, updatedAt: now });
        resolve(result);
      } };
      try { socket.send(JSON.stringify(request)); } catch { interruptWrites(runtime); }
    });
  }

  const send = useCallback((message: ClientMsg) => {
    if (message.type === "sdd_action" || message.type === "git_action" || message.type === "create_project" || message.type === "migrate_workspace") return;
    if (message.type === "run") {
      const mode = useStore.getState().harnessMode;
      if (mode) message = { ...message, harness_mode: mode };
    }
    const runtime = runtimeRef.current;
    const socket = runtime.socket;
    const current = useStore.getState();
    if (message.type === "project_info_refresh") {
      const now = Date.now();
      current.setOperation({ kind: "project_sync", status: "active", label: "正在刷新项目状态", detail: "读取 VM、文件和 Git 权威来源", startedAt: now, updatedAt: now });
    } else if (message.type === "git_refresh") {
      const now = Date.now();
      current.setOperation({ kind: "git", status: "active", label: "正在刷新 Git 状态", detail: current.projectInfo?.runtime?.git_authority === "vm" ? "读取 VM 仓库" : "读取宿主机仓库", startedAt: now, updatedAt: now });
    } else if (message.type === "file_tree" && current.projectInfo?.runtime?.workspace_authority === "vm") {
      const now = Date.now();
      current.setOperation({ kind: "vm", status: "active", label: "正在读取 VM 工作区", detail: current.projectInfo.runtime.workspace_root, startedAt: now, updatedAt: now });
    }
    // Control messages must not wait for a fresh stream event. A model can
    // spend a long time in a provider/tool call with no websocket traffic,
    // and delaying cancel until the stale-connection recovery path leaves
    // the UI in "stopping" while the run keeps working.
    const isControlMessage = message.type === "cancel" || message.type === "clear" || message.type === "compact";
    const healthy = !!socket
      && socket.readyState === WebSocket.OPEN
      && (isControlMessage || runtime.sddPending || runtime.gitPending || runtime.projectPending || runtime.awaitingTree || message.type === "file_tree" || message.type === "open_file"
        || message.type === "git_show" || message.type === "git_refresh" || Date.now() - runtime.lastMessageAt < STALE_AFTER_MS);
    if (healthy) {
      try {
        socket.send(JSON.stringify(message));
        if (message.type === "file_tree") runtime.awaitingTree = true;
        if (message.type === "git_show") {
          useStore.getState().setPendingCommit({ sha: message.sha, output: "正在读取提交…" });
        }
        return;
      } catch {}
    }
    // Never replay a request for a different repository after reconnect.
    if (message.type === "open_file") {
      dispatchServerMessage({ type: "error", operation: "open_file", message: "连接中断，请重新打开文件。" });
    } else if (message.type !== "git_show" && message.type !== "file_tree") useStore.getState().enqueueOutbound(message);
    forceReconnect();
  }, [forceReconnect]);

  useEffect(() => {
    const runtime = runtimeRef.current;
    runtime.mounted = true;
    connect();

    const onVisibility = () => {
      const current = runtimeRef.current;
      if (document.visibilityState !== "visible" || !current.mounted || !current.firstConnect) return;
      const stale = !current.socket
        || current.socket.readyState !== WebSocket.OPEN
        || Date.now() - current.lastMessageAt > FOREGROUND_STALE_AFTER_MS;
      if (stale && !current.sddPending && !current.gitPending && !current.projectPending && !current.awaitingTree) forceReconnect();
    };
    document.addEventListener("visibilitychange", onVisibility);

    return () => {
      const current = runtimeRef.current;
      interruptWrites(current);
      current.mounted = false;
      current.opening = false;
      document.removeEventListener("visibilitychange", onVisibility);
      if (current.reconnectTimer) clearTimeout(current.reconnectTimer);
      current.reconnectTimer = null;
      const socket = current.socket;
      current.socket = null;
      try { socket?.close(); } catch {}
      const state = useStore.getState();
      state.cleanupConnection();
      state.cancelMultiRun();
      state.setPendingPermission(null);
      state.setPendingQuestion(null);
      clearMobileAccessToken();
      breathController.consumeConnection("closed");
    };
  }, [connect, forceReconnect]);

  function resolveSwitch(action: SwitchAction) {
    setBlockedSwitch(null);
    if (!blockedSwitch) return;
    const request = switchResponse(blockedSwitch, action);
    if (!request) return;
    // Never queue destructive confirmation for replay after reconnecting.
    const { socket } = blockedSwitch;
    if (runtimeRef.current.socket !== socket || socket.readyState !== WebSocket.OPEN) return;
    socket.send(JSON.stringify(request));
  }

  function retryWorkspace() {
    if (retrying) return;
    setRetrying(true);
    send({ type: "file_tree" });
    send({ type: "git_refresh" });
  }

  return { send, gitAction, executeSdd, sddAction, changeProject, workspaceError, retrying, retryWorkspace, forceReconnect, blockedSwitch, resolveSwitch };
}

export function supportsProtocol(version: number | undefined): boolean {
  return version === undefined || version <= SUPPORTED_PROTOCOL_VERSION;
}

function acceptRunMessage(
  message: {
    protocol_version?: number;
    run_id?: string;
    session_id?: string;
    session_revision?: number;
    sequence?: number;
  },
  terminal: boolean,
): boolean {
  if (!supportsProtocol(message.protocol_version)) return false;
  if (terminal) {
    const { activeRunId, sessionId } = useStore.getState();
    if (message.session_id !== undefined && sessionId && message.session_id !== sessionId) return false;
    if (activeRunId && message.run_id !== activeRunId) return false;
  }
  if (message.run_id === undefined
    || message.session_id === undefined
    || message.session_revision === undefined
    || message.sequence === undefined) return true;
  return useStore.getState().acceptRunMessage({
    runId: message.run_id,
    sessionId: message.session_id,
    sessionRevision: message.session_revision,
    sequence: message.sequence,
  }, terminal);
}

function displayErrorMessage(message: Extract<ServerMsg, { type: "error" }>): string {
  const text = sanitizeBrowserText(message.message || "");
  if (text && text !== "operation failed") return text;
  const operation = sanitizeBrowserText(message.operation || "");
  if (operation) return `操作失败（${operation}）`;
  return "操作失败";
}

/**
 * Streaming-delta frame coalescing: providers emit many small text/thinking
 * deltas per turn; committing each one to the store re-renders the whole
 * message list per delta. Buffer deltas and flush once per animation frame
 * (both kinds keep their arrival order — one combined flush preserves the
 * text/thinking interleave because append order follows arrival order).
 */
const deltaBuffer: Array<{ text: string; thinking: boolean }> = [];
let deltaFlushScheduled = false;

/** Flush any pending coalesced deltas now (stream end, run end). */
function flushDeltas(): void {
  if (!deltaBuffer.length) return;
  const state = useStore.getState();
  let text = "";
  let thinkingText = "";
  for (const delta of deltaBuffer) {
    if (delta.thinking) {
      if (text) { state.appendStreaming(text); text = ""; }
      thinkingText += delta.text;
    } else {
      if (thinkingText) { state.appendThinking(thinkingText); thinkingText = ""; }
      text += delta.text;
    }
  }
  if (text) state.appendStreaming(text);
  if (thinkingText) state.appendThinking(thinkingText);
  deltaBuffer.length = 0;
}

export function discardPendingDeltas(): void {
  deltaBuffer.length = 0;
}

function scheduleDelta(text: string, thinking: boolean): void {
  deltaBuffer.push({ text, thinking });
  if (deltaFlushScheduled) return;
  deltaFlushScheduled = true;
  const flush = () => {
    deltaFlushScheduled = false;
    flushDeltas();
  };
  // requestAnimationFrame batches to paint cadence; the setTimeout fallback
  // covers hidden tabs where rAF is throttled to never.
  if (typeof requestAnimationFrame === "function") {
    requestAnimationFrame(flush);
  } else {
    setTimeout(flush, 16);
  }
}

/** Deterministic protocol dispatcher; ordering decisions are delegated to pure store transitions. */
export function dispatchServerMessage(message: ServerMsg): void {
  const state = useStore.getState();
  switch (message.type) {
    case "info": {
      const previousRoot = state.fileTreeRoot;
      setBrowserHistoryRedaction(message.redact_history !== false);
      state.setInfo(message, setMobileAccessToken(message.auth_token));
      if (previousRoot && message.project_root && previousRoot !== message.project_root) {
        const now = Date.now();
        state.setOperation({
          kind: "project_sync",
          status: "success",
          label: "项目已切换",
          detail: message.project_root,
          projectRoot: message.project_root,
          sessionId: message.session_id,
          startedAt: state.operation?.startedAt ?? now,
          updatedAt: now,
        });
      }
      break;
    }
    case "operation_snapshot":
      // The server sends this frame before WorkspaceReady during a project
      // switch. It is the authoritative boundary for the new project, so it
      // must replace stale local records even while fileTreeRoot still names
      // the previous project.
      state.replaceOperationHistory(message.operations, message.next_cursor);
      break;
    case "operation_history": {
      if (!state.fileTreeRoot || !message.project_root || message.project_root === state.fileTreeRoot) {
        state.mergeOperationHistory(message.operations, message.next_cursor);
      }
      break;
    }
    case "operation_update": {
      if (!state.fileTreeRoot || !message.project_root || message.project_root === state.fileTreeRoot) {
        const operation = message.operation;
        state.setOperation({
          id: operation.id,
          kind: operation.kind,
          status: operation.status,
          label: operation.label,
          detail: operation.detail,
          projectRoot: operation.project_root,
          sessionId: operation.session_id,
          startedAt: operation.started_at_ms,
          updatedAt: operation.updated_at_ms,
        });
      }
      break;
    }
    case "session_list":
      state.setSessions(message.sessions);
      break;
    case "messages_loaded": {
      if (!supportsProtocol(message.protocol_version)) break;
      const accepted = message.session_id !== undefined && message.revision !== undefined
        ? state.acceptSnapshot(message.session_id, message.revision)
        : state.acceptLegacySnapshot();
      if (accepted) {
        // The server keeps the compact transcript for model execution and
        // sends the original transcript separately for display. The latter is
        // browser-only and never enters a subsequent model request.
        const displayMessages = message.display_messages;
        state.loadMessages(
          displayMessages && displayMessages.length > 0 ? displayMessages : message.messages,
          displayMessages && displayMessages.length > 0 ? displayMessages.length : message.total,
        );
        // Rehydrate persisted per-run timing traces so the trajectory ledger
        // replays with precise step windows (thinking spans, first token,
        // tool boundaries) instead of inferring from message commit times.
        state.loadPersistedTraces(message.traces);
        // Restore cumulative token usage so the right-rail in/out display
        // survives a page refresh. These are real API token counts accumulated
        // across all completed runs in this session.
        if (message.cumulative_usage) {
          state.setUsageTotal({
            input: message.cumulative_usage.input_tokens ?? 0,
            output: message.cumulative_usage.output_tokens ?? 0,
            cacheRead: message.cumulative_usage.cache_read_input_tokens ?? 0,
            cacheWrite: message.cumulative_usage.cache_creation_input_tokens ?? 0,
          });
        }
      }
      break;
    }
    case "history_page": {
      // Older messages for a tail-windowed session. Guard against pages from
      // a superseded session arriving after a switch.
      if (message.session_id === state.sessionId) {
        state.prependHistory(message.messages, message.remaining ?? 0);
      }
      break;
    }
    case "file_tree":
      state.setFileTree(message.root, message.entries);
      if (state.operation?.kind === "vm" && state.operation.status === "active") {
        state.setOperation({ ...state.operation, status: "success", label: "VM 工作区已同步", detail: `${message.entries.length} 个条目`, updatedAt: Date.now() });
      } else if (state.operation?.kind === "project_sync" && state.operation.status === "active") {
        state.setOperation({ ...state.operation, detail: `项目文件已加载 · ${message.entries.length} 个条目`, updatedAt: Date.now() });
      }
      break;
    case "file_tree_expanded":
      state.mergeFileTree(message.root, message.entries);
      break;
    case "workspace_ready":
      // Publish the active root immediately. The full file tree and Insight
      // snapshot follow asynchronously and replace this empty shell.
      if (!state.fileTreeRoot) state.setFileTree(message.root, []);
      state.setOperation({
        kind: "project_sync",
        status: "active",
        label: "正在准备项目",
        detail: message.root,
        projectRoot: message.root,
        startedAt: state.operation?.startedAt ?? Date.now(),
        updatedAt: Date.now(),
      });
      break;
    case "tool_schema":
      state.setToolSchema(message.name, message.input_schema);
      break;
    case "session_prompts":
      state.setSessionPrompts(message.session_id, message.prompts);
      break;
    case "project_info":
      state.setProjectInfo(message.info);
      if (state.operation?.kind === "project_sync" && state.operation.status === "active") {
        state.setOperation({
          ...state.operation,
          status: "success",
          label: "项目状态已刷新",
          detail: message.info.runtime?.workspace_authority === "vm" ? "文件与 Git 以 VM 为准" : "文件与 Git 以宿主机为准",
          updatedAt: Date.now(),
        });
      }
      break;
    case "models_health":
      state.setModelsHealth(message.results);
      break;
    case "provider_balances":
      state.setProviderBalances(message.balances, message.fetched_at_ms);
      break;
    case "projects_list":
      state.setProjects(message.projects);
      break;
    case "proxy_status":
      if (state.projectInfo) {
        useStore.setState({ projectInfo: { ...state.projectInfo, proxy: sanitizeProjectInfo(message.proxy) } });
      }
      break;
    case "system_probe":
      if (state.projectInfo) {
        state.setProjectInfo({ ...state.projectInfo, system: message.system });
      }
      break;
    case "git_status":
      if (state.projectInfo?.cwd === message.cwd) {
        state.setProjectInfo({ ...state.projectInfo, git: message.git });
        if (state.operation?.kind === "git" && state.operation.status === "active") {
          state.setOperation({
            ...state.operation,
            status: "success",
            label: "Git 状态已更新",
            detail: message.git.state === "ready" ? `${message.git.branch ?? "当前分支"} · ${message.git.source.toUpperCase()}` : "仓库状态不可用",
            updatedAt: Date.now(),
          });
        }
      }
      break;
    case "git_show":
      if (state.pendingCommit?.sha === message.sha) {
        state.setPendingCommit({ sha: message.sha, output: message.output });
      }
      break;
    case "event": {
      const event = message.event;
      const now = message.timestamp_ms ?? Date.now();
      const activeOperation = (update: Partial<OperationState>, fallback: OperationState["kind"] = "run") => {
        const current = useStore.getState().operation;
        const base: OperationInput = current ?? {
          kind: fallback,
          status: "active",
          label: "正在执行任务",
          startedAt: now,
          updatedAt: now,
        };
        state.setOperation({ ...base, ...update, updatedAt: now });
      };
      if (event.kind === "run_started") activeOperation({ kind: "run", status: "active", label: "Agent 正在执行", runId: message.run_id });
      if (event.kind === "tool_queued") activeOperation({ kind: "tool", status: "waiting", label: "工具等待执行", detail: event.tool_name, toolName: event.tool_name, runId: message.run_id }, "tool");
      if (event.kind === "permission_requested") activeOperation({ kind: "tool", status: "waiting", label: "等待权限确认", detail: event.tool_name, toolName: event.tool_name, runId: message.run_id }, "tool");
      if (event.kind === "tool_execution_started") activeOperation({ kind: "tool", status: "active", label: `${event.tool_name || "工具"} 正在执行`, detail: event.tool_name, toolName: event.tool_name, runId: message.run_id }, "tool");
      if (event.kind === "tool_result") activeOperation({ kind: "tool", status: event.ok === false ? "failure" : "success", label: event.ok === false ? "工具执行失败" : "工具执行完成", detail: event.name || event.id, executionLocation: event.execution_location, runId: message.run_id }, "tool");
      if (event.kind === "cancellation_requested") activeOperation({ kind: "run", status: "cancelling", label: "正在停止任务", runId: message.run_id });
      if (event.kind === "run_error") activeOperation({ kind: "run", status: "failure", label: "任务失败", detail: event.message || event.detail, runId: message.run_id });
      if (event.kind === "run_finished") activeOperation({ kind: "run", status: event.status === "cancelled" ? "info" : event.status === "failed" ? "failure" : "success", label: event.status === "cancelled" ? "任务已停止" : event.status === "failed" ? "任务失败" : "任务完成", runId: message.run_id });
      // Child ordering and lifecycle are entirely scoped to child_sequence.
      // Never let child events advance parent run metadata, trace, breath,
      // streaming/model/usage, or terminal state.
      if (event.kind === "subagent_event") {
        const current = useStore.getState();
        if (supportsProtocol(message.protocol_version) && acceptScopedEnvelope({
          sessionId: current.sessionId,
          sessionRevision: current.sessionRevision,
          snapshotRevision: current.snapshotRevision,
          awaitingSnapshot: current.awaitingSnapshot,
          terminalRuns: current.terminalRuns,
        }, {
          runId: message.run_id,
          sessionId: message.session_id,
          sessionRevision: message.session_revision,
          sequence: message.sequence,
        })) {
          current.applySubagentEvent(event as ScopedSubagentEvent);
        }
        break;
      }
      // Manual compact has its own synthetic run ID and no subsequent done.
      const manualCompactDone = event.kind === "compacted" && state.compacting && !state.agentRunning;
      if (!acceptRunMessage(message, manualCompactDone)) break;
      if (
        useStore.getState().cancelling
        && (event.kind === "text_delta" || event.kind === "thinking_delta")
      ) {
        break;
      }
      const traceEntry = traceEntryFromEvent(message);
      if (traceEntry) state.addTraceEntry(traceEntry);
      if (event.kind === "run_started") state.setXrayBudget(null);
      if (event.kind === "token_budget_breakdown") {
        // The final provider request can differ from the initial plan.
        const previous = state.xrayBudget;
        const reuseSystem = event.system?.[0]?.name === "provider_request_system"
          && previous?.system_chars === event.system_chars && previous?.system?.length;
        state.setXrayBudget(reuseSystem ? { ...event, system: previous.system } : event);
      }
      breathController.consume(event);
      switch (event.kind) {
        case "text_delta":
          state.ensureStreaming();
          scheduleDelta(event.text || "", false);
          break;
        case "thinking_delta":
          state.ensureStreaming();
          scheduleDelta(event.text || "", true);
          break;
        case "tool_use_start":
          state.addToolCard(event.id || "", event.name || "unknown", event.input, message.timestamp_ms);
          break;
        case "tool_result":
          state.updateToolResult(event.id || "", event.ok ?? false, event.preview || "", message.timestamp_ms);
          break;
        case "assistant_done":
          flushDeltas();
          state.finishStreaming();
          break;
        case "model_info":
          // Only adopt a reported model name that actually exists in the
          // configured profile list. A proxy/gateway may echo a truncated or
          // alias name which would
          // otherwise silently corrupt the composer's model selector and the
          // next run would fail with "model client configuration is invalid".
          if (event.model && state.availableModels.some((m) => m.name === event.model)) {
            state.setModel(event.model);
          }
          break;
        case "task_changed":
          if (event.change) state.addTaskChange(event.change);
          break;
        case "compacting":
        case "compaction_started":
          state.setCompacting(true);
          break;
        case "compacted":
          state.setCompacting(false);
          if ((event.removed ?? 0) > 0) {
            state.addMessage({
              id: message.event_id || `compacted-${message.timestamp_ms ?? Date.now()}`,
              role: "system",
              content: `compacted: removed ${event.removed ?? 0}, kept ${event.kept ?? 0} messages`,
            });
          }
          break;
        case "usage_updated": {
          // Engine sends cumulative totals every turn — overwrite (not add).
          const total = event.total;
          if (total && typeof total === "object") {
            const n = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);
            state.setRunUsage({
              input: n((total as Record<string, unknown>).input_tokens),
              output: n((total as Record<string, unknown>).output_tokens),
              cacheRead: n((total as Record<string, unknown>).cache_read_input_tokens),
              cacheWrite: n((total as Record<string, unknown>).cache_creation_input_tokens),
            }, "live");
          }
          break;
        }
      }
      break;
    }
    case "permission_required":
      state.setPendingPermission(message);
      breathController.consumePrompt("permission", true);
      break;
    case "question_required":
      state.setPendingQuestion(message);
      breathController.consumePrompt("question", true);
      break;
    case "done": {
      if (!acceptRunMessage(message, true)) break;
      useStore.setState({ pendingPermission: null, pendingQuestions: [] });
      flushDeltas();
      state.finishStreaming();
      state.setCompacting(false);
      // A user stop cancels the whole multi-model sequence. Treating the
      // cancelled run like a successful step would immediately schedule the
      // next model and make commands continue after Stop was clicked.
      if (message.stop_reason === "cancelled") state.cancelMultiRun();
      breathController.consumeTerminal("success", message.stop_reason ?? undefined);
      state.addTraceEntry(traceTerminalEntry(message, "done", {
        usage: message.usage,
        turns: message.turns,
        stop_reason: message.stop_reason,
      }));
      state.completeRun();
      state.setOperation({ kind: "run", status: message.stop_reason === "cancelled" ? "info" : "success", label: message.stop_reason === "cancelled" ? "任务已停止" : "任务完成", runId: message.run_id, startedAt: useStore.getState().operation?.startedAt ?? (message.timestamp_ms ?? Date.now()), updatedAt: message.timestamp_ms ?? Date.now() });
      const input = message.usage.input_tokens ?? 0;
      const output = message.usage.output_tokens ?? 0;
      const cacheRead = message.usage.cache_read_input_tokens ?? 0;
      const cacheWrite = message.usage.cache_creation_input_tokens ?? 0;
      state.setRunUsage({ input, output, cacheRead, cacheWrite }, "final");
      const parts = [`in ${input.toLocaleString()}`, `out ${output.toLocaleString()}`];
      if (cacheRead) parts.push(`cache read ${cacheRead.toLocaleString()}`);
      if (cacheWrite) parts.push(`cache write ${cacheWrite.toLocaleString()}`);
      state.addMessage({
        id: `usage-${message.run_id ?? message.timestamp_ms ?? Date.now()}`,
        role: "system",
        content: `${message.turns ?? 1} turn${(message.turns ?? 1) > 1 ? "s" : ""} · ${parts.join(", ")}`,
      });
      break;
    }
    case "run_attached": {
      if (message.session_id !== state.sessionId) break;
      useStore.setState({ agentRunning: true, activeRunId: message.run_id, cancelling: false });
      state.setOperation({ kind: "run", status: "active", label: "任务正在执行", detail: "已接管后台运行", runId: message.run_id, startedAt: state.operation?.startedAt ?? Date.now(), updatedAt: Date.now() });
      if (message.prompt) state.addMessage({
        id: `prompt-${message.run_id}`, role: "user", content: sanitizeBrowserText(message.prompt),
      });
      if (message.truncated) state.addMessage({
        id: `partial-${message.run_id}`, role: "system", content: "已恢复历史记录，运行中的任务仅回放最近的输出。",
      });
      break;
    }
    case "prompt_resolved":
      state.resolvePermission(message.request_id);
      state.resolveQuestion(message.request_id);
      break;
    case "run_queued": {
      // Server-side bounded FIFO accepted this run. The position is a
      // snapshot, so surface it as a one-off note instead of tracking a
      // counter the client cannot keep truthful (entries ahead may dispatch
      // before this frame is even rendered).
      state.addMessage({
        id: `queued-${Date.now()}`,
        role: "system",
        content: `⏳ queued — position ${message.position} (starts automatically when the current run finishes)`,
      });
      state.setOperation({ kind: "run", status: "waiting", label: "任务正在排队", detail: `队列位置 ${message.position}`, runId: state.activeRunId ?? undefined, startedAt: state.operation?.startedAt ?? Date.now(), updatedAt: Date.now() });
      break;
    }
    case "error": {
      if (message.operation === "git_show" && !message.run_id) {
        if (state.pendingCommit) {
          state.setPendingCommit({ sha: state.pendingCommit.sha, output: "无法读取该提交，请刷新 Git 面板后重试。" });
        }
        break;
      }
      // Another client switched projects. The server closes this stale
      // connection and onclose reconnects to the new project.
      if (message.operation === "project_context_changed" && !message.run_id) break;
      if (!acceptRunMessage(message, message.run_id !== undefined)) break;
      const nativeOpenFailed = message.operation === "open_file" &&
        state.projects.some(p => p.path === state.fileTreeRoot && p.mode === "native");
      // Keep the VM viewer mounted when a file cannot be opened.  The open
      // request is sent after the viewer is shown, so closing it here made a
      // failed bead/fact click look like a one-frame flash.  The viewer can
      // surface its own connection state while the error remains visible in
      // the chat trace.
      const safeMessage = nativeOpenFailed
        ? "未能在 VM 桌面打开文件，请确认路径及桌面是否可用。"
        : displayErrorMessage(message);
      if (nativeOpenFailed) state.setVmScreenError(safeMessage);
      const setupFailed = !state.activeRunId && (
        !message.operation || ["run", "run_lease", "queue_full", "build_model_client", "build_subagent_client"].includes(message.operation)
      );
      if (message.run_id !== undefined || setupFailed) {
        useStore.setState({ pendingPermission: null, pendingQuestions: [] });
        flushDeltas();
        state.finishStreaming();
        state.setAgentRunning(false);
        state.setCancelling(false);
        state.setCompacting(false);
        state.cancelMultiRun();
        state.setOperation({ kind: "run", status: "failure", label: "任务失败", detail: safeMessage, runId: message.run_id, startedAt: state.operation?.startedAt ?? Date.now(), updatedAt: Date.now() });
        if (state.runUsageBase) {
          state.setRunUsage({ input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, "final");
        }
      } else if (message.operation === "compact_session") {
        state.setCompacting(false);
      }
      if (message.run_id !== undefined) {
        state.addTraceEntry(traceTerminalEntry(message, "wire_error", { message: safeMessage }));
        breathController.consumeTerminal("error", safeMessage);
        state.addMessage({
          id: `err-${message.run_id ?? message.timestamp_ms ?? Date.now()}`,
          role: "system",
          content: `Error: ${safeMessage}`,
        });
      } else {
        // A background refresh or bridge check must not become a fake chat
        // turn. Keep it in the execution trace so the failed operation and
        // trace ID remain available without placing a red error below the
        // user's unrelated successful answer.
        state.addTraceEntry(traceTerminalEntry(message, "wire_error", {
          message: safeMessage,
          operation: message.operation,
          code: message.code,
          trace_id: message.trace_id,
        }));
        if (message.operation && message.operation !== "project_context_changed") {
          const now = Date.now();
          state.setOperation({
            kind: message.operation === "git_action" ? "git" : "tool",
            status: "failure",
            label: "后台操作失败",
            detail: safeMessage,
            startedAt: now,
            updatedAt: now,
          });
        }
        breathController.signalError(safeMessage);
      }
      break;
    }
  }
}
