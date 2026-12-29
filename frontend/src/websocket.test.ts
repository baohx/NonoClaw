import { sddCommand, sddPrompt, type SddView } from "./sdd.ts";
import { useStore } from "./store.ts";
import { loadOperationHistory } from "./operationHistory.ts";
import { encodeGitAction, discardPendingDeltas, dispatchServerMessage, switchResponse } from "./websocket.ts";
import type { ProjectInfo, ServerMsg } from "./types.ts";

function assert(condition: boolean, message: string): asserts condition {
  if (!condition) throw new Error(`websocket invariant failed: ${message}`);
}

{
  const saved = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  const request = { type: "git_action", cwd: "/one", action: { kind: "inspect" } } as const;
  try {
    Object.defineProperty(globalThis, "crypto", { configurable: true, value: {} });
    assert(encodeGitAction(request) === JSON.stringify(request), "HTTP can defer the request ID to the VM");
    const id = "3f12a011-30e6-42f0-9698-685b9f6bb964";
    assert(JSON.parse(encodeGitAction({ ...request, request_id: id })).request_id === id, "retain supplied ID");
  } finally {
    if (saved) Object.defineProperty(globalThis, "crypto", saved);
    else Reflect.deleteProperty(globalThis, "crypto");
  }
}

{
  const path = "/target";
  const failed = { type: "project_sync", path, status: "failed" } as const;
  const active = { type: "project_switch_blocked", path, active_runs: 2 } as const;
  assert(!switchResponse(failed, "cancel"), "cancel leaves the original project open");
  const retry = switchResponse(failed, "retry");
  assert(retry?.path === path && !retry.force && !retry.force_sync, "retry requests strict sync");
  const force = switchResponse(failed, "force-sync");
  assert(force?.force_sync === true && !force.force, "sync override cannot stop active runs");
  const stop = switchResponse(active, "stop");
  assert(stop?.force === true && !stop.force_sync, "stopping runs does not bypass sync");
  assert(!switchResponse(active, "force-sync"), "new run requires a separate confirmation");
  assert(!switchResponse({ ...failed, status: "syncing" }, "force-sync"), "cannot skip ongoing sync");
}

function resetStore(): void {
  useStore.setState(useStore.getInitialState(), true);
}

{
  resetStore();
  dispatchServerMessage({ type: "workspace_ready", root: "/native", model: "fixture" });
  assert(useStore.getState().operation?.label === "正在准备项目", "workspace identity starts a visible project operation");
  dispatchServerMessage({ type: "file_tree", root: "/native", entries: [] });
  assert(useStore.getState().operation?.detail?.includes("项目文件已加载") === true, "file tree progress updates the project operation");
  resetStore();
}

{
  resetStore();
  const store = useStore.getState;
  const project = { path: "/one", name: "course", added_at: "" };
  store().setProjects([{ ...project, mode: "hybrid" }]);
  store().setFileTree(project.path, [{ name: "old", path: "old", is_dir: false, depth: 0 }]);
  store().setProjectInfo({ cwd: project.path } as ProjectInfo);
  store().setPendingCommit({ sha: "a".repeat(40), output: "patch" });
  dispatchServerMessage({ type: "projects_list", projects: [{ ...project, mode: "hybrid" }] });
  assert(store().fileTree.length === 1 && !!store().projectInfo && !!store().pendingCommit, "registry refresh preserves the current disk view");
  dispatchServerMessage({ type: "projects_list", projects: [{ ...project, mode: "native", can_rollback: true }] });
  assert(store().fileTreeRoot === project.path && !store().fileTree.length && !store().projectInfo && !store().pendingCommit,
    "changing disks at the same path clears stale files and Git data");
}

{
  resetStore();
  const store = useStore.getState;
  const sha = "a".repeat(40);
  const info = { cwd: "/one", git: { source: "vm", state: "ready", head: sha } } as ProjectInfo;
  store().setFileTree("/one", []);
  store().setProjectInfo(info);
  const previousGit = store().projectInfo?.git;
  const proxy = { mode: "auto", active: false, endpoint: "localhost:20171", probe: "failed", message: "直连" };
  dispatchServerMessage({ type: "proxy_status", proxy });
  assert(store().projectInfo?.proxy.probe === "failed" && store().projectInfo?.git === previousGit, "live proxy updates preserve project data");
  dispatchServerMessage({ type: "git_status", cwd: "/two", git: { ...info.git!, head: "stale" } });
  assert(store().projectInfo?.git?.head === sha, "ignore Git updates for other projects");
  dispatchServerMessage({ type: "git_status", cwd: "/one", git: { ...info.git!, branch: "guest-only" } });
  assert(store().projectInfo?.git?.branch === "guest-only", "refresh current VM branch");
  store().setPendingCommit({ sha, output: "" });
  dispatchServerMessage({ type: "git_show", sha, output: "vm patch" });
  assert(store().pendingCommit?.output === "vm patch", "selected VM patch loads");
  dispatchServerMessage({ type: "error", operation: "git_show", message: "not found" });
  assert(!store().messages.length && store().pendingCommit?.output !== "vm patch", "Git failure replaces stale patch outside chat");
  store().setFileTree("/two", []);
  store().setProjectInfo(info);
  dispatchServerMessage({ type: "git_show", sha, output: "old patch" });
  assert(!store().pendingCommit && !store().projectInfo, "switch discards old patches and snapshots");
  resetStore();
}

