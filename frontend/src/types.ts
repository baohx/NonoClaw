// Type definitions matching the Rust wire protocol.
// Keep in sync with `rust/crates/cli/src/serve_http.rs`.

// ── Server → Browser messages ─────────────────────────────────────────────

/** Structured task mutation from TodoWrite or Task*. */
export type TaskStatus = "pending" | "in_progress" | "completed";
export interface TaskSnapshot {
  id: string;
  subject: string;
  status: TaskStatus;
  active_form?: string;
  owner?: string;
  blocks?: string[];
  blocked_by?: string[];
}
export interface TaskChange {
  scope: string;
  source: "todo_write" | "task_create" | "task_update";
  change: "replaced" | "created" | "updated";
  tasks: TaskSnapshot[];
}

export interface TokenBudgetComponent {
  name: string;
  chars: number;
  estimated_tokens: number;
}

/** Engine event (streamed per-turn). */
export interface EngineEvent {
  kind:
    | "text_delta" | "tool_use_start" | "tool_result" | "assistant_done"
    | "thinking_delta"
    | "compacted" | "compacting" | "model_info" | "skill_activated"
    | "session_repair" | "task_changed" | "run_started" | "context_prepared"
    | "token_budget_breakdown" | "model_request_started" | "model_resolved" | "provider_diagnostic"
    | "stream_state_changed" | "thinking_state" | "retry_scheduled"
    | "tool_queued" | "tool_validation" | "permission_requested"
    | "permission_resolved" | "tool_execution_started" | "tool_execution_finished"
    | "tool_result_normalized" | "hook_started" | "hook_finished"
    | "subagent_started" | "subagent_finished" | "background_task_changed"
    | "compaction_started" | "recovery_applied" | "extension_diagnostic"
    | "mcp_diagnostic" | "config_diagnostic" | "usage_updated"
    | "cancellation_requested" | "run_error" | "run_finished"
    | "subagent_event";
  text?: string;
  id?: string;
  name?: string;
  input?: unknown;
  ok?: boolean;
  preview?: string;
  execution_location?: "vm" | "host" | "blocked" | "fallback";
  removed?: number;
  kept?: number;
  tokens_before?: number;
  tokens_after?: number;
  /** Real model the API reported (model_info only), e.g. "deepseek-chat". */
  model?: string;
  /** Canonical task mutation (task_changed only). */
  change?: TaskChange;
  /** Skill activation provenance (skill_activated only). */
  reason?: string;
  source?: string;
  version?: string | null;
  requested_model?: string;
  actual_model?: string;
  provider?: string;
  turn?: number;
  max_turns?: number;
  max_budget_usd?: number | null;
  estimated_tokens?: number;
  chars_per_token?: number;
  system_chars?: number;
  tools_chars?: number;
  messages_chars?: number;
  system?: TokenBudgetComponent[];
  tools?: TokenBudgetComponent[];
  messages?: TokenBudgetComponent[];
  context_window?: number | null;
  tool_count?: number;
  skill_count?: number;
  status?: string;
  state?: string;
  active?: boolean;
  category?: string;
  detail?: string;
  attempt?: number;
  delay_ms?: number;
  operation?: string;
  tool_use_id?: string;
  tool_name?: string;
  index?: number | null;
  waiting_on?: string;
  decision?: string;
  elapsed_ms?: number;
  read_only?: boolean | null;
  destructive?: boolean | null;
  original_chars?: number;
  visible_chars?: number;
  truncated?: boolean;
  local_reference?: string | null;
  hook_type?: string;
  action?: string;
  matcher?: string;
  description?: string;
  task_id?: string;
  exit_code?: number | null;
  automatic?: boolean;
  messages_before?: number;
  items_affected?: number;
  diagnostic?: Record<string, unknown>;
  repair?: Record<string, unknown>;
  server?: string;
  severity?: string;
  code?: string;
  field?: string | null;
  message?: string;
  suggestion?: string;
  turn_usage?: Record<string, unknown>;
  total?: Record<string, unknown>;
  usage?: Record<string, unknown>;
  duration_ms?: number;
  turns?: number;
  retryable?: boolean;
  /** Scoped child-run metadata (subagent_event only). The enclosing run wire
   * metadata continues to belong exclusively to the parent run. */
  subagent_id?: string;
  parent_tool_use_id?: string;
  profile?: string | null;
  child_sequence?: number;
  event?: EngineEvent;
}

