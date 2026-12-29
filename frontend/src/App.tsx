import { openDesktop } from "./desktop";
import "./desktop.css";
import { Icon } from "./components/Icon";
import { useRef, useEffect, useLayoutEffect, useCallback, useState } from "react";
import { breathController } from "./breath";
import { useStore } from "./store";
import { discardPendingDeltas, useWebSocket } from "./websocket";
import ChatView from "./components/ChatView";
import ApiLogDrawer from "./components/ApiLogDrawer";
import VmScreenDrawer from "./components/VmScreenDrawer";
import CommitDialog from "./components/CommitDialog";
import FileTree from "./components/FileTree";
import { useRemoteCheck } from "./useRemoteCheck";
import SddPanel from "./components/SddPanel";
import { useSdd } from "./useSdd";
import { getBrowserAccessToken } from "./security";
import GitPane from "./components/GitPane";
import InsightRail from "./components/InsightRail";
import InputBox from "./components/InputBox";
import PermissionDialog from "./components/PermissionDialog";
import ProjectTree, { projectModeLabel } from "./components/ProjectTree";
import QrDialog from "./components/QrDialog";
import QuestionDialog from "./components/QuestionDialog";
import SessionPicker from "./components/SessionPicker";
import SessionRail from "./components/SessionRail";
import StatusBar from "./components/StatusBar";
import TrajectoryGovernance from "./components/TrajectoryGovernance";
import VideoStudio from "./components/VideoStudio";
import OperationCenter from "./components/OperationCenter";

const WS_PROTO = window.location.protocol === "https:" ? "wss" : "ws";
const WS_URL = `${WS_PROTO}://${window.location.host}/ws`;

import type { AttachmentRef } from "./types";