{
  resetStore();
  const storage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const saved = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => saved.get(key) ?? null,
    setItem: (key: string, value: string) => saved.set(key, value),
    removeItem: (key: string) => saved.delete(key),
  } });
  try {
    const startedAt = 1700000000010;
    useStore.getState().setOperation({
      kind: "run", status: "active", label: "Agent 正在执行 /home/baohx/project", startedAt, updatedAt: startedAt,
    });
    const raw = saved.get("nonoclaw:operation-history:v1");
    assert(typeof raw === "string" && raw.includes('"label":"Agent 正在执行 [PATH]"') && !raw.includes("projectRoot"),
      "operation history persists only the redacted audit fields");
    assert(loadOperationHistory()[0]?.label === "上次操作未确认", "in-flight audit records reload as unconfirmed");
    useStore.getState().setOperation({
      kind: "run", status: "success", label: "任务完成", startedAt, updatedAt: startedAt + 1,
    });
    assert(loadOperationHistory()[0]?.label === "任务完成" && loadOperationHistory()[0]?.status === "success",
      "completed audit records reload unchanged");
    saved.set("nonoclaw:operation-history:v1", JSON.stringify([{
      id: "interrupted", kind: "run", status: "active", label: "Agent 正在执行",
      startedAt, updatedAt: startedAt,
    }]));
    assert(loadOperationHistory()[0]?.status === "info" && loadOperationHistory()[0]?.label === "上次操作未确认",
      "in-flight records reload as explicitly unconfirmed");
    useStore.getState().clearOperationHistory();
    assert(saved.get("nonoclaw:operation-history:v1") === undefined && useStore.getState().operationHistory.length === 0,
      "clearing operation history removes completed audit records");
    useStore.getState().setOperation({
      kind: "run", status: "active", label: "Agent 正在执行", startedAt, updatedAt: startedAt,
    });
    useStore.getState().clearOperationHistory();
    assert(useStore.getState().operation?.status === "active" && useStore.getState().operationHistory.length === 1,
      "clearing history preserves an active operation");
  } finally {
    if (storage) Object.defineProperty(globalThis, "localStorage", storage);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
  resetStore();
}

{
  resetStore();
  const store = useStore.getState;
  const startedAt = 1700000000000;
  store().setOperation({ kind: "git", status: "active", label: "正在执行 Git 操作", startedAt, updatedAt: startedAt });
  const id = store().operation?.id;
  store().setOperation({ kind: "git", status: "success", label: "Git 操作完成", detail: "main", startedAt, updatedAt: startedAt + 10 });
  assert(!!id && store().operation?.id === id, "one operation keeps one stable ID across status updates");
  assert(store().operationHistory.length === 1 && store().operationHistory[0].status === "success",
    "operation history stores the latest state once");
  dispatchServerMessage({ type: "error", operation: "github_mcp", message: "bridge unavailable" });
  assert(store().operation?.status === "failure" && store().operation?.kind === "tool",
    "background operation failures enter the global operation center");
  assert(store().operationHistory.length === 2, "a distinct background failure gets its own history entry");
  resetStore();
}