/** A child EngineEvent scoped to one Agent/Coordinator tool invocation. */
export interface ScopedSubagentEvent extends EngineEvent {
  kind: "subagent_event";
  subagent_id: string;
  parent_tool_use_id: string;
  description: string;
  profile?: string | null;
  /** Coordinator child position; null/absent for a direct Agent call. */
  index?: number | null;
  child_sequence: number;
  event: EngineEvent;
}

export type SubagentRunStatus =
  | "running"
  | "waiting_permission"
  | "succeeded"
  | "failed"
  | "cancelled"
  | "interrupted";

export interface SubagentTool {
  id: string;
  name: string;
  input?: unknown;
  result: string;
  ok?: boolean;
  status: string;
  permission?: string;
  truncated: boolean;
}

export interface SubagentRun {
  id: string;
  parentToolUseId: string;
  description: string;
  profile?: string;
  index: number;
  childSequence: number;
  status: SubagentRunStatus;
  output: string;
  outputTruncated: boolean;
  segmentCount: number;
  toolsById: Record<string, SubagentTool>;
  toolOrder: string[];
}

/** Versioned ordering metadata added in protocol v1. Optional fields preserve
 * compatibility with servers that still emit the original unversioned tags. */
export interface RunWireMeta {
  protocol_version?: number;
  event_id?: string;
  run_id?: string;
  parent_run_id?: string;
  session_id?: string;
  session_revision?: number;
  sequence?: number;
  timestamp_ms?: number;
}

export interface PermissionRequired {
  type: "permission_required";
  request_id: string;
  tool_name: string;
  message: string;
  input: unknown;
}

export interface QuestionRequired {
  type: "question_required";
  request_id: string;
  prompt: string;
  options: string[];
  context?: string | null;
  urgency?: string | null;
  format?: string | null;
}

export interface DoneResult extends RunWireMeta {
  type: "done";
  text: string;
  usage: { input_tokens: number; output_tokens: number; cache_read_input_tokens: number; cache_creation_input_tokens: number };
  turns: number;
  stop_reason: string | null;
}

export interface ErrorMsg extends RunWireMeta {
  type: "error";
  message: string;
  code?: "authentication" | "payload_too_large" | "unsupported_format" | "invalid_request" | "path_denied" | "not_found" | "configuration" | "provider_unavailable" | "storage" | "cancelled" | "internal";
  retryable?: boolean;
  operation?: string;
  trace_id?: string;
  safe_details?: Record<string, unknown>;
}

export interface ModelInfo { default?: boolean; name: string; label: string; context_window?: number; /** Effort levels offered for this model; absent → no effort selector. */ reasoning_efforts?: string[]; }

export type HarnessMode = "lean" | "ultra" | "full";

export type OperationStatus = "active" | "waiting" | "cancelling" | "success" | "failure" | "info";
export interface OperationState {
  id: string;
  kind: "run" | "tool" | "project_sync" | "vm" | "git";
  status: OperationStatus;
  label: string;
  detail?: string;
  runId?: string;
  toolName?: string;
  executionLocation?: string;
  projectRoot?: string;
  sessionId?: string;
  startedAt: number;
  updatedAt: number;
}
export type OperationInput = Omit<OperationState, "id"> & { id?: string };
export interface OperationWire {
  id: string;
  project_root: string;
  session_id?: string;
  kind: OperationState["kind"];
  status: OperationState["status"];
  label: string;
  detail?: string;
  started_at_ms: number;
  updated_at_ms: number;
  retry_key?: string;
  retryable: boolean;
}