export default function App() {
  const { send, gitAction, executeSdd, sddAction, changeProject, workspaceError, retrying, retryWorkspace, blockedSwitch, resolveSwitch } = useWebSocket(WS_URL);
  const syncing = blockedSwitch?.type === "project_sync" && blockedSwitch.status === "syncing";
  const switchDialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (blockedSwitch && !switchDialog.current?.open) switchDialog.current?.showModal();
  }, [blockedSwitch]);
  const connectionStatus = useStore((s) => s.connectionStatus);
  const sessionId = useStore((s) => s.sessionId);
  const sessions = useStore((s) => s.sessions);
  const showSessionPicker = useStore((s) => s.showSessionPicker);
  const setShowSessionPicker = useStore((s) => s.setShowSessionPicker);
  const showApiLog = useStore((s) => s.showApiLog);
  const showVmScreen = useStore((s) => s.showVmScreen);
  const setShowApiLog = useStore((s) => s.setShowApiLog);
  const setShowVmScreen = useStore((s) => s.setShowVmScreen);
  const setVmScreenError = useStore((s) => s.setVmScreenError);
  const showGovernance = useStore((s) => s.showGovernance);
  const setShowGovernance = useStore((s) => s.setShowGovernance);
  const showVideoStudio = useStore((s) => s.showVideoStudio);
  const setShowVideoStudio = useStore((s) => s.setShowVideoStudio);
  const compacting = useStore((s) => s.compacting);
  const pendingPermission = useStore((s) => s.pendingPermission);
  // Questions queue in FIFO order (parallel AskUserQuestion calls must not
  // clobber each other); show only the current head of the queue.
  const pendingQuestion = useStore((s) => s.pendingQuestions[0] ?? null);
  const pendingCommit = useStore((s) => s.pendingCommit);
  const setPendingCommit = useStore((s) => s.setPendingCommit);
  const clearMessages = useStore((s) => s.clearMessages);
  const fileTree = useStore((s) => s.fileTree);
  const fileTreeRoot = useStore((s) => s.fileTreeRoot);
  const projects = useStore((s) => s.projects);
  const projectInfo = useStore((s) => s.projectInfo);
  const leftRailCollapsed = useStore((s) => s.leftRailCollapsed);
  const insightCollapsed = useStore((s) => s.insightCollapsed);
  const setBreathState = useStore((s) => s.setBreathState);
  const locatedMessageId = useStore((s) => s.locatedMessageId);
  const setLocatedMessage = useStore((s) => s.setLocatedMessage);
  const [showQr, setShowQr] = useState(false);
  const [everConnected, setEverConnected] = useState(false);
  const [showSurfacing, setShowSurfacing] = useState(false);
  const toolsHidden = useStore((s) => s.toolsHidden);
  const empty = useStore(s => s.messages.length === 0);
  const [workspace, setWorkspace] = useState(false);
  const [projectsOpen, setProjectsOpen] = useState(false);
  const projectPath = fileTreeRoot || projectInfo?.cwd || "";
  const sdd = useSdd(fileTreeRoot, sddAction, executeSdd);
  const handleSdd = sdd.handle;
  const project = projects.find(p => p.path === projectPath);
  const projectName = project?.name || projectPath.split(/[\\/]/).filter(Boolean).pop() || "本地项目";
  const native = project?.mode === "native";
  const modeLabel = project?.mode && projectModeLabel[project.mode];
  const [railSections, setRailSections] = useState<{ files: boolean; sessions: boolean; git: boolean }>(() => {
    try {
      const raw = localStorage.getItem("nonoclaw:rail-sections");
      if (raw) {
        const parsed = JSON.parse(raw);
        return {
          files: parsed.files !== false,
          sessions: parsed.sessions !== false,
          git: parsed.git !== false,
        };
      }
    } catch {}
    return { files: true, sessions: true, git: true };
  });
  const toggleRailSection = useCallback((key: "files" | "sessions" | "git") => {
    setRailSections((prev) => {
      const next = { ...prev, [key]: !prev[key] };
      try { localStorage.setItem("nonoclaw:rail-sections", JSON.stringify(next)); } catch {}
      return next;
    });
  }, []);

  useEffect(() => breathController.subscribe(({ phase, label }) => {
    setBreathState(phase, label);
  }), [setBreathState]);

  useEffect(() => {
    if (connectionStatus === "connected") setEverConnected(true);
  }, [connectionStatus]);

  // Initial project information can arrive before VM prewarming finishes.
  const gitRetries = useRef(0);
  useEffect(() => {
    gitRetries.current = 0;
  }, [projectPath, connectionStatus, workspace]);
  useEffect(() => {
    const git = projectInfo?.git;
    if (git?.state === "ready") gitRetries.current = 0;
    if (workspaceError || connectionStatus !== "connected" || git?.source !== "vm"
        || git.state !== "unavailable" || gitRetries.current >= 5) return;
    const timer = window.setTimeout(() => {
      gitRetries.current++;
      send({ type: "git_refresh" });
    }, 3000 * (gitRetries.current + 1));
    return () => window.clearTimeout(timer);
  }, [connectionStatus, projectInfo?.git, projectPath, send, workspace, workspaceError]);

  // Surfacing overlay: ONLY on the very first connect (initial page load).
  // After that, all reconnects are silent — the UI stays usable and
  // send/refresh recover the connection lazily with no overlay.
  useEffect(() => {
    if (everConnected) {
      setShowSurfacing(false);
    } else if (connectionStatus !== "connected") {
      setShowSurfacing(true);
    } else {
      setShowSurfacing(false);
    }
  }, [connectionStatus, everConnected]);

  const chatRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (connectionStatus === "connected") {
      // The server sends the registry and file tree on both connect and
      // switch. Requesting another tree would immediately retry failed clones.
      // Sync the frontend's initial permission mode to the server.
      const mode = useStore.getState().permissionMode;
      send({ type: "set_permission_mode", mode });
    }
  }, [connectionStatus, send]);

  useEffect(() => {
    const handler = (event: Event) => {
      const cursor = (event as CustomEvent<{ cursor?: string }>).detail?.cursor;
      send({ type: "operation_history", ...(cursor ? { cursor } : {}), limit: 24 });
    };
    window.addEventListener("nonoclaw:operation-history-page", handler);
    return () => window.removeEventListener("nonoclaw:operation-history-page", handler);
  }, [send]);

  const userScrolledUp = useRef(false);
  const transcriptRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    const chat = chatRef.current;
    const transcript = transcriptRef.current;
    if (!chat || !transcript) return;

    userScrolledUp.current = false;
    const followLatest = () => {
      if (!userScrolledUp.current) chat.scrollTop = chat.scrollHeight;
    };
    followLatest();
    // Both streaming content and a smaller viewport can move the bottom.
    const observer = new ResizeObserver(followLatest);
    observer.observe(transcript);
    observer.observe(chat);
    return () => observer.disconnect();
  }, [sessionId]);

  // Locate a message jumped to from the session rail: scroll into view and
  // briefly highlight it, then release the marker.
  useEffect(() => {
    if (!locatedMessageId) return;
    userScrolledUp.current = true;
    const frame = requestAnimationFrame(() => {
      document
        .getElementById(`msg-${locatedMessageId}`)
        ?.scrollIntoView({ block: "center", behavior: "smooth" });
    });
    const timer = window.setTimeout(() => setLocatedMessage(null), 3200);
    return () => {
      cancelAnimationFrame(frame);
      window.clearTimeout(timer);
    };
  }, [locatedMessageId, setLocatedMessage]);

  const handleScroll = useCallback(() => {
    const el = chatRef.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    userScrolledUp.current = !atBottom;
  }, []);

  const addMessage = useStore((s) => s.addMessage);

  const agentRunning = useStore((s) => s.agentRunning);
  const multiRun = useStore((s) => s.multiRun);
  const { remoteCheck, observe } = useRemoteCheck(native && connectionStatus === "connected" ? projectPath : "",
    !!fileTreeRoot && projectInfo?.cwd === fileTreeRoot && projectInfo.git?.source === "vm" &&
    projectInfo.git.state === "ready" && !sdd.props && !agentRunning && !multiRun && !compacting && !blockedSwitch, gitAction);
  const cancelling = useStore((s) => s.cancelling);
  const setCancelling = useStore((s) => s.setCancelling);

  // Restores now ship the full history, so trajectory surfaces need no
  // separate hydration round-trip — the callback remains as a stable no-op
  // anchor for the InsightRail prop.
  const hydrateTrajectoryHistory = useCallback(() => {}, []);

  // ESC key during a run (foreground or background) sends an immediate
  // cancel. The backend CancellationToken tree stops provider streams,
  // tool execution, child agents, and background tasks.
  const handleCancel = useCallback(() => {
    if (!agentRunning || cancelling) return;
    setCancelling(true);
    discardPendingDeltas();
    send({ type: "cancel" });
  }, [agentRunning, cancelling, send, setCancelling]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented && !blockedSwitch && !projectsOpen && !showSessionPicker && useStore.getState().agentRunning) {
        e.preventDefault();
        handleCancel();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleCancel, blockedSwitch, projectsOpen, showSessionPicker]);

  // Multi-model sequencing is owned by the run slice. The timer is scoped to
  // this mounted app and is cancelled on unmount or any session boundary.
  useEffect(() => {
    const nextModel = multiRun?.nextModel;
    if (!nextModel) return;
    const timer = window.setTimeout(() => {
      const state = useStore.getState();
      if (state.multiRun?.nextModel !== nextModel) return;
      const label = state.availableModels.find((item) => item.name === nextModel)?.label || nextModel;
      state.addMessage({
        id: `multi-${nextModel}-${Date.now()}`,
        role: "system",
        content: `🟢 running ${label}…`,
      });
      const prompt = state.multiRun.prompt;
      state.consumeMultiModel(nextModel);
      send({ type: "run", prompt, model: nextModel });
    }, 600);
    return () => window.clearTimeout(timer);
  }, [multiRun?.nextModel, send]);

  const handleSubmit = useCallback(
    (prompt: string, attachments: AttachmentRef[], previewUrls?: Record<string, string>) => {
      const cmd = prompt.trim();
      if (!attachments.length && handleSdd(cmd)) return;
      if (cmd === "/clear") {
        useStore.getState().setAgentRunning(false);
        clearMessages();
        send({ type: "clear" });
        return;
      }
      if (cmd === "/compact") {
        if (agentRunning) {
          useStore.getState().setAgentRunning(false);
          send({ type: "cancel" });
        }
        useStore.getState().setCompacting(true);
        addMessage({
          id: `sys-${Date.now()}`,
          role: "system",
          content: "compacting…",
        });
        send({ type: "compact" });
        return;
      }
      // /multi model1,model2 <prompt> — run the same prompt against multiple
      // models sequentially and display results labeled by model name.
      if (cmd.startsWith("/multi")) {
        const multiMatch = cmd.match(/^\/multi\s+([\w\-.]+(?:,\s*[\w\-.]+)*)\s+(.+)/s);
        if (!multiMatch || multiMatch[2].trim().length === 0) {
          addMessage({
            id: `sys-${Date.now()}`,
            role: "system",
            content: "Usage: /multi model1,model2 your prompt\n\nExample: /multi deepseek-v4-pro,glm-5.2 你好\n\nAvailable models: " +
              useStore.getState().availableModels.map(m => m.name).join(", "),
          });
          return;
        }
        const models = multiMatch[1].split(",").map((s) => s.trim()).filter(Boolean);
        const realPrompt = multiMatch[2].trim();
        if (models.length < 2) {
          addMessage({
            id: `sys-${Date.now()}`,
            role: "system",
            content: "/multi needs at least 2 models, got: " + models.join(", "),
          });
          return;
        }
        const label = (m: string) => {
          const info = useStore.getState().availableModels.find((x) => x.name === m);
          return info?.label || m;
        };
        addMessage({
          id: `user-${Date.now()}`,
          role: "user",
          content: `[compare: ${models.map(label).join(", ")}]\n${realPrompt}`,
        });
        userScrolledUp.current = false;
        // Label the first model before sending it (subsequent models are
        // labelled by the owned multi-run effect).
        addMessage({
          id: `sys-${Date.now()}`,
          role: "system",
          content: `🟢 running ${label(models[0])}…`,
        });
        // Queue ownership and sequencing live in the run slice; the mounted
        // effect above advances one model only after an accepted terminal.
        useStore.getState().startMultiRun(models.slice(1), realPrompt);
        useStore.getState().setAgentRunning(true);
        const startedAt = Date.now();
        useStore.getState().setOperation({ kind: "run", status: "active", label: "多模型任务正在执行", detail: models.join(", "), startedAt, updatedAt: startedAt });
        send({ type: "run", prompt: realPrompt, model: models[0] });
        return;
      }
      // /skill-name — the server activates and injects the skill body. The
      // browser receives metadata only and never retains raw skill prompts.
      const slashMatch = cmd.match(/^\/(\S+)/);
      if (slashMatch) {
        const skillName = slashMatch[1];
        const skills = useStore.getState().projectInfo?.skills ?? [];
        const found = skillName === "compact" || skillName === "clear"
          ? undefined
          : skills.find((s) => s.name === skillName);
        if (found) {
          addMessage({
            id: `sys-${Date.now()}`,
            role: "system",
            content: `⚡ activated skill: /${found.name} — ${found.description}`,
          });
        }
      }
      addMessage({
        id: `user-${Date.now()}`,
        role: "user",
        content: prompt,
        attachments: attachments.map(({ id, filename }) => ({
          filename,
          previewUrl: previewUrls?.[id],
        })),
      });
      userScrolledUp.current = false;
      useStore.getState().setAgentRunning(true);
      const startedAt = Date.now();
      useStore.getState().setOperation({ kind: "run", status: "active", label: "Agent 正在执行", detail: projectName, startedAt, updatedAt: startedAt });
      const store = useStore.getState();
      const activeModel = store.availableModels.length > 0 ? store.model : undefined;
      // Only send an effort the active model actually declares.
      const declared = store.availableModels.find((item) => item.name === activeModel)?.reasoning_efforts ?? [];
      const reasoningEffort = declared.includes(store.reasoningEffort ?? "") ? store.reasoningEffort : undefined;
      send({ type: "run", prompt, model: activeModel, reasoning_effort: reasoningEffort, attachments: attachments.length ? attachments : undefined });
    },
    [send, clearMessages, addMessage, handleSdd, agentRunning]
  );

  const resolvePermission = useStore((s) => s.resolvePermission);
  const resolveQuestion = useStore((s) => s.resolveQuestion);

  const handlePermission = useCallback(
    (decision: "allow" | "deny") => {
      if (!pendingPermission) return;
      send({
        type: "permission_decision",
        request_id: pendingPermission.request_id,
        decision,
      });
      resolvePermission(pendingPermission.request_id);
      breathController.consumePrompt("permission", false);
    },
    [send, pendingPermission, resolvePermission]
  );

  const handleQuestion = useCallback(
    (answer: string | null) => {
      if (!pendingQuestion) return;
      send({
        type: "question_answer",
        request_id: pendingQuestion.request_id,
        answer,
      });
      resolveQuestion(pendingQuestion.request_id);
      breathController.consumePrompt("question", false);
    },
    [send, pendingQuestion, resolveQuestion]
  );

  const handleResume = useCallback(
    (id: string) => {
      setWorkspace(false);
      if (window.innerWidth <= 760) useStore.getState().setLeftRailCollapsed(true);
      if (id === sessionId) {
        setLocatedMessage(null);
        userScrolledUp.current = false;
        const chat = chatRef.current;
        if (chat) chat.scrollTop = chat.scrollHeight;
      } else {
        useStore.getState().requestResume(id, send);
      }
      setShowSessionPicker(false);
    },
    [send, sessionId, setLocatedMessage, setShowSessionPicker]
  );

  const handleNew = useCallback(() => {
    setWorkspace(false);
    if (window.innerWidth <= 760) useStore.getState().setLeftRailCollapsed(true);
    useStore.getState().prepareNewSession();
    send({ type: "new_session" });
    setShowSessionPicker(false);
  }, [send, setShowSessionPicker]);

  useEffect(() => {
    const shortcuts = (e: KeyboardEvent) => {
      if (e.isComposing || e.repeat) return;
      if (projectsOpen || showSessionPicker || pendingPermission || pendingQuestion) return;
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      const key = e.key.toLowerCase();
      if (key === "k" || key === "n") {
        e.preventDefault();
        if (key === "k") setShowSessionPicker(true);
        else handleNew();
      }
    };
    window.addEventListener("keydown", shortcuts);
    return () => window.removeEventListener("keydown", shortcuts);
  }, [handleNew, setShowSessionPicker, projectsOpen, showSessionPicker, pendingPermission, pendingQuestion]);

  const handleOpenFile = useCallback(
    (path: string, forceCode: boolean) => {
      if (native) {
        setVmScreenError(null);
        setShowVmScreen(true);
      }
      send({ type: "open_file", path, force_code: forceCode && !native });
    },
    [send, native, setShowVmScreen, setVmScreenError]
  );

  const bodyClass = [
    "app-body",
    leftRailCollapsed ? "rail-collapsed" : "",
    insightCollapsed ? "insight-collapsed" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <>
      <div className="app-root">
        <StatusBar
          onNew={handleNew}
          onOpenSessions={() => setShowSessionPicker(true)}
          onShowQr={() => setShowQr(true)}
          onWorkspace={() => { useStore.getState().setLeftRailCollapsed(false); setWorkspace(true); }}
        />
        <OperationCenter />
        <div className={bodyClass}>
          {!leftRailCollapsed && <button className="rail-shade" aria-label="关闭侧栏" onClick={() => useStore.getState().toggleLeftRail()} />}
          <aside className="rail">
            <nav className="desk-nav">
              <button onClick={handleNew}><Icon name="write"/>新对话<kbd>Ctrl N</kbd></button>
              <button onClick={() => setShowSessionPicker(true)}><Icon name="search"/>搜索对话<kbd>Ctrl K</kbd></button>
              <button onClick={() => {
                if (!workspace) send({ type: "git_refresh" });
                setWorkspace(!workspace);
              }}>
                <Icon name={workspace ? "back" : "files"}/>{workspace ? "返回对话" : "文件与 Git"}
                {!workspace && native && !!remoteCheck?.behind && remoteCheck.branch === projectInfo?.git?.branch && remoteCheck.head === projectInfo?.git?.head && <kbd title="远端新提交">↓ {remoteCheck.behind}</kbd>}
              </button>
              {!getBrowserAccessToken(window.location.search) && <button disabled={!fileTreeRoot}
                onClick={() => sdd.open()}><Icon name="spec"/>需求与开发</button>}
              {window.nonoDesktop && <>
                <button onClick={() => openDesktop("wiki")} title="在 Obsidian 中打开全局知识库"><Icon name="book"/>知识库</button>
                <button onClick={() => openDesktop("settings")}><Icon name="settings"/>全局设置</button>
              </>}
            </nav>
            {workspace && <>
              <div className={`rail__files${railSections.files ? "" : " rail__files--collapsed"}`}>
                <FileTree
                  key={`${projectPath}:${native}`}
                  native={native}
                  root={fileTreeRoot}
                  entries={fileTree}
                  onOpen={handleOpenFile}
                  onRefresh={() => send({ type: "file_tree" })}
                  onExpand={(path) => send({ type: "file_tree_expand", path })}
                  onSwitchProject={(path) => send({ type: "switch_project", path })}
                  collapsed={!railSections.files}
                  onToggleCollapsed={() => toggleRailSection("files")}
                />
              </div>
              <div className={`rail__git${railSections.git ? "" : " rail__section--collapsed"}`}>
                <GitPane
                  key={`${projectPath}:${native}`}
                  native={native}
                  git={projectInfo?.git ?? null}
                  hostImport={!!project?.can_rollback}
                  remoteCheck={remoteCheck}
                  onAction={(action) => gitAction({ type: "git_action", cwd: projectPath, action }).then(result =>
                    observe(result, action.kind === "fetch" || (action.kind === "incoming" && action.source === "remote")))}
                  onRefresh={() => send({ type: "git_refresh" })}
                  onShow={(sha) => send({ type: "git_show", sha })}
                  collapsed={!railSections.git}
                  onToggleCollapsed={() => toggleRailSection("git")}
                />
              </div>
            </>}
            {!workspace && (
              <div className={`rail__sessions${railSections.sessions ? "" : " rail__section--collapsed"}`}>
                <SessionRail
                  sessions={sessions}
                  currentId={sessionId}
                  onResume={handleResume}
                  send={send}
                  collapsed={!railSections.sessions}
                  onToggleCollapsed={() => toggleRailSection("sessions")}
                />
              </div>
            )}
            <button className="desk-project" title={projectPath} onClick={() => setProjectsOpen(true)}>
              <Icon name="project"/><span>{projectName}</span>{modeLabel && <small>{modeLabel}</small>}<Icon name="down" size={15}/>
            </button>
          </aside>
          <main className={empty ? "stage is-empty" : "stage"}>
            <div ref={chatRef} className="chat-scroll" onScroll={handleScroll}>
              <div ref={transcriptRef}>
                <ChatView key={JSON.stringify([projectPath, sessionId])} toolsHidden={toolsHidden} send={send} />
              </div>
            </div>
            {!projectInfo && !workspaceError && connectionStatus === "connected" &&
              <div className="workspace-status" role="status">
                {native
                  ? (fileTreeRoot ? "正在加载 VM 项目资料…" : "正在准备 VM 工作区…")
                  : "正在加载项目资料…"}
              </div>}
            {workspaceError && <div className="workspace-status" role="alert">
              <span>{workspaceError}</span>
              <button className="btn btn--ghost" disabled={retrying} onClick={retryWorkspace}>{retrying ? "重试中…" : "重试"}</button>
            </div>}
            {sdd.background && <div className="workspace-status sdd-background" role="status">
              <Icon name="spec" size={15}/><span>需求与开发：{sdd.background.progress || "正在执行…"}</span>
              <button className="btn btn--ghost" onClick={() => sdd.background?.open()}>查看</button>
              <button className="btn btn--ghost" onClick={() => sdd.background?.stop()}>停止</button>
            </div>}
            <InputBox
              onSubmit={handleSubmit}
              onCancel={handleCancel}
              disabled={compacting || agentRunning}
              acceptsQueued={agentRunning && !compacting}
              cancelling={cancelling}
              onSetPermissionMode={(mode) => {
                useStore.getState().setPermissionMode(mode);
                send({ type: "set_permission_mode", mode });
              }}
              onSetModel={(name) => {
                send({ type: "set_model", name });
                useStore.getState().setModel(name);
              }}
              onSetReasoningEffort={(effort) => useStore.getState().setReasoningEffort(effort)}
            />
            <div className="desk-context">
              {leftRailCollapsed && <button onClick={() => setProjectsOpen(true)} title={projectPath}><Icon name="files" size={15}/>{projectName}{modeLabel && ` · ${modeLabel}`}<Icon name="down" size={13}/></button>}
              {projectInfo?.git?.state === "ready" && projectInfo.git.branch && <span><Icon name="branch" size={14}/>{projectInfo.git.branch}</span>}
              <small>Ctrl / ⌘ + Enter 发送</small>
            </div>
          </main>
          {!insightCollapsed && <aside className="insight">
            <InsightRail
              info={projectInfo}
              onOpen={handleOpenFile}
              onRefresh={() => { useStore.getState().beginInsightRefresh(); send({ type: "project_info_refresh" }); }}
              onTrajectoryOpen={hydrateTrajectoryHistory}
              send={send}
            />
          </aside>}
        </div>
      </div>

      {blockedSwitch && (
        <dialog ref={switchDialog} className="dialog project-switch-dialog"
          aria-labelledby="switch-title" onCancel={event => {
            if (syncing) event.preventDefault();
            else resolveSwitch("cancel");
          }}>
          {blockedSwitch.type === "project_switch_blocked" ? (
            <>
              <div className="dialog__title" id="switch-title">停止任务并切换项目？</div>
              <div className="dialog__body">
                当前有 {blockedSwitch.active_runs} 个任务正在运行或排队。切换会停止当前项目的所有任务，包括其他会话和后台任务。
                {blockedSwitch.active_summary && <><br /><strong>{blockedSwitch.active_summary}</strong></>}
              </div>
            </>
          ) : syncing ? (
            <div className="dialog__title" id="switch-title" role="status">{native ? "正在切换项目，请稍候…" : "正在同步 VM 文件，请稍候…"}</div>
          ) : (
            <>
              <div className="dialog__title" id="switch-title" role="alert">VM 文件同步失败，项目未切换</div>
              <div className="dialog__body">
                强制切换可能导致 VM 中尚未同步的修改丢失。建议重新同步，或取消切换并检查当前项目。
              </div>
            </>
          )}
          <pre className="dialog__pre">目标项目　{blockedSwitch.path}</pre>
          {!syncing && (
            <div className="dialog__actions">
              {blockedSwitch.type === "project_switch_blocked" ? (
                <>
                  <button className="btn btn--ghost" onClick={() => resolveSwitch("cancel")}>留在当前项目</button>
                  <button className="btn btn--danger" onClick={() => resolveSwitch("stop")}>停止任务并切换</button>
                </>
              ) : (
                <>
                  <button className="btn btn--ghost" onClick={() => resolveSwitch("cancel")}>取消切换</button>
                  <button className="btn btn--danger" onClick={() => resolveSwitch("force-sync")}>强制切换</button>
                  <button className="btn btn--primary" onClick={() => resolveSwitch("retry")}>重新同步</button>
                </>
              )}
            </div>
          )}
        </dialog>
      )}
      {sdd.props && !(sdd.props.running && (pendingPermission || pendingQuestion)) && <SddPanel key={fileTreeRoot} {...sdd.props}
        gitProps={!remoteCheck?.checking && projectInfo?.cwd === fileTreeRoot && projectInfo.git?.source === "vm" ? {
          cwd: fileTreeRoot, git: projectInfo.git, native, hostImport: !!project?.can_rollback,
          onAction: (action) => gitAction({ type: "git_action", cwd: fileTreeRoot, action }).then(result =>
            observe(result, action.kind === "fetch" || (action.kind === "incoming" && action.source === "remote"))),
        } : undefined} />}
      {projectsOpen && <ProjectTree onSddCreated={sdd.setCreated} projects={projects} activePath={projectPath} send={send}
        busy={agentRunning || !!multiRun || compacting || connectionStatus !== "connected"}
        changeProject={changeProject} onClose={() => setProjectsOpen(false)} />}
      {showSurfacing && <ConnectingOverlay />}
      {showSessionPicker && (
        <SessionPicker
          sessions={sessions}
          currentId={sessionId}
          onNew={handleNew}
          onResume={handleResume}
          onClose={() => setShowSessionPicker(false)}
        />
      )}
      {pendingPermission && (
        <PermissionDialog
          toolName={pendingPermission.tool_name}
          message={pendingPermission.message}
          input={pendingPermission.input}
          onAllow={() => handlePermission("allow")}
          onDeny={() => handlePermission("deny")}
        />
      )}
      {pendingQuestion && (
        <QuestionDialog
          key={pendingQuestion.request_id}
          prompt={pendingQuestion.prompt}
          options={pendingQuestion.options}
          context={pendingQuestion.context}
          urgency={pendingQuestion.urgency}
          format={pendingQuestion.format}
          onAnswer={handleQuestion}
        />
      )}
      {pendingCommit && (
        <CommitDialog
          sha={pendingCommit.sha}
          output={pendingCommit.output}
          onClose={() => setPendingCommit(null)}
        />
      )}
      {showQr && <QrDialog onClose={() => setShowQr(false)} />}
      {showApiLog && <ApiLogDrawer onClose={() => setShowApiLog(false)} />}
      {showVmScreen && <VmScreenDrawer onClose={() => {
        setShowVmScreen(false);
        setVmScreenError(null);
      }} />}
      {showGovernance && <TrajectoryGovernance onClose={() => setShowGovernance(false)} />}
      {showVideoStudio && <VideoStudio onClose={() => setShowVideoStudio(false)} />}
    </>
  );
}

/** Shown briefly while the WebSocket handshake completes. */
function ConnectingOverlay() {
  return (
    <div className="connect-overlay">
      <div className="connect-orb" />
      <div className="connect-label">正在连接 NonoClaw…</div>
    </div>
  );
}