{
  resetStore();
  const operation = (id: string, status: "active" | "success", updated: number) => ({
    id,
    project_root: "/one",
    kind: "git" as const,
    status,
    label: status === "active" ? "正在执行 Git 操作" : "Git 操作完成",
    started_at_ms: updated - 5,
    updated_at_ms: updated,
    retryable: true,
  });
  dispatchServerMessage({ type: "operation_snapshot", project_root: "/one", operations: [
    operation("current", "active", 20),
    operation("old", "success", 10),
  ], next_cursor: "10:old" });
  assert(useStore.getState().operation?.id === "current" && useStore.getState().operationHistory.length === 2,
    "server snapshot restores the latest operation and bounded project history");
  dispatchServerMessage({ type: "operation_history", project_root: "/one", operations: [
    operation("older", "success", 1),
  ], next_cursor: undefined });
  assert(useStore.getState().operationHistory.some((item) => item.id === "older"),
    "paged operation history merges older records without replacing the active operation");
  assert(useStore.getState().operationHistoryNextCursor === null,
    "the last page clears the server pagination cursor");
  dispatchServerMessage({ type: "operation_update", project_root: "/one", operation: operation("current", "success", 30) });
  assert(useStore.getState().operation?.id === "current" && useStore.getState().operation?.status === "success",
    "cross-client lifecycle updates replace the authoritative operation in place");
  dispatchServerMessage({ type: "operation_snapshot", project_root: "/one", operations: [] });
  assert(useStore.getState().operation === null && useStore.getState().operationHistory.length === 0,
    "an authoritative empty snapshot clears stale browser-only operation records");
  resetStore();
}

{
  resetStore();
  const store = useStore.getState;
  store().setFileTree("/balance", []);
  store().setProjectInfo({ cwd: "/balance", provider_balances: [] } as unknown as ProjectInfo);
  store().beginProviderBalanceCheck();
  dispatchServerMessage({
    type: "provider_balances",
    fetched_at_ms: 1700000000004,
    balances: [{ provider: "demo", summary: "$12", ok: true }],
  });
  assert(store().projectInfo?.provider_balances[0]?.summary === "$12", "balance response updates Insight data");
  assert(!store().providerBalancesChecking && store().providerBalancesFetchedAt === 1700000000004,
    "balance lookup clears its loading state");
  dispatchServerMessage({ type: "project_info", info: { cwd: "/balance", provider_balances: [] } as unknown as ProjectInfo });
  assert(store().projectInfo?.provider_balances.length === 0 && store().providerBalancesFetchedAt === null,
    "project refresh invalidates stale balance data");
  resetStore();
}

{
  resetStore();
  const storage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const saved = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => saved.get(key),
    setItem: (key: string, value: string) => saved.set(key, value),
    removeItem: (key: string) => saved.delete(key),
  } });
  try {
    const open = (root: string) => dispatchServerMessage({
      type: "info", session_id: root, model: "fixture", available_models: [],
      project_root: root, harness_mode: "full",
    });
    open("/one");
    assert(useStore.getState().harnessDefault === "full", "picker follows configured mode");
    useStore.getState().setHarnessMode("ultra");
    open("/two");
    assert(!useStore.getState().harnessMode, "override stays in first project");
    open("/one");
    assert(useStore.getState().harnessMode === "ultra", "override survives reopening");
    useStore.getState().setHarnessMode();
    open("/one");
    assert(!useStore.getState().harnessMode, "reset restores settings");
  } finally {
    if (storage) Object.defineProperty(globalThis, "localStorage", storage);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
}

{
  resetStore();
  const before = useStore.getState();
  dispatchServerMessage({
    type: "error", operation: "project_context_changed", message: "reconnecting",
  });
  assert(useStore.getState() === before, "project reconnect should not add chat errors");
}

{
  resetStore();
  dispatchServerMessage({
    type: "info", session_id: "old-session", model: "fixture", available_models: [], project_root: "/old",
  });
  dispatchServerMessage({
    type: "info", session_id: "new-session", model: "fixture", available_models: [], project_root: "/new",
  });
  const operation = useStore.getState().operation;
  assert(operation?.kind === "project_sync" && operation.label === "项目已切换" && operation.projectRoot === "/new",
    "project switch records the new authoritative project");
  resetStore();
}

{
  resetStore();
  useStore.getState().setFileTree("/old", []);
  useStore.getState().setOperation({ kind: "git", status: "active", label: "旧项目操作", startedAt: 1, updatedAt: 1 });
  dispatchServerMessage({
    type: "info", session_id: "new-session", model: "fixture", available_models: [], project_root: "/new",
  });
  assert(useStore.getState().fileTreeRoot === "/new"
    && useStore.getState().operation?.kind === "project_sync"
    && useStore.getState().operationHistory.every((item) => item.projectRoot === "/new"),
    "project identity changes clear stale operation state before the new snapshot arrives");
  resetStore();
}

{
  resetStore();
  dispatchServerMessage({
    type: "error", operation: "github_mcp", message: "operation failed", code: "internal", trace_id: "trace-github",
  });
  const state = useStore.getState();
  assert(!state.messages.length, "background errors must not become chat messages");
  const trace = state.traceEntries[state.traceEntries.length - 1];
  assert(trace?.kind === "wire_error" && trace.details.operation === "github_mcp" && trace.details.trace_id === "trace-github",
    "background errors retain operation and trace ID in execution trace");
}