export interface InfoMsg {
  harness_mode?: HarnessMode | "minimal";
  project_root?: string;
  type: "info";
  model: string;
  session_id: string;
  /** Auth token for QR-code remote access. */
  auth_token?: string;
  available_models: ModelInfo[];
  /** Mirrors the server's localHistoryRedaction setting; false disables the
   * browser-side sanitizer along with the server-side history redaction. */
  redact_history?: boolean;
}

/** The server parked this run because its session was busy; it dispatches
 * automatically once the active run finishes. `position` is 1-based and a
 * snapshot — later entries may dispatch before this frame is even drawn. */
export interface RunQueuedMsg {
  type: "run_queued";
  session_id: string;
  position: number;
}

export interface EventMsg extends RunWireMeta {
  type: "event";
  event: EngineEvent;
}

export interface SessionInfoWire {
  id: string;
  started: string | null;
  message_count: number;
  summary: string;
  /** Custom title (optional, newer servers). */
  title?: string;
  /** Metadata tag; forks carry "fork:<sid>#<index>" lineage. */
  tag?: string | null;
}

export interface SessionListMsg {
  type: "session_list";
  sessions: SessionInfoWire[];
}

export interface MessagesLoadedMsg {
  type: "messages_loaded";
  protocol_version?: number;
  session_id?: string;
  /** Canonical SessionSnapshot.revision. */
  revision?: number;
  timestamp_ms?: number;
  /** Each entry is a serialized engine Message ({role, content}). Tail-windowed:
   * may hold fewer than `total` messages when restoring a long session. */
  messages: unknown[];
  /** Full original transcript for display only. It never enters the next model request. */
  display_messages?: unknown[];
  /** Cumulative token usage from all completed runs (restores the in/out display). */
  cumulative_usage?: { input_tokens?: number; output_tokens?: number; cache_read_input_tokens?: number; cache_creation_input_tokens?: number };
  /** Total persisted messages in the session (≥ messages.length). When larger,
   * older history is available via `load_older` paging. */
  total?: number;
  /** Persisted timing traces (one batch per completed run). Each event is a
   * serialized engine EventEnvelope (same shape as live `event` frames), so
   * replayed ledgers rebuild step windows from precise timestamps instead of
   * inferring from message commit times. Absent for legacy sessions. */
  traces?: TraceBatchWire[];
}

/** One run's persisted trace batch (session JSONL `trace` entries). */
export interface TraceBatchWire {
  /** Absent on legacy timing-only batches (interpreted as schema v1). */
  schema_version?: number;
  run_id: string;
  events: TraceEventEnvelopeWire[];
}

/** A serialized EventEnvelope as persisted in the session JSONL — the same
 * fields a live `event` frame carries (minus the type tag), so spreading it
 * into an EventMsg rebuilds the live shape. */
export interface TraceEventEnvelopeWire extends RunWireMeta {
  event: EngineEvent;
}

export interface HistoryPageMsg {
  type: "history_page";
  protocol_version?: number;
  session_id?: string;
  revision?: number;
  timestamp_ms?: number;
  /** Older messages, ascending; prepend before the current window. */
  messages: unknown[];
  /** Messages older than this page (0 = start reached). */
  remaining?: number;
}

/** One node of the flattened project file tree. */
export interface FileEntry {
  /** Path relative to cwd, forward slashes. */
  path: string;
  /** Display name (final segment). */
  name: string;
  is_dir: boolean;
  /** Indentation depth (0 = direct child of cwd). */
  depth: number;
}

export interface FileTreeMsg {
  type: "file_tree";
  root: string;
  entries: FileEntry[];
}

export interface FileTreeExpandedMsg {
  type: "file_tree_expanded";
  root: string;
  path: string;
  entries: FileEntry[];
}

export interface WorkspaceReadyMsg {
  type: "workspace_ready";
  root: string;
  model: string;
}

/** First user prompt of one run within a session (for the rail browser). */
export interface SessionRunPrompt {
  preview: string;
  message_index: number;
  timestamp_ms?: number | null;
}

export interface SessionPromptsMsg {
  type: "session_prompts";
  session_id: string;
  prompts: SessionRunPrompt[];
}

// ── Project context (Insight rail + Git pane) ──────────────────────────────

export interface ToolInfo {
  name: string;
  description: string;
  kind: "builtin" | "mcp";
  mcp_server: string | null;
  read_only: boolean;
  aliases: string[];
  prompt_preview: string;
  /** JSON Schema (object) describing the tool's input parameters. */
  input_schema: Record<string, unknown>;
  schema_loaded?: boolean;
}
export interface McpServerInfo {
  name: string;
  command: string;
  config_source: string | null;
  connected: boolean;
  tool_count: number;
}
export interface SkillInfo {
  name: string;
  description: string;
  source: string;
  /** Full markdown body (injected as append_system_prompt when /skill-name is used). */
  body: string;
}
export interface PluginInfo {
  name: string;
  dir: string;
  skill_count: number;
}
export interface ExtensionDescriptor {
  kind: "skill" | "profile" | "plugin" | "mcp";
  name: string;
  source: string;
  source_kind: "bundled" | "user" | "project" | "plugin" | "explicit" | "dynamic";
  precedence: number;
  version: string | null;
  status: "active" | "pending" | "shadowed" | "failed" | "disconnected";
  shadowed_by?: string;
  detail?: string;
}
export interface ExtensionDiagnostic {
  severity: "warning" | "error";
  code: string;
  kind: ExtensionDescriptor["kind"];
  name: string | null;
  source: string | null;
  message: string;
  suggestion: string;
}
export interface HookEntry {
  hook_type: string;
  matcher: string;
  command: string;
}
export interface ReferenceItem {
  name: string;
  description: string;
  /** "argument" for CLI operands/options, "environment" for runtime variables. */
  kind?: string;
  /** Clap help heading; absent when connected to an older backend. */
  group?: string;
  default_values?: string[];
  possible_values?: string[];
  repeatable?: boolean;
  value_delimiter?: string | null;
  safety?: string | null;
  advanced?: boolean;
}
export interface ConfigFieldReference {
  name: string;
  description: string;
}
export interface ConfigDiagnosticInfo {
  severity: "warning" | "error";
  code: string;
  message: string;
  field: string | null;
  source: string | null;
  related_source: string | null;
  suggestion: string;
}
export interface PathLayer {
  label: string;
  path: string;
  exists: boolean;
}
export interface CommitInfo {
  sha: string;
  author: string;
  date: string;
  subject: string;
}
export interface GitPublishPreview {
  state: "create" | "empty" | "existing";
  owner: string;
  name: string;
  visibility: "private" | "public" | null;
  commits: number;
  files: string[];
  fileCount: number;
  editable: boolean;
  repoId: number | null;
}

export type GitAction =
  | { kind: "advanced"; version: string; op: string; args?: Record<string, unknown> }
  | { kind: "inspect" | "align" | "alignment_status" }
  | { kind: "fetch"; version: string; remote: string; remoteName?: string; background?: boolean }
  | { kind: "incoming"; source: "remote" | "changes" | "commits" | "rollback"; remote?: string; version: string; expected: string }
  | { kind: "switch" | "create" | "track" | "advance"; version: string; target: string }
  | { kind: "merge"; version: string; target: string; name: string; email: string }
  | { kind: "connect"; version: string; remote: string; name?: string; provider?: "github" | "gitlab" | "cursor" | "generic" }
  | { kind: "stage" | "unstage"; version: string; paths: string[] }
  | { kind: "commit"; partial?: boolean; version: string; message: string; name: string; email: string }
  | { kind: "push"; version: string; remote: string; remoteName?: string; branch: string; sha: string }
  | { kind: "publish_preview"; version: string; name: string }
  | { kind: "publish"; version: string; owner: string; name: string; description: string; private: boolean;
      branch: string; sha: string; mode: GitPublishPreview["state"]; repoId: number | null }
  | { kind: "import"; preview?: boolean; expected?: string; source: string; branch: string; remote: string }
  | { kind: "init"; branch: string; remote: string };