{
  resetStore();
  const store = useStore.getState;
  store().setProjects([{ path: "/native", name: "native", added_at: "", mode: "native" }]);
  store().setFileTree("/native", []);
  store().setShowVmScreen(true);
  dispatchServerMessage({
    type: "error",
    operation: "open_file",
    message: "open failed",
  });
  assert(store().showVmScreen, "failed native file open must keep the VM viewer mounted");
}

/** info + authoritative snapshot so the ordering guard has a session to match. */
function establishSession(): void {
  dispatchServerMessage({
    type: "info",
    model: "fixture-model",
    session_id: "session-1",
    available_models: [{ name: "fixture-model", label: "Fixture" }],
  } satisfies ServerMsg);
  dispatchServerMessage({
    type: "messages_loaded",
    protocol_version: 1,
    session_id: "session-1",
    revision: 1,
    messages: [],
  } satisfies ServerMsg);
}

/** One accepted text-delta event for run r1, sequence 1. */
function beginRun(): void {
  dispatchServerMessage({
    type: "event",
    protocol_version: 1,
    run_id: "run-1",
    session_id: "session-1",
    session_revision: 1,
    sequence: 1,
    event: { kind: "text_delta", text: "hello" },
  } satisfies ServerMsg);
}

function doneFrame(runId: string, sequence: number): Extract<ServerMsg, { type: "done" }> {
  return {
    type: "done",
    protocol_version: 1,
    run_id: runId,
    session_id: "session-1",
    session_revision: 1,
    sequence,
    text: "hello",
    usage: { input_tokens: 1, output_tokens: 1, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 },
    turns: 1,
    stop_reason: "end_turn",
  };
}

function stuckRunFlags(): void {
  const state = useStore.getState();
  state.setAgentRunning(true);
  state.setCompacting(true);
  state.setCancelling(true);
}

function assertRunCleared(context: string): void {
  const state = useStore.getState();
  assert(!state.agentRunning, `${context}: agentRunning must clear`);
  assert(!state.compacting, `${context}: compacting must clear`);
  assert(!state.cancelling, `${context}: cancelling must clear`);
}

// A terminal "done" for a run must always release the composer: the stop
// button shows exactly while `agentRunning || compacting` is set, so a done
// that is accepted must clear compacting too (a pre-fire auto-compact can
// have set it without ever emitting the paired "compacted" event — e.g. the
// run ends before the background compact resolves).
function acceptedDoneClearsStuckFlags(): void {
  resetStore();
  establishSession();
  beginRun();
  stuckRunFlags();
  dispatchServerMessage(doneFrame("run-1", 2));
  assertRunCleared("accepted done");
}

function staleTerminalsLeaveTheComposerAlone(): void {
  resetStore();
  establishSession();
  dispatchServerMessage(doneFrame("finished", 1));
  stuckRunFlags();
  dispatchServerMessage(doneFrame("finished", 1));
  assert(useStore.getState().agentRunning, "duplicate done must not cancel an optimistic run");
  useStore.getState().setCancelling(false);
  beginRun();
  stuckRunFlags();
  const foreign = { ...doneFrame("run-1", 2), session_id: "other" };
  const stale = [foreign, doneFrame("other-run", 2), doneFrame("run-1", 1)];
  for (const frame of stale) {
    dispatchServerMessage(frame);
    dispatchServerMessage({ ...frame, type: "error", message: "old error" });
  }
  const current = useStore.getState();
  assert(current.agentRunning && current.cancelling && current.compacting, "stale terminals must preserve flags");
  assert(current.streamingIdx !== null, "stale terminals must not close the stream");
  assert(current.messages.length === 2, "stale terminals must not add messages");
  for (const operation of ["resume_session", "session_snapshot", "open_file"]) {
    dispatchServerMessage({ type: "error", operation, message: "request failed" });
    assert(useStore.getState().agentRunning, operation + " must not stop a run");
  }
  dispatchServerMessage(doneFrame("run-1", 2));
  assertRunCleared("current run");
  assert(useStore.getState().messages.some(m => m.content === "hello"), "current stream flushed");
}

// A run-scoped error frame must also clear the compacting indicator so the
// composer never stays locked after a failed run.
function runErrorClearsCompacting(): void {
  resetStore();
  establishSession();
  stuckRunFlags();
  dispatchServerMessage({
    type: "error",
    protocol_version: 1,
    run_id: "run-2",
    session_id: "session-1",
    session_revision: 1,
    sequence: 1,
    message: "provider request failed (HTTP 500)",
  } satisfies ServerMsg);
  assertRunCleared("run-scoped error");
}