export interface GitView {
  extra?: Record<string, unknown> & {
    hostAlignment?: { branch: string; head: string; ok: boolean; message: string };
    cursorOrigin?: boolean;
    githubRemote?: { name: string; url: string };
    githubMissing?: boolean;
    canPublish?: boolean;
    publish?: GitPublishPreview;
    githubApp?: { repository: string; pushBranch: string | null } | null;
    gitlab?: { repo: string; items?: GitPullRequest[]; page: number; mr?: GitPullRequest; body?: string; files?: number; additions?: number; deletions?: number };
  };
  refs: Record<string, string>;
  distance: [number, number] | null;
  version: string;
  branch: string;
  trackingRemote?: string;
  head: string;
  remote: string;
  remotes?: { name: string; url: string; pushUrl: string; provider: "github" | "gitlab" | "cursor" | "generic" | "unknown"; auth?: string; valid: boolean }[];
  files: { path: string; x: string; y: string }[];
  name: string;
  email: string;
}

export interface GitPullRequest {
  number: number; title: string; author: string; head: string; base: string;
  sha: string; baseSha: string; draft: boolean; state: string; webUrl?: string;
}

export interface GitResult {
  type: "git_result";
  preview?: string;
  cwd: string;
  ok: boolean;
  message: string;
  view: GitView | null;
}

export interface GitInfo {
  source: "vm" | "host";
  state: "ready" | "unavailable" | "no_repo";
  upstream: string | null;
  head: string | null;
  branch: string | null;
  ahead: number;
  behind: number;
  staged: number;
  modified: number;
  untracked: number;
  conflicts: number;
  is_empty: boolean;
  recent_commits: CommitInfo[];
  user: string | null;
}

/** Canonical project execution state. The UI uses this as the single source
 * of truth for where files, Git, and VM work actually live. */
export interface ProjectRuntimeState {
  execution_mode: ProjectMode | "shared";
  workspace_authority: "host" | "vm" | "cloud";
  git_authority: "host" | "vm" | "cloud";
  workspace_root: string;
  git_source: "host" | "vm";
  vm_status: "not_required" | "stopped" | "starting" | "running" | "stopping" | "unknown";
  vm_backend: "qemu" | "firecracker" | null;
  vm_instance: string | null;
  vm_ready: boolean;
}
export interface RuntimeExecutableProbe {
  name: string;
  status: "checking" | "available" | "missing" | "invalid" | "version mismatch";
  path: string | null;
  version: string | null;
  expected_version: string | null;
  resolution_source: string;
  diagnostic: string | null;
  suggestion: string | null;
}
export interface RuntimeProbeReport {
  fingerprint: string;
  completed_at_ms: number;
  timeout_ms: number;
  output_limit_bytes: number;
  entries: RuntimeExecutableProbe[];
  python_venv: {
    status: "available" | "missing" | "invalid";
    python_path: string | null;
    required: boolean;
    suggestion: string | null;
  };
  /** Probe result for the MarkItDown CLI
   *  (https://github.com/microsoft/markitdown), used to convert
   *  office documents, HTML, EPUB, and other formats to structured
   *  Markdown for LLM consumption. */
  markitdown: {
    status: "available" | "missing" | "invalid";
    path: string | null;
    version: string | null;
    suggestion: string | null;
  };
}
export interface RuntimeBudget {
  auto: boolean; model: string; mode: string; profile: string; disclosure: string;
  summaryOutput: number; output: number; charsPerToken: number;
  prefire: number; history: number; historyPrefire: number; limits: Record<string, number>;
  micro: number; recent: number; aging: number; prune: number; keep: number;
}

export interface ProjectInfo {
  runtime_budget?: RuntimeBudget;
  wiki_pages?: number;
  cwd: string;
  model: string;
  tools: ToolInfo[];
  mcp_servers: McpServerInfo[];
  skills: SkillInfo[];
  plugins: PluginInfo[];
  extensions: ExtensionDescriptor[];
  extension_diagnostics: ExtensionDiagnostic[];
  hooks: HookEntry[];
  /** Mneme memory facts, importance desc. */
  facts: FactInfo[];
  /** Active (non-done) beads, priority desc. */
  beads: BeadInfo[];
  docs: PathLayer[];
  settings: PathLayer[];
  /** Generated from the executable's Clap command definition. */
  cli_reference: ReferenceItem[];
  /** Shared top-level settings metadata used by server diagnostics. */
  config_reference: ConfigFieldReference[];
  config_diagnostics: ConfigDiagnosticInfo[];
  system: RuntimeProbeReport;
  /** Configured model context window (tokens), if set. */
  context_window: number | null;
  /** Effective auto-compact threshold (tokens). */
  compact_threshold: number;
  /** Public URL for QR-code mobile access, if set via --public-url. */
  public_url: string | null;
  git: GitInfo | null;
  /** API balances for configured billing providers. */
  provider_balances: ProviderBalance[];
  /** Model name → billing provider key (only models with configured billing). */
  model_providers: ModelProviderMapping[];
  /** Video (Seedance) tasks currently queued/running/downloading. */
  video_tasks_in_flight: number;
  /** Current proxy decision. Not a settings editor. */
  proxy: ProxyStatus;
  /** Authoritative execution/workspace/Git state for the active project. */
  runtime: ProjectRuntimeState;
}

export interface ProxyStatus {
  /** `auto`, `on`, or `off`. */
  mode: string;
  /** Whether the selected route uses a proxy. */
  active: boolean;
  /** `none`, `skipped`, `ok`, `failed`, `blocked`, or `invalid`. */
  probe: string;
  /** host:port only. Never includes userinfo. */
  endpoint: string | null;
  message: string;
}

export interface ProviderBalance {
  provider: string;
  summary: string;
  ok: boolean;
  error?: string;
}

export interface FactInfo {
  name: string;
  title: string;
  fact_type: string;
  importance: number;
  confidence: number;
  path: string;
}

export interface BeadInfo {
  id: string;
  title: string;
  status: string;
  priority: number;
  path: string;
}

export interface ModelProviderMapping {
  model: string;
  provider: string;
}
export interface ProjectInfoMsg {
  type: "project_info";
  info: ProjectInfo;
}

export interface SystemProbeMsg {
  type: "system_probe";
  system: RuntimeProbeReport;
}

export interface GitShowRequest {
  type: "git_show";
  sha: string;
}

export interface SessionPromptsRequest {
  type: "session_prompts";
  session_id: string;
}

export interface LoadOlderRequest {
  type: "load_older";
  session_id: string;
  /** Page size (default 100 server-side, capped at 500). */
  limit?: number;
  /** Window boundary: request messages strictly before this count. */
  before?: number;
}

export type PermissionMode = "default" | "acceptEdits" | "auto" | "bypassPermissions" | "plan" | "sandboxWorkspaceWrite" | "sandboxReadOnly";

export interface SetPermissionModeRequest {
  type: "set_permission_mode";
  mode: PermissionMode;
}

export interface SetModelRequest {
  type: "set_model";
  name: string;
}

export interface GitShowMsg {
  type: "git_show";
  sha: string;
  output: string;
}

export interface ModelsHealthMsg {
  type: "models_health";
  results: ModelHealthEntry[];
}