function runSetupAfterManualCompaction(): void {
  resetStore();
  establishSession();
  useStore.getState().setCompacting(true);
  const meta = { protocol_version: 1, session_id: "session-1", run_id: "compact", session_revision: 1 };
  dispatchServerMessage({ type: "event", ...meta, sequence: 1, event: { kind: "compacting" } });
  dispatchServerMessage({ type: "event", ...meta, sequence: 2, event: { kind: "compacted" } });
  assertRunCleared("manual compaction");
  for (const operation of ["run", "run_lease", "queue_full", "build_model_client", "build_subagent_client"]) {
    useStore.getState().setAgentRunning(true);
    dispatchServerMessage({ type: "error", operation: "session_snapshot", message: "resume failed" });
    assert(useStore.getState().agentRunning, "resume failure must preserve optimistic runs");
    dispatchServerMessage({ type: "error", operation, message: "setup failed" });
    assertRunCleared(operation);
  }
}

function terminalFramesReleaseTheComposer(): void {
  runSetupAfterManualCompaction();
  acceptedDoneClearsStuckFlags();
  staleTerminalsLeaveTheComposerAlone();
  runErrorClearsCompacting();
  console.log("✓ only matching terminal frames release the composer (agentRunning / compacting / cancelling)");
}

function usageCountsEachRunOnce(): void {
  resetStore();
  establishSession();
  const usage = (n: number) => ({
    input_tokens: n, output_tokens: n, cache_read_input_tokens: n, cache_creation_input_tokens: n,
  });
  for (const revision of [2, 3]) {
    dispatchServerMessage({
      type: "messages_loaded", protocol_version: 1, session_id: "session-1",
      revision, messages: [], cumulative_usage: usage(revision * 50),
    });
  }
  const check = (expected: number) => {
    const s = useStore.getState();
    assert([s.inputTokens, s.outputTokens, s.cacheReadTokens, s.cacheWriteTokens].every(n => n === expected),
      `expected totals ${expected}, got input ${s.inputTokens}`);
  };
  check(150);
  for (const sequence of [1, 2]) {
    dispatchServerMessage({
      type: "event", protocol_version: 1, run_id: "run-1", session_id: "session-1",
      session_revision: 3, sequence,
      event: { kind: "usage_updated", total: usage(sequence) },
    });
    check(150 + sequence);
  }
  dispatchServerMessage({ ...doneFrame("run-1", 3), session_revision: 3, usage: usage(2) });
  check(152);
  dispatchServerMessage({ ...doneFrame("run-2", 1), session_revision: 3, usage: usage(3) });
  check(155);
  const meta = { protocol_version: 1, session_id: "session-1", run_id: "run-3", session_revision: 3 };
  dispatchServerMessage({ type: "event", ...meta, sequence: 1, event: { kind: "usage_updated", total: usage(9) } });
  check(164);
  dispatchServerMessage({ type: "error", ...meta, sequence: 2, message: "failed" });
  check(155);
  console.log("✓ snapshots, live updates and final usage count each completed run once");
}

usageCountsEachRunOnce();
terminalFramesReleaseTheComposer();


{
  resetStore();
  establishSession();
  const attached = { type: "run_attached", session_id: "session-1", run_id: "run-1",
    prompt: "resume me", truncated: false } as const;
  dispatchServerMessage({ ...attached, session_id: "another" });
  assert(!useStore.getState().agentRunning, "ignore attachment for another session");
  dispatchServerMessage(attached);
  dispatchServerMessage(attached);
  assert(useStore.getState().messages.filter(m => m.content === "resume me").length === 1,
    "one prompt even on repeated attachment");
  assert(useStore.getState().activeRunId === "run-1" && useStore.getState().agentRunning,
    "attached run is cancellable before its next delta");
  dispatchServerMessage({ type: "permission_required", request_id: "p", tool_name: "Write", message: "write", input: {} });
  dispatchServerMessage({ type: "question_required", request_id: "q", prompt: "answer", options: [] });
  dispatchServerMessage({ type: "prompt_resolved", request_id: "p" });
  assert(!useStore.getState().pendingPermission && useStore.getState().pendingQuestions.length === 1,
    "remote permission decision preserves unrelated questions");
  dispatchServerMessage({ type: "prompt_resolved", request_id: "q" });
  assert(!useStore.getState().pendingQuestions.length, "remote answer dismisses local question");
  dispatchServerMessage(doneFrame("run-1", 1));
  assert(!useStore.getState().agentRunning, "attached run releases composer on completion");
}

// PR-B regression: a run_queued frame (server-side bounded FIFO accepted a
// busy-session submission) must surface as a system note without touching
// the running/compacting/cancelling flags of the active run.
function runQueuedSurfacesWithoutDisturbingActiveRun(): void {
  resetStore();
  establishSession();
  beginRun();
  stuckRunFlags();
  dispatchServerMessage({ type: "run_queued", session_id: "s", position: 3 });
  const state = useStore.getState();
  const note = state.messages[state.messages.length - 1];
  assert(note?.role === "system", "queued note is a system message");
  assert((note?.content ?? "").includes("position 3"), "note carries the queue position");
  assert(state.agentRunning === true, "run_queued must not release the active run");
  assert(state.compacting === true, "run_queued must not clear compacting");
  // No terminal frame ends this scenario, so drain the module-level delta
  // buffer explicitly — beginRun's "hello" would otherwise flush into the
  // next test's streaming message.
  discardPendingDeltas();
  console.log("✓ run_queued surfaces a position note without releasing the active run");
}

runQueuedSurfacesWithoutDisturbingActiveRun();

/** F2/F4 regression: token_budget_breakdown populates xrayBudget, and
 *  usage_updated overwrites (not accumulates) the four token totals. */
function xrayAndUsageRealTime(): void {
  resetStore();
  establishSession();
  dispatchServerMessage({
    type: "event",
    protocol_version: 1,
    run_id: "run-x",
    session_id: "session-1",
    session_revision: 1,
    sequence: 1,
    event: {
      kind: "token_budget_breakdown",
      chars_per_token: 4,
      estimated_tokens: 30,
      system_chars: 80,
      tools_chars: 30,
      messages_chars: 10,
      system: [{ name: "base_prompt", chars: 80, estimated_tokens: 20 }],
      tools: [{ name: "builtin:read", chars: 30, estimated_tokens: 8 }],
      messages: [{ name: "history", chars: 10, estimated_tokens: 2 }],
    },
  } satisfies ServerMsg);
  const xray = useStore.getState().xrayBudget;
  assert(xray !== null && xray.kind === "token_budget_breakdown", "xrayBudget captures the breakdown");
  assert(Array.isArray(xray.system) && xray.system.length === 1, "xrayBudget keeps verbatim arrays");

  dispatchServerMessage({
    type: "event", protocol_version: 1, run_id: "run-x", session_id: "session-1",
    session_revision: 1, sequence: 2,
    event: { ...xray, estimated_tokens: 53, messages_chars: 102,
      system: [{ name: "provider_request_system", chars: 80, estimated_tokens: 20 }] },
  });
  const updated = useStore.getState().xrayBudget;
  assert(updated?.estimated_tokens === 53 && updated.system?.[0].name === "base_prompt",
    "provider payload updates counts without losing matching system details");
  useStore.getState().clearTrace();
  assert(useStore.getState().xrayBudget === null, "clearing trace also resets the budget");
  // usage_updated: cumulative total overwrites the counters.
  dispatchServerMessage({
    type: "event",
    protocol_version: 1,
    run_id: "run-x",
    session_id: "session-1",
    session_revision: 1,
    sequence: 3,
    event: {
      kind: "usage_updated",
      turn: 1,
      turn_usage: { input_tokens: 5, output_tokens: 5 },
      total: {
        input_tokens: 100, output_tokens: 200,
        cache_read_input_tokens: 50, cache_creation_input_tokens: 25,
      },
    },
  } satisfies ServerMsg);
  const st = useStore.getState();
  assert(st.inputTokens === 100, "usage_updated sets input total");
  assert(st.outputTokens === 200, "usage_updated sets output total");
  assert(st.cacheReadTokens === 50, "usage_updated sets cache read");
  assert(st.cacheWriteTokens === 25, "usage_updated sets cache write");

  // A second usage_updated must overwrite, not double.
  dispatchServerMessage({
    type: "event",
    protocol_version: 1,
    run_id: "run-x",
    session_id: "session-1",
    session_revision: 1,
    sequence: 4,
    event: {
      kind: "usage_updated",
      turn: 2,
      turn_usage: { input_tokens: 5, output_tokens: 5 },
      total: { input_tokens: 105, output_tokens: 205, cache_read_input_tokens: 55, cache_creation_input_tokens: 30 },
    },
  } satisfies ServerMsg);
  assert(useStore.getState().inputTokens === 105, "usage_updated overwrites (no double count)");
  console.log("✓ x-ray data + usage totals update in real time");
}

xrayAndUsageRealTime();