export interface ProviderBalancesMsg {
  type: "provider_balances";
  balances: ProviderBalance[];
  fetched_at_ms: number;
}

export type ProjectMode = "native" | "hybrid" | "local";

export interface RegisteredProject {
  path: string;
  name: string;
  added_at: string;
  mode?: ProjectMode | "shared";
  can_rollback?: boolean;
}

export interface WorkspaceMigrationMsg {
  type: "workspace_migration";
  cwd: string;
  mode: "native" | "hybrid";
  archive: string;
}

export interface ProjectsListMsg {
  type: "projects_list";
  created_path?: string;
  projects: RegisteredProject[];
}

export type ProjectSwitchNotice =
  | { type: "project_switch_blocked"; path: string; active_runs: number; active_summary?: string }
  | { type: "project_sync"; path: string; status: "syncing" | "failed" | "completed" };

export type ServerMsg =
  | import("./sdd").SddResult
  | { type: "run_attached"; session_id: string; run_id: string; prompt: string | null; truncated: boolean }
  | { type: "prompt_resolved"; request_id: string }
  | GitResult
  | EventMsg
  | PermissionRequired
  | QuestionRequired
  | DoneResult
  | ErrorMsg
  | InfoMsg
  | RunQueuedMsg
  | SessionListMsg
  | MessagesLoadedMsg
  | HistoryPageMsg
  | FileTreeMsg
  | FileTreeExpandedMsg
  | WorkspaceReadyMsg
  | { type: "tool_schema"; name: string; input_schema: Record<string, unknown> }
  | SessionPromptsMsg
  | ProjectInfoMsg
  | SystemProbeMsg
  | { type: "proxy_status"; proxy: ProxyStatus }
  | { type: "git_status"; cwd: string; git: GitInfo }
  | GitShowMsg
  | ModelsHealthMsg
  | ProviderBalancesMsg
  | ProjectsListMsg
  | { type: "operation_snapshot"; project_root: string; operations: OperationWire[]; next_cursor?: string; next_offset?: number }
  | { type: "operation_history"; project_root: string; operations: OperationWire[]; next_cursor?: string; next_offset?: number }
  | { type: "operation_update"; project_root: string; operation: OperationWire }
  | WorkspaceMigrationMsg
  | ProjectSwitchNotice;

// ── Browser → Server messages ─────────────────────────────────────────────

export interface ImageRef {
  media_type: string;
  data: string;
}

export interface AttachmentRef {
  id: string;
  filename: string;
  extracted_text: string;
  images?: ImageRef[];
}

export interface UploadResponse {
  id: string;
  filename: string;
  extracted_text: string;
  image_count: number;
  images?: ImageRef[];
  error?: string;
}

export interface RunRequest {
  type: "run";
  harness_mode?: HarnessMode;
  prompt: string;
  model?: string;
  /** Reasoning effort picked in the model picker (validated server-side). */
  reasoning_effort?: string;
  max_turns?: number;
  /** Skill body injected into system prompt (from /skill-name). */
  append_system_prompt?: string;
  /** Pre-extracted file attachments. */
  attachments?: AttachmentRef[];
}

export interface CancelRequest {
  type: "cancel";
}

export interface ClearRequest {
  type: "clear";
}

export interface NewSessionRequest {
  type: "new_session";
}

export interface ResumeSessionRequest {
  type: "resume_session";
  id: string;
}

export interface CompactRequest {
  type: "compact";
}

export interface PermissionDecision {
  type: "permission_decision";
  request_id: string;
  decision: "allow" | "deny";
}

export interface QuestionAnswer {
  type: "question_answer";
  request_id: string;
  answer: string | null;
}

export interface FileTreeRequest {
  type: "file_tree";
}

export interface FileTreeExpandRequest {
  type: "file_tree_expand";
  path: string;
}

export interface ToolSchemaRequest {
  type: "tool_schema";
  name: string;
}