/** Tail-windowed restore + load_older paging invariants. */
function historyPaging(): void {
  resetStore();
  establishSession();
  // Restore a 600-message session as a 50-message tail window.
  dispatchServerMessage({
    type: "messages_loaded",
    protocol_version: 1,
    session_id: "session-1",
    revision: 2,
    messages: [{ role: "user", content: "recent" }],
    total: 600,
  } satisfies ServerMsg);
  let state = useStore.getState();
  assert(state.historyTotal === 600, "historyTotal set from snapshot total");
  assert(state.historyOlderRemaining === 599, "older remaining = total - window");
  assert(state.messages.length === 1, "tail window holds only the sent messages");

  // load_older sends before = window start (= remaining count).
  const sent: unknown[] = [];
  state.requestOlderHistory((msg) => sent.push(msg));
  assert(useStore.getState().historyLoading, "load in flight flag set");
  const req = sent[0] as { type: string; before?: number; limit?: number };
  assert(req.type === "load_older" && req.before === 599, `before = remaining (599), got ${req.before}`);
  assert(req.limit === 100, "default page size 100");

  // Page arrives: prepend + advance the boundary.
  dispatchServerMessage({
    type: "history_page",
    protocol_version: 1,
    session_id: "session-1",
    revision: 2,
    messages: [{ role: "user", content: "older" }],
    remaining: 499,
  } satisfies ServerMsg);
  state = useStore.getState();
  assert(!state.historyLoading, "loading cleared on page");
  assert(state.messages.length === 2, "page prepended");
  assert(state.messages[0].content === "older", "older message comes first");
  assert(state.historyOlderRemaining === 499, "boundary advanced to page start");

  // Cross-session pages are dropped.
  dispatchServerMessage({
    type: "history_page",
    protocol_version: 1,
    session_id: "other-session",
    revision: 9,
    messages: [{ role: "user", content: "stale" }],
    remaining: 0,
  } satisfies ServerMsg);
  assert(useStore.getState().messages.length === 2, "stale page dropped");

  // Exhausted: no request when nothing remains.
  const sent2: unknown[] = [];
  useStore.setState({ historyOlderRemaining: 0 });
  useStore.getState().requestOlderHistory((msg) => sent2.push(msg));
  assert(sent2.length === 0, "no load_older when exhausted");
  console.log("✓ tail-window restore + load_older paging invariants");
}

historyPaging();

/** Streaming deltas coalesce per frame but preserve text/thinking order. */
function deltaCoalescing(): void {
  resetStore();
  establishSession();
  const state = useStore.getState();
  state.setAgentRunning(true);
  const ev = (kind: string, text: string, seq: number): ServerMsg => ({
    type: "event",
    protocol_version: 1,
    run_id: "run-1",
    session_id: "session-1",
    session_revision: 1,
    sequence: seq,
    event: { kind, text } as never,
  });
  // Three text deltas + two thinking deltas interleaved.
  dispatchServerMessage(ev("text_delta", "a", 1));
  dispatchServerMessage(ev("text_delta", "b", 2));
  dispatchServerMessage(ev("thinking_delta", "t1", 3));
  dispatchServerMessage(ev("thinking_delta", "t2", 4));
  dispatchServerMessage(ev("text_delta", "c", 5));
  // rAF is unavailable in Node: the scheduler falls back to setTimeout(16).
  // Ordering guard: nothing flushed yet is fine; wait a tick and assert.
  setTimeout(() => {
    const st = useStore.getState();
    const streaming = st.messages[st.streamingIdx ?? -1];
    assert(!!streaming, "streaming message exists after flush");
    assert(streaming?.content === "abc", `text coalesced in order, got "${streaming?.content}"`);
    assert(streaming?.thinking === "t1t2", `thinking coalesced, got "${streaming?.thinking}"`);
    console.log("✓ streaming deltas coalesce per frame with order preserved");
    stopClearsBufferAndIgnoresStreamingDeltas();
  }, 40);
}

deltaCoalescing();