export interface SwitchProjectRequest {
  type: "switch_project";
  path: string;
  /** Cancel every active run before switching. */
  force?: boolean;
  /** Leave unsynced VM edits for recovery. Does not cancel active runs. */
  force_sync?: boolean;
}

export interface ListProjectsRequest {
  type: "list_projects";
}

export interface AddProjectRequest {
  type: "add_project";
  path: string;
}

export type CreateProjectRequest =
  | { type: "create_project"; mode: "native"; name: string; source?: string; branch?: string }
  | { type: "create_project"; mode: "hybrid" | "local"; name: ""; path: string };

export type ProjectChangeRequest = CreateProjectRequest
  | { type: "migrate_workspace"; cwd: string; action: "migrate" | "rollback" };

export type ProjectChangeResult = WorkspaceMigrationMsg | { type: "created"; path: string } | { type: "error"; message: string };

export interface RemoveProjectRequest {
  type: "remove_project";
  path: string;
}

export interface OpenFileRequest {
  type: "open_file";
  path: string;
  force_code?: boolean;
}

export interface ProjectInfoRefreshRequest {
  type: "project_info_refresh";
}

export interface ModelsHealthCheckRequest {
  type: "models_health_check";
}

export interface ProviderBalanceCheckRequest {
  type: "provider_balance_check";
  force?: boolean;
}

export interface ModelHealthEntry {
  name: string;
  ok: boolean;
  latency_ms?: number;
  error?: string;
}

export interface ModelsHealthMsg {
  type: "models_health";
  results: ModelHealthEntry[];
}

export type ClientMsg =
  | { type: "sdd_action"; cwd: string; after_run?: boolean; request_id: number; action: import("./sdd").SddAction }
  | { type: "git_action"; cwd: string; request_id?: string; retry_key?: string; action: GitAction }
  | RunRequest
  | CancelRequest
  | ClearRequest
  | NewSessionRequest
  | ResumeSessionRequest
  | CompactRequest
  | PermissionDecision
  | QuestionAnswer
  | FileTreeRequest
  | FileTreeExpandRequest
  | ToolSchemaRequest
  | OpenFileRequest
  | SwitchProjectRequest
  | ListProjectsRequest
  | AddProjectRequest
  | ProjectChangeRequest
  | RemoveProjectRequest
  | ProjectInfoRefreshRequest
  | ModelsHealthCheckRequest
  | ProviderBalanceCheckRequest
  | { type: "git_refresh" }
  | { type: "operation_history"; session_id?: string; cursor?: string; offset?: number; limit?: number }
  | GitShowRequest
  | SessionPromptsRequest
  | LoadOlderRequest
  | SetPermissionModeRequest
  | SetModelRequest;

// ── Application types ─────────────────────────────────────────────────────

export interface MessageAttachment {
  filename: string;
  /** Local object-URL for image preview (images only). */
  previewUrl?: string;
}

export interface ChatMessage {
  id: string;
  role: "user" | "assistant" | "tool" | "system";
  content: string;
  /** When this message was created (epoch ms). */
  timestamp?: number;
  /** Measured wall-clock duration (ms) — replayed tool records: the gap
   * between the tool_use commit and its tool_result commit. */
  durationMs?: number;
  /** Attachment names associated with this user turn. */
  attachments?: MessageAttachment[];
  /** Tool name (only for tool messages). */
  toolName?: string;
  /** Tool input JSON (only for tool messages). */
  toolInput?: unknown;
  /** Whether the tool succeeded. */
  toolOk?: boolean;
  /** Streaming text buffer (assistant messages in progress). */
  streaming?: boolean;
  /** Model reasoning text (extended thinking), accumulated from thinking_delta. */
  thinking?: string;
  /** Collapsed tool output. */
  collapsed?: boolean;
  /** Index of the source JSONL message this chat entry derives from
   * (restored sessions only — used by the session rail to locate prompts). */
  srcIndex?: number;
}