function stopClearsBufferAndIgnoresStreamingDeltas(): void {
  resetStore();
  establishSession();
  const state = useStore.getState();
  state.setAgentRunning(true);
  const ev = (kind: string, text: string, seq: number): ServerMsg => ({
    type: "event",
    protocol_version: 1,
    run_id: "run-1",
    session_id: "session-1",
    session_revision: 1,
    sequence: seq,
    event: { kind, text } as never,
  });
  dispatchServerMessage(ev("thinking_delta", "kept", 1));
  dispatchServerMessage(ev("text_delta", "kept-text", 2));
  setTimeout(() => {
    const flushed = useStore.getState();
    const flushedMsg = flushed.messages[flushed.streamingIdx ?? -1];
    assert(flushedMsg?.thinking === "kept", `pre-stop thinking stayed, got "${flushedMsg?.thinking}"`);
    assert(flushedMsg?.content === "kept-text", `pre-stop text stayed, got "${flushedMsg?.content}"`);
    dispatchServerMessage(ev("thinking_delta", "buffered", 3));
    dispatchServerMessage(ev("text_delta", "buffered-text", 4));
    useStore.getState().setCancelling(true);
    discardPendingDeltas();
    dispatchServerMessage(ev("thinking_delta", "late-think", 5));
    dispatchServerMessage(ev("text_delta", "late-text", 6));
    setTimeout(() => {
      const st = useStore.getState();
      const streaming = st.messages[st.streamingIdx ?? -1];
      assert(streaming?.thinking === "kept", `buffer and late thinking dropped, got "${streaming?.thinking}"`);
      assert(streaming?.content === "kept-text", `buffer and late text dropped, got "${streaming?.content}"`);
      console.log("✓ stop clears the delta buffer and ignores later streaming deltas");
    }, 40);
  }, 40);
}

{
  assert(sddCommand("写一份 SDD 方案") === null && sddCommand("/sddx") === null, "ordinary chat is unchanged");
  assert(sddCommand("/sdd new 全文搜索")?.title === "全文搜索", "title prefilled");
  assert(sddCommand("查看需求进度")?.init === undefined, "read-only natural language status");
  assert(sddCommand("新建需求：全文搜索")?.title === "全文搜索", "natural language creation");
  assert(!!sddCommand("/sdd resume")?.resume && sddCommand("/sdd plan")?.doc === "tasks", "SDD navigation");
  assert(!!sddCommand("/sdd approve")?.error, "chat cannot approve a spec directly");
  const view: SddView = { enabled: true, version: "v", active: "F001",
    items: [{id: "F001", title:"全文搜索", stage:"implementing", done:1, total:3}],
    docs: {spec:"PRIVATE DOCUMENT", design:"", tasks:"", acceptance:""} };
  const prompt = sddPrompt(view);
  assert(prompt.includes("1/3") && prompt.includes("全文搜索") && prompt.includes("specs/F001/") &&
    !prompt.includes(view.docs.spec), "resume only includes active metadata");
  assert(!sddPrompt({...view, enabled: false}), "disabled flow has no resume prompt");
}

import { checkProgress, collectTools, executionPrompt, record, type Evidence } from "./sddDelivery.ts";
{
  const view: SddView = {
    active: "F001", enabled: true, version: "1",
    items: [{id:"F001", title:"test", stage:"implementing", total:2, done:0}],
    docs: {tasks:"- [ ] first\n- [ ] second", spec:"AC1: sum", design:"", acceptance:"prior"},
    criteria: [{id:"AC1", text:"sum", passed:false}],
  };
  const prompt = executionPrompt(view, "all");
  assert(prompt.includes("first") && !prompt.includes("second"), "only expose current task");
  checkProgress(view, {...view, docs: {...view.docs, tasks:"- [x] first\n- [ ] second"}});
  for (const tasks of [view.docs.tasks, "- [x] first\n- [x] second", "- [ ] first\n- [x] second"]) {
    let rejected = false;
    try { checkProgress(view, {...view, docs: {...view.docs, tasks}}); } catch { rejected = true; }
    assert(rejected, "halt on missing or out-of-order progress");
  }
  const base: Evidence = {run:"run", tests:[], failed:false, inspected:false, summary:"AC1: PASS ok\nSDD_PASS"};
  assert(!record(view, "verify", base).pass && !record(view, "review", base).pass, "no tool evidence");
  for (const [command, preview, pass] of [
    ["test && echo SDD_TEST_OK", "[vm] SDD_TEST_OK", true],
    ["test && echo SDD_TEST_OK", "SDD_TEST_OK\n[exit 1]", false],
    ["test && echo SDD_TEST_OK", "SDD_TEST_OK\n[exit code: 1]", false],
    ["echo SDD_TEST_OK", "SDD_TEST_OK", false],
    ["test && echo SDD_TEST_OK", "unmarked", false],
  ] as const) {
    const result = {...base, tests:[]};
    const observe = collectTools(result);
    observe({kind:"tool_use_start", name:"Bash", input:{command}, id:"a"});
    observe({kind:"tool_result", id:"a", ok:true, preview});
    const saved = record(view, "verify", result);
    assert(saved.pass === pass && saved.text.startsWith("prior"), "preserve records and check exit status");
    const invalid = record(view, "verify", {...result, summary:"## SDD 验收 · 通过\nAC2: PASS ok\nSDD_PASS"});
    assert(!invalid.pass && !invalid.text.includes("## SDD 验收 · 通过"), "no forged headers or missing AC");
  }
}
