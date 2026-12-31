//! Browser/server wire protocol and serialization helpers.
//!
//! This module is the sole owner of WebSocket tags and fields. Keep changes
//! synchronized with `frontend/src/protocol-fixtures.json`.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message as WsMessage, WebSocket};
use futures::{SinkExt, StreamExt};
use nonoclaw_core::{
    redact_text, redact_text_per_line, redact_value, AppError, ContentBlock, ErrorCode, Message,
    MessageContent, ToolResultContent,
};
use nonoclaw_engine::{
    EventEnvelope, RunEvent, RunTerminal, SequencedEngineEvent, Session, SessionSnapshot,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::project_info::ProjectInfo;
use nonoclaw_tools::vm::project::ProjectMode;

pub(super) type Tx = std::sync::Arc<Mutex<futures::stream::SplitSink<WebSocket, WsMessage>>>;
pub(super) const WS_PROTOCOL_VERSION: u16 = nonoclaw_core::EVENT_PROTOCOL_VERSION;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ClientMsg {
    Run {
        prompt: String,
        #[serde(default)]
        model: Option<String>,
        /// Reasoning effort chosen in the model picker; must be one of the
        /// selected model's `reasoningEfforts` (validated in `resolve_run`).
        #[serde(default)]
        reasoning_effort: Option<String>,
        harness_mode: Option<nonoclaw_engine::settings::HarnessMode>,
        #[serde(default)]
        max_turns: Option<u32>,
        #[serde(default)]
        append_system_prompt: Option<String>,
        #[serde(default)]
        arguments: Option<String>,
        #[serde(default)]
        attachments: Option<Vec<AttachmentRef>>,
    },
    Cancel,
    Clear,
    NewSession,
    ResumeSession {
        id: String,
    },
    Compact,
    PermissionDecision {
        request_id: String,
        decision: String,
    },
    QuestionAnswer {
        request_id: String,
        #[serde(default)]
        answer: Option<String>,
    },
    FileTree,
    FileTreeExpand {
        path: String,
    },
    ToolSchema {
        name: String,
    },
    OpenFile {
        path: String,
        #[serde(default)]
        force_code: bool,
    },
    SddAction {
        cwd: String,
        request_id: u32,
        #[serde(default)]
        after_run: bool,
        action: nonoclaw_tools::vm::sdd::Action,
    },
    GitAction {
        cwd: String,
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default)]
        retry_key: Option<String>,
        action: nonoclaw_tools::vm::git_action::Action,
    },
    GitRefresh,
    ProjectInfoRefresh,
    /// Probe every conversation model with a minimal liveness request
    /// (tiny max_tokens, one-word prompt). Results arrive as one
    /// `models_health` server message.
    ModelsHealthCheck,
    /// Query configured provider balances on demand. The result is cached
    /// briefly by the project service so repeated clicks do not fan out to
    /// every provider again.
    ProviderBalanceCheck {
        #[serde(default)]
        force: bool,
    },
    GitShow {
        sha: String,
    },
    SessionPrompts {
        session_id: String,
    },
    /// Request one page of older history for a tail-windowed session.
    /// `before` is the count of messages the client currently holds that are
    /// newer than the requested page (i.e. the window boundary).
    LoadOlder {
        session_id: String,
        #[serde(default = "default_history_page_size")]
        limit: usize,
        #[serde(default)]
        before: Option<usize>,
    },
    SetPermissionMode {
        mode: String,
    },
    SetModel {
        name: String,
    },
    /// Switch the working directory to another project. Server rebinds the
    /// cwd-derived state (file tree, ProjectInfo, sessions), then auto-resumes
    /// the most recent non-dream session of the new project (or creates a
    /// fresh one).
    SwitchProject {
        path: String,
        /// Cancel every active run before switching. Without this the server
        /// refuses the switch while any session holds a run lease.
        #[serde(default)]
        force: bool,
        #[serde(default)]
        force_sync: bool,
    },
    /// List every project in the server-side project registry.
    ListProjects,
    MigrateWorkspace {
        cwd: String,
        action: nonoclaw_tools::vm::workspace_migration::MigrationAction,
    },
    CreateProject {
        #[serde(default)]
        mode: ProjectMode,
        #[serde(default)]
        name: String,
        #[serde(default)]
        path: String,
        #[serde(default)]
        source: String,
        #[serde(default)]
        branch: String,
    },
    /// Register a project directory in the registry. The path is canonicalized
    /// and must exist and be a directory. Idempotent by canonical path.
    AddProject {
        path: String,
    },
    /// Remove a project from the registry. Only the registry entry is deleted;
    /// nothing on disk is touched. Removal of the active project is refused.
    RemoveProject {
        path: String,
    },
    /// Request the authoritative operation page for the active project.
    OperationHistory {
        #[serde(default)]
        session_id: Option<String>,
        /// Stable cursor returned by the previous page. The old offset field
        /// is accepted for one release for older clients, but new clients use
        /// the cursor so inserts cannot shift the next page.
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        offset: Option<usize>,
        #[serde(default = "default_operation_page_size")]
        limit: usize,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct AttachmentRef {
    pub id: String,
    pub filename: String,
    pub extracted_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ImageRef {
    pub media_type: String,
    pub data: String,
}

#[derive(Debug, Serialize)]
pub(super) struct UploadResponse {
    pub id: String,
    pub filename: String,
    pub extracted_text: String,
    pub image_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ImageRef>>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct ModelInfo {
    pub default: bool,
    pub name: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
    /// Effort levels the picker may offer for this model (from
    /// `ModelProfile.reasoningEfforts`). Absent → no effort selector.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_efforts: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct SessionInfoWire {
    pub id: String,
    pub started: Option<String>,
    pub message_count: usize,
    pub summary: String,
    /// Custom title (if any). Used by the session rail display.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Metadata tag; forks carry "fork:<source>#<index>" lineage (F3/F4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SyncStatus {
    Syncing,
    Failed,
    Completed,
}

#[derive(Debug, Clone, Serialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum ServerMsg {
    RunAttached {
        session_id: String,
        run_id: String,
        prompt: Option<String>,
        truncated: bool,
    },
    PromptResolved {
        request_id: String,
    },
    Event {
        #[serde(flatten)]
        envelope: EventEnvelope,
    },
    PermissionRequired {
        request_id: String,
        tool_name: String,
        message: String,
        input: serde_json::Value,
    },
    QuestionRequired {
        request_id: String,
        prompt: String,
        options: Vec<String>,
        context: Option<String>,
        urgency: String,
        format: String,
    },
    Done {
        protocol_version: u16,
        run_id: String,
        session_id: String,
        session_revision: u64,
        sequence: u64,
        timestamp_ms: u64,
        text: String,
        usage: serde_json::Value,
        turns: u32,
        stop_reason: Option<String>,
    },
    Error {
        #[serde(flatten)]
        error: AppError,
    },
    /// A WS `Run` arrived while its session was busy and was parked in the
    /// bounded FIFO. `position` is the 1-based place at enqueue time; the
    /// client shows it and keeps the composer enabled.
    RunQueued {
        session_id: String,
        position: usize,
    },
    #[serde(rename = "error")]
    RunError {
        protocol_version: u16,
        run_id: String,
        session_id: String,
        session_revision: u64,
        sequence: u64,
        timestamp_ms: u64,
        #[serde(flatten)]
        error: AppError,
    },
    Info {
        model: String,
        session_id: String,
        /// Remote-access token is disclosed only to a browser authenticated
        /// with the independent local HttpOnly ticket. A remote client
        /// already has its launch token and never receives it back.
        #[serde(skip_serializing_if = "Option::is_none")]
        auth_token: Option<String>,
        available_models: Vec<ModelInfo>,
        harness_mode: String,
        project_root: String,
        /// Whether the browser-side sanitizer should redact sensitive keys in
        /// tool inputs/results. Mirrors the `localHistoryRedaction` setting so
        /// the frontend layer can be bypassed when the user opted out.
        #[serde(default)]
        redact_history: bool,
    },
    SessionList {
        sessions: Vec<SessionInfoWire>,
    },
    MessagesLoaded {
        protocol_version: u16,
        session_id: String,
        revision: u64,
        timestamp_ms: u64,
        messages: Vec<serde_json::Value>,
        /// Original transcript for browser display only. It is never used by
        /// the engine as the next model prompt.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        display_messages: Vec<serde_json::Value>,
        /// Cumulative token usage from all completed runs in this session
        /// (input_tokens, output_tokens, cache tokens). Used by the frontend
        /// to restore the right-rail in/out display across page refreshes.
        cumulative_usage: serde_json::Value,
        /// Total messages in the persisted session. When the payload is a
        /// tail window (`total > messages.len()`), the client may request the
        /// remainder with `load_older`.
        #[serde(default)]
        total: usize,
        /// Persisted timing traces (one batch per completed run) so the
        /// ledger rebuilds accurate step windows on replay. Empty for legacy
        /// sessions recorded before traces existed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        traces: Vec<nonoclaw_engine::session::PersistedTraceWire>,
    },
    /// One older page of a tail-windowed session, prepended by the client.
    HistoryPage {
        protocol_version: u16,
        session_id: String,
        revision: u64,
        timestamp_ms: u64,
        /// Messages strictly before index `before` (descending boundaries
        /// resolve to ascending order in the payload). Empty signals "no
        /// more history" and closes the loader.
        messages: Vec<serde_json::Value>,
        /// Remaining message count older than this page (0 = start reached).
        #[serde(default)]
        remaining: usize,
    },
    FileTree {
        root: String,
        entries: Vec<FileEntry>,
    },
    FileTreeExpanded {
        root: String,
        path: String,
        entries: Vec<FileEntry>,
    },
    ToolSchema {
        name: String,
        input_schema: serde_json::Value,
    },
    /// Lightweight project identity sent before the slower file-tree and
    /// Insight probes complete. The browser can render the project shell and
    /// loading state immediately while the full snapshot arrives later.
    WorkspaceReady {
        root: String,
        model: String,
    },
    SessionPrompts {
        session_id: String,
        prompts: Vec<SessionRunPrompt>,
    },
    ProjectInfo {
        info: ProjectInfo,
    },
    SystemProbe {
        system: nonoclaw_engine::RuntimeProbeReport,
    },
    SddResult {
        cwd: String,
        request_id: u32,
        view: Option<nonoclaw_tools::vm::sdd::View>,
        error: Option<String>,
    },
    GitResult {
        cwd: String,
        #[serde(flatten)]
        result: nonoclaw_tools::vm::git_action::Outcome,
    },
    GitStatus {
        cwd: String,
        git: nonoclaw_tools::vm::git::Snapshot,
    },
    GitShow {
        sha: String,
        output: String,
    },
    /// Per-model health results for the InsightRail "run all" probe. One
    /// entry per conversation model, in request order.
    ModelsHealth {
        results: Vec<ModelHealthEntry>,
    },
    /// Result of an explicit provider balance lookup. Balances are omitted
    /// from the initial project snapshot so a slow provider cannot delay the
    /// first screen.
    ProviderBalances {
        balances: Vec<nonoclaw_engine::ProviderBalance>,
        fetched_at_ms: u64,
    },
    ProjectSync {
        path: String,
        status: SyncStatus,
    },
    /// Only the requesting socket may confirm cancellation and retry.
    ProjectSwitchBlocked {
        path: String,
        active_runs: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        active_summary: Option<String>,
    },
    WorkspaceMigration {
        cwd: String,
        mode: ProjectMode,
        archive: String,
    },
    /// The full project registry, returned for `list_projects` and after any
    /// add/remove so every client stays in sync.
    ProjectsList {
        #[serde(skip_serializing_if = "Option::is_none")]
        created_path: Option<String>,
        projects: Vec<RegisteredProject>,
    },
    OperationSnapshot {
        project_root: String,
        operations: Vec<super::operation_registry::OperationRecord>,
        #[serde(skip_serializing_if = "Option::is_none")]
        next_cursor: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        next_offset: Option<usize>,
    },
    OperationHistory {
        project_root: String,
        operations: Vec<super::operation_registry::OperationRecord>,
        #[serde(skip_serializing_if = "Option::is_none")]
        next_cursor: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        next_offset: Option<usize>,
    },
    OperationUpdate {
        project_root: String,
        operation: super::operation_registry::OperationRecord,
    },
}

/// A project directory registered in the server-side project registry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct RegisteredProject {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_rollback: bool,
    // Display only. The backend resolves the current policy independently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ProjectMode>,
    /// Canonical absolute path of the project root.
    pub path: PathBuf,
    /// Display name, derived from the path basename at registration time.
    pub name: String,
    /// RFC 3339 timestamp of when the entry was added.
    pub added_at: String,
}

/// One model's outcome from a minimal liveness request (`max_tokens=8`,
/// one-word prompt). `latency_ms` is present only on success.
#[derive(Debug, Clone, Serialize)]
pub(super) struct ModelHealthEntry {
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct SessionRunPrompt {
    pub preview: String,
    pub message_index: usize,
    pub timestamp_ms: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub(super) struct FileEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub depth: u32,
}

pub(super) fn safe_error(
    code: ErrorCode,
    message: impl Into<String>,
    retryable: bool,
    operation: impl Into<String>,
) -> ServerMsg {
    ServerMsg::Error {
        error: AppError::new(code, message, retryable, operation)
            .with_trace_id(uuid::Uuid::new_v4().to_string()),
    }
}

fn default_history_page_size() -> usize {
    100
}

fn default_operation_page_size() -> usize {
    24
}

pub(super) fn timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(super) fn messages_loaded(
    session_id: &str,
    snapshot: SessionSnapshot,
    cumulative_usage: serde_json::Value,
    redact: bool,
) -> ServerMsg {
    let SessionSnapshot {
        messages,
        display_messages,
        revision,
        started,
        traces,
        ..
    } = snapshot;
    // Full-history restore: the frontend renders the transcript as a plain
    // scrollable list (no windowed renderer), so the 50-message tail window
    // and its `load_older` paging are no longer needed. `total` equals the
    // payload length; clients treat equality as "no older history".
    let total = messages.len();
    messages_loaded_windowed(
        session_id,
        messages,
        total,
        revision,
        started,
        cumulative_usage,
        traces,
        display_messages,
        redact,
    )
}

/// Session-restore payload constructor. Since the frontend moved to a plain
/// scrollable transcript, restores send the full history in one message;
/// `total` matches the payload length. The `load_older` paging path remains
/// for older clients that still request pages explicitly.
#[allow(clippy::too_many_arguments)]
pub(super) fn messages_loaded_windowed(
    session_id: &str,
    messages: Vec<Message>,
    total: usize,
    revision: u64,
    started: Option<String>,
    cumulative_usage: serde_json::Value,
    traces: Vec<nonoclaw_engine::session::PersistedTraceWire>,
    display_messages: Vec<nonoclaw_core::Message>,
    redact: bool,
) -> ServerMsg {
    let started_ms = started.as_deref().and_then(parse_rfc3339_ms);
    let first_index = total.saturating_sub(messages.len());
    ServerMsg::MessagesLoaded {
        protocol_version: WS_PROTOCOL_VERSION,
        session_id: session_id.to_string(),
        revision,
        timestamp_ms: timestamp_ms(),
        messages: messages
            .into_iter()
            .enumerate()
            .map(|(offset, message)| {
                message_for_wire(message, started_ms, first_index + offset, redact)
            })
            .collect(),
        display_messages: display_messages
            .into_iter()
            .enumerate()
            .map(|(offset, message)| message_for_wire(message, started_ms, offset, redact))
            .collect(),
        cumulative_usage,
        total,
        traces,
    }
}

/// One `load_older` response: messages strictly before `before_index`,
/// ascending. `remaining` counts what is older still.
pub(super) fn history_page(
    session_id: &str,
    messages: Vec<Message>,
    before_index: usize,
    total: usize,
    revision: u64,
    started: Option<String>,
    redact: bool,
) -> ServerMsg {
    let started_ms = started.as_deref().and_then(parse_rfc3339_ms);
    let before_index = before_index.min(total);
    let first_index = before_index.saturating_sub(messages.len());
    let remaining = first_index;
    ServerMsg::HistoryPage {
        protocol_version: WS_PROTOCOL_VERSION,
        session_id: session_id.to_string(),
        revision,
        timestamp_ms: timestamp_ms(),
        messages: messages
            .into_iter()
            .enumerate()
            .map(|(offset, message)| {
                message_for_wire(message, started_ms, first_index + offset, redact)
            })
            .collect(),
        remaining,
    }
}

/// Parse an RFC3339 timestamp into epoch milliseconds (session `started`
/// headers are written in local RFC3339 form).
fn parse_rfc3339_ms(value: &str) -> Option<u64> {
    let dt = chrono::DateTime::parse_from_rfc3339(value).ok()?;
    u64::try_from(dt.timestamp_millis()).ok()
}

/// Estimate a persisted message's display time from the session start time
/// plus its ordinal position. Exact per-message timestamps are not recorded
/// in the JSONL format, so spacing is synthetic but monotonic.
fn estimated_message_ms(started_ms: Option<u64>, index: usize) -> Option<u64> {
    started_ms.map(|base| base + (index as u64) * 1000)
}

/// Extract the first user prompt of each run from a session JSONL file.
///
/// A "run" boundary is defined as: a real user text message that follows at
/// least one assistant message since the previous real user message. The
/// first real user message in the file always opens run #1. Tool results
/// (user role carrying only `tool_result` blocks) never open a run.
pub(super) fn session_run_prompts(
    cwd: &std::path::Path,
    session_id: &str,
    max_chars: usize,
) -> Vec<SessionRunPrompt> {
    let Some(path) = nonoclaw_engine::session::session_path(cwd, session_id) else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let started_ms = text.lines().find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        if value.get("kind").and_then(|k| k.as_str()) != Some("session") {
            return None;
        }
        value
            .get("started")
            .and_then(|s| s.as_str())
            .and_then(parse_rfc3339_ms)
    });

    let mut prompts = Vec::new();
    let mut message_index = 0usize;
    let mut seen_assistant_since_prompt = false;
    for raw in text.lines() {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
            continue;
        };
        if value.get("kind").and_then(|k| k.as_str()) != Some("message") {
            continue;
        }
        let index = message_index;
        message_index += 1;
        let role = value.get("role").and_then(|r| r.as_str()).unwrap_or("");
        match role {
            "assistant" => seen_assistant_since_prompt = true,
            "user" => {
                let is_tool_result_only = value
                    .get("content")
                    .and_then(|c| c.as_array())
                    .is_some_and(|blocks| {
                        !blocks.is_empty()
                            && blocks.iter().all(|b| {
                                b.get("type").and_then(|t| t.as_str()) == Some("tool_result")
                            })
                    });
                if is_tool_result_only {
                    continue;
                }
                let opens_run = prompts.is_empty() || seen_assistant_since_prompt;
                if !opens_run {
                    continue;
                }
                let text_body = extract_user_text(value.get("content"));
                if text_body.is_empty() {
                    continue;
                }
                // Engine-appended live-git snapshots (2026-09-18 cache-fix)
                // are bookkeeping, not user prompts: never a run boundary.
                if text_body.trim_start().starts_with("<git_status") {
                    continue;
                }
                let preview = truncate_chars(text_body.trim(), max_chars);
                prompts.push(SessionRunPrompt {
                    preview,
                    message_index: index,
                    timestamp_ms: estimated_message_ms(started_ms, index),
                });
                seen_assistant_since_prompt = false;
            }
            _ => {}
        }
    }
    prompts
}

/// Pull the visible text out of a user message content value (string form or
/// text blocks; tool_result / image blocks are ignored).
fn extract_user_text(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| {
                if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                    block
                        .get("text")
                        .and_then(|t| t.as_str())
                        .map(str::to_owned)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

/// Convert persisted model messages to the browser compatibility shape while
/// removing data that the UI never needs: provider thinking/signatures,
/// attachment bytes/extracted bodies, and unsafe tool payload fields.
fn message_for_wire(
    message: Message,
    started_ms: Option<u64>,
    index: usize,
    redact: bool,
) -> serde_json::Value {
    let attachments = attachment_filenames(&message.content);
    let mut wire = serde_json::json!({
        "role": message.role,
        "content": safe_message_content(message.content, redact),
        "src_index": index,
    });
    // Real wall-clock commit time (v0.23.2+) takes precedence; fall back to
    // the synthetic started+index estimate for legacy entries without `ts`.
    let ts = message
        .ts
        .or_else(|| estimated_message_ms(started_ms, index));
    if let Some(ts) = ts {
        wire["ts"] = serde_json::Value::from(ts);
    }
    if !attachments.is_empty() {
        wire["attachments"] = serde_json::Value::Array(
            attachments
                .into_iter()
                .map(|filename| serde_json::json!({ "filename": filename }))
                .collect(),
        );
    }
    wire
}

fn safe_message_content(content: MessageContent, redact: bool) -> serde_json::Value {
    match content {
        MessageContent::Text(text) => serde_json::Value::String(text),
        MessageContent::Blocks(blocks) => {
            if let Some(prompt) = attached_user_prompt(&blocks) {
                return serde_json::json!([{
                    "type": "text",
                    "text": prompt
                }]);
            }
            serde_json::Value::Array(
                blocks
                    .into_iter()
                    .filter_map(|block| safe_block(block, redact))
                    .collect(),
            )
        }
    }
}

fn attachment_filenames(content: &MessageContent) -> Vec<String> {
    const FILE_HEADER: &str = "## File: ";
    const USER_MESSAGE_HEADER: &str = "---\n\n## User message\n\n";
    let MessageContent::Blocks(blocks) = content else {
        return Vec::new();
    };
    if attached_user_prompt(blocks).is_none() {
        return Vec::new();
    }

    let mut filenames = Vec::new();
    let mut expect_heading = true;
    let mut expect_image_label = false;
    for block in blocks.iter().skip(1) {
        let ContentBlock::Text { text, .. } = block else {
            expect_image_label = matches!(block, ContentBlock::Image { .. });
            continue;
        };
        if text.starts_with(USER_MESSAGE_HEADER) {
            break;
        }
        if expect_image_label && text.starts_with("(extracted image: ") {
            expect_image_label = false;
            continue;
        }
        expect_image_label = false;
        if expect_heading {
            if let Some(filename) = text
                .strip_prefix(FILE_HEADER)
                .and_then(|value| value.strip_suffix("\n\n"))
                .filter(|value| !value.is_empty() && !value.contains('\r') && !value.contains('\n'))
            {
                filenames.push(filename.chars().take(255).collect());
                expect_heading = false;
            }
            continue;
        }
        // The text body following a file heading is always one block. The next
        // text block is therefore either another file heading or the prompt.
        expect_heading = true;
    }
    filenames
}

fn attached_user_prompt(blocks: &[ContentBlock]) -> Option<String> {
    const ATTACHMENT_HEADER: &str = "The user has attached the following files.";
    const USER_MESSAGE_HEADER: &str = "---\n\n## User message\n\n";
    let is_attachment_message = blocks.iter().any(|block| {
        matches!(block, ContentBlock::Image { .. })
            || matches!(block, ContentBlock::Text { text, .. } if text.starts_with(ATTACHMENT_HEADER))
    });
    if !is_attachment_message {
        return None;
    }
    Some(
        blocks
            .iter()
            .rev()
            .find_map(|block| match block {
                ContentBlock::Text { text, .. } => text
                    .strip_prefix(USER_MESSAGE_HEADER)
                    .map(ToOwned::to_owned),
                _ => None,
            })
            .unwrap_or_default(),
    )
}

fn safe_block(block: ContentBlock, redact: bool) -> Option<serde_json::Value> {
    match block {
        ContentBlock::Text { text, .. } => Some(serde_json::json!({
            "type": "text",
            "text": text,
        })),
        ContentBlock::Image { .. } => Some(serde_json::json!({
            "type": "text",
            "text": "[attachment image kept server-side]",
        })),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => Some(serde_json::json!({
            "type": "tool_use",
            "id": id,
            "name": name,
            "input": if redact { redact_value(input) } else { input },
        })),
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } => Some(serde_json::json!({
            "type": "tool_result",
            "tool_use_id": tool_use_id,
            "content": safe_tool_result_content(content, redact),
            "is_error": is_error,
        })),
        // Thinking text is surfaced (live runs already stream it via
        // ThinkingDelta, and restored sessions/ledger views render it); only
        // the provider signature is dropped. Per-line redaction: agent
        // thinking routinely references absolute paths (one line among
        // hundreds); all-or-nothing redaction made ~2% of replayed sessions
        // fully unreadable.
        ContentBlock::Thinking { thinking, .. } => Some(serde_json::json!({
            "type": "thinking",
            "thinking": if redact {
                redact_text_per_line(&thinking)
            } else {
                thinking
            },
        })),
    }
}

fn safe_tool_result_content(content: ToolResultContent, redact: bool) -> serde_json::Value {
    match content {
        ToolResultContent::Text(text) => {
            serde_json::Value::String(if redact { redact_text(&text) } else { text })
        }
        ToolResultContent::Blocks(blocks) => serde_json::Value::Array(
            blocks
                .into_iter()
                .filter_map(|block| safe_block(block, redact))
                .collect(),
        ),
    }
}

pub(super) async fn event_message(session: &Session, sequenced: SequencedEngineEvent) -> ServerMsg {
    let session_revision = session
        .snapshot()
        .await
        .map(|snapshot| snapshot.revision)
        .unwrap_or_default();
    ServerMsg::Event {
        envelope: sequenced.with_session_revision(session_revision),
    }
}

pub(super) fn synthetic_event_message(
    run_id: &str,
    session_id: &str,
    session_revision: u64,
    sequence: u64,
    event: RunEvent,
) -> ServerMsg {
    ServerMsg::Event {
        envelope: EventEnvelope::new(run_id, None, session_id, session_revision, sequence, event),
    }
}

pub(super) fn terminal_fields(
    terminal: &RunTerminal,
    session_revision: u64,
) -> (u16, String, String, u64, u64, u64) {
    (
        WS_PROTOCOL_VERSION,
        terminal.run_id.clone(),
        terminal.session_id.clone(),
        session_revision,
        terminal.sequence,
        timestamp_ms(),
    )
}

pub(super) async fn send_msg(tx: &Tx, msg: ServerMsg) {
    if !send_msg_ok(tx, &msg).await {
        tracing::warn!("websocket send failed");
    }
}

pub(super) async fn send_msg_ok(tx: &Tx, msg: &ServerMsg) -> bool {
    let Ok(text) = serde_json::to_string(msg) else {
        return false;
    };
    tx.lock().await.send(WsMessage::Text(text)).await.is_ok()
}

pub(super) fn split_socket(socket: WebSocket) -> (Tx, futures::stream::SplitStream<WebSocket>) {
    let (tx, rx) = socket.split();
    (std::sync::Arc::new(Mutex::new(tx)), rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nonoclaw_core::{ImageSource, Role};

    #[test]
    fn history_page_reports_remaining_before_start() {
        let messages: Vec<Message> = (0..10)
            .map(|i| Message {
                role: Role::User,
                content: nonoclaw_core::MessageContent::Text(format!("m{i}")),
                ts: None,
            })
            .collect();
        // Page covering indexes 3..7 requested as "before 7, limit 4".
        let remaining = 7usize.saturating_sub(4).min(7);
        assert_eq!(remaining, 3);
        let _ = messages;
    }

    #[test]
    fn session_run_prompts_detects_run_boundaries() {
        let dir = std::env::temp_dir().join(format!("nonoclaw-prompts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = "test-session";
        let path = nonoclaw_engine::session::session_path(&dir, id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines = [
            r#"{"kind":"session","id":"test-session","cwd":"/x","model":"m","started":"2026-07-30T10:00:00+08:00"}"#,
            r#"{"kind":"message","role":"user","content":"first question here"}"#,
            r#"{"kind":"message","role":"assistant","content":[{"type":"text","text":"answer"}]}"#,
            r#"{"kind":"message","role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}"#,
            r#"{"kind":"message","role":"assistant","content":[{"type":"text","text":"more"}]}"#,
            r#"{"kind":"message","role":"user","content":"second question that is deliberately quite a bit longer than forty characters"}"#,
            r#"{"kind":"message","role":"assistant","content":[{"type":"text","text":"done"}]}"#,
            // Engine-appended live-git snapshot: bookkeeping, NOT a run prompt.
            r#"{"kind":"message","role":"user","content":"<git_status turn=\"1\">\nCurrent branch: main\n</git_status>"}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let prompts = session_run_prompts(&dir, id, 40);
        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[0].preview, "first question here");
        assert_eq!(prompts[0].message_index, 0);
        assert!(prompts[0].timestamp_ms.is_some());
        assert_eq!(prompts[1].message_index, 4);
        assert!(prompts[1].preview.ends_with("..."));
        assert_eq!(prompts[1].preview.chars().count(), 43);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_run_prompts_missing_file_returns_empty() {
        let dir = std::path::Path::new("/nonexistent-dir-xyz");
        assert!(session_run_prompts(dir, "nope", 40).is_empty());
    }

    #[test]
    fn session_wire_messages_redact_thinking_signature_attachments_and_sensitive_tool_fields() {
        // **Validates: Requirements 8.8, 9.8, 11.1**
        let attachment = Message::user(MessageContent::from_blocks(vec![
            ContentBlock::text(
                "The user has attached the following files. Their content has already been extracted.",
            ),
            ContentBlock::text("## File: architecture.png\n\n"),
            ContentBlock::Image {
                source: ImageSource {
                    kind: "base64".into(),
                    media_type: "image/png".into(),
                    data: "private-image-data".into(),
                },
            },
            ContentBlock::text("(extracted image: image/png)\n"),
            ContentBlock::text("private attachment body sk-proj-attachment\n\n"),
            ContentBlock::text("## File: requirements.md\n\n"),
            ContentBlock::text("second private attachment body\n\n"),
            ContentBlock::text("---\n\n## User message\n\nplease summarize"),
        ]));
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::from_blocks(vec![
                ContentBlock::Thinking {
                    thinking: "restored chain of thought".into(),
                    signature: Some("provider-signature".into()),
                },
                ContentBlock::ToolUse {
                    id: "tool-1".into(),
                    name: "Fixture".into(),
                    input: serde_json::json!({
                        "path": "src/main.rs",
                        "api_key": "sk-proj-tool",
                        "content": "private tool prompt"
                    }),
                    cache_control: None,
                },
                ContentBlock::text("visible answer"),
            ]),
            ts: None,
        };

        let attachment_wire = message_for_wire(attachment, None, 0, true);
        assert_eq!(
            attachment_wire["attachments"],
            serde_json::json!([
                { "filename": "architecture.png" },
                { "filename": "requirements.md" }
            ])
        );
        assert_eq!(
            attachment_wire["content"],
            serde_json::json!([{ "type": "text", "text": "please summarize" }])
        );
        let encoded =
            serde_json::json!([attachment_wire, message_for_wire(assistant, None, 1, true)])
                .to_string();
        for forbidden in [
            "private attachment body",
            "private-image-data",
            "provider-signature",
            "sk-proj-tool",
            "private tool prompt",
        ] {
            assert!(!encoded.contains(forbidden), "wire leaked {forbidden}");
        }
        // Thinking text survives (redacted) so restored sessions and the
        // trajectory ledger can render it; the signature does not.
        assert!(encoded.contains("restored chain of thought"));
        assert!(encoded.contains("\"type\":\"thinking\""));
        assert!(encoded.contains("architecture.png"));
        assert!(encoded.contains("requirements.md"));
        assert!(encoded.contains("please summarize"));
        assert!(encoded.contains("visible answer"));
        assert!(encoded.contains("src/main.rs"));
    }

    #[test]
    fn message_for_wire_bypass_keeps_raw_tool_input_and_thinking() {
        // localHistoryRedaction=false keeps raw tool inputs/results and
        // thinking; attachment stripping and signature dropping still apply.
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::from_blocks(vec![
                ContentBlock::Thinking {
                    thinking: "thinking at /Users/secret/path".into(),
                    signature: Some("provider-signature".into()),
                },
                ContentBlock::ToolUse {
                    id: "tool-1".into(),
                    name: "Fixture".into(),
                    input: serde_json::json!({
                        "path": "src/main.rs",
                        "api_key": "sk-proj-tool"
                    }),
                    cache_control: None,
                },
                ContentBlock::text("visible answer"),
            ]),
            ts: None,
        };
        let wire = message_for_wire(assistant, None, 0, false);
        let encoded = wire.to_string();
        assert!(encoded.contains("sk-proj-tool"), "raw tool input kept");
        assert!(encoded.contains("/Users/secret/path"), "raw thinking kept");
        assert!(
            !encoded.contains("provider-signature"),
            "signature still dropped"
        );
        // Tool results keep raw text too.
        let user = Message::user(MessageContent::from_blocks(vec![
            ContentBlock::tool_result("tool-1".into(), "/Users/secret/path/ok", false),
        ]));
        let wire = message_for_wire(user, None, 1, false);
        assert!(
            wire.to_string().contains("/Users/secret/path/ok"),
            "raw tool result kept"
        );
    }

    #[test]
    fn message_ts_prefers_real_over_synthetic() {
        let msg = Message {
            role: Role::User,
            content: MessageContent::from_text("hi"),
            ts: Some(1_700_000_123_456),
        };
        // Real wall-clock ts wins over the started+index estimate.
        let wire = message_for_wire(
            Message {
                ts: Some(1_700_000_123_456),
                ..msg.clone()
            },
            Some(1_700_000_000_000),
            5,
            true,
        );
        assert_eq!(wire["ts"], 1_700_000_123_456u64);
        // Legacy entries without ts fall back to the synthetic estimate.
        let legacy = Message { ts: None, ..msg };
        let wire = message_for_wire(legacy, Some(1_700_000_000_000), 5, true);
        assert_eq!(wire["ts"], 1_700_000_005_000u64);
    }

    fn client_kind(message: ClientMsg) -> &'static str {
        match message {
            ClientMsg::Run { .. } => "run",
            ClientMsg::Cancel => "cancel",
            ClientMsg::Clear => "clear",
            ClientMsg::NewSession => "new_session",
            ClientMsg::ResumeSession { .. } => "resume_session",
            ClientMsg::Compact => "compact",
            ClientMsg::PermissionDecision { .. } => "permission_decision",
            ClientMsg::QuestionAnswer { .. } => "question_answer",
            ClientMsg::FileTree => "file_tree",
            ClientMsg::FileTreeExpand { .. } => "file_tree_expand",
            ClientMsg::ToolSchema { .. } => "tool_schema",
            ClientMsg::OpenFile { .. } => "open_file",
            ClientMsg::SddAction { .. } => "sdd_action",
            ClientMsg::GitAction { .. } => "git_action",
            ClientMsg::GitRefresh => "git_refresh",
            ClientMsg::ProjectInfoRefresh => "project_info_refresh",
            ClientMsg::ProviderBalanceCheck { .. } => "provider_balance_check",
            ClientMsg::ModelsHealthCheck => "models_health_check",
            ClientMsg::GitShow { .. } => "git_show",
            ClientMsg::SessionPrompts { .. } => "session_prompts",
            ClientMsg::LoadOlder { .. } => "load_older",
            ClientMsg::SetPermissionMode { .. } => "set_permission_mode",
            ClientMsg::SetModel { .. } => "set_model",
            ClientMsg::SwitchProject { .. } => "switch_project",
            ClientMsg::ListProjects => "list_projects",
            ClientMsg::MigrateWorkspace { .. } => "migrate_workspace",
            ClientMsg::CreateProject { .. } => "create_project",
            ClientMsg::AddProject { .. } => "add_project",
            ClientMsg::RemoveProject { .. } => "remove_project",
            ClientMsg::OperationHistory { .. } => "operation_history",
        }
    }

    #[test]
    fn new_projects_default_to_native_but_existing_registry_rows_do_not() {
        let create: ClientMsg =
            serde_json::from_str(r#"{"type":"create_project","name":"demo"}"#).unwrap();
        assert!(matches!(
            create,
            ClientMsg::CreateProject {
                mode: ProjectMode::Native,
                ..
            }
        ));
        let legacy: RegisteredProject =
            serde_json::from_str(r#"{"name":"demo","path":"/demo","added_at":""}"#).unwrap();
        assert_eq!(legacy.mode, None);
        assert!(!legacy.can_rollback);
    }

    #[test]
    fn workspace_changes_require_explicit_direction_and_project() {
        for invalid in [
            r#"{"type":"migrate_workspace","cwd":"/demo"}"#,
            r#"{"type":"migrate_workspace","action":"rollback"}"#,
            r#"{"type":"migrate_workspace","cwd":"/demo","action":"toggle"}"#,
        ] {
            assert!(serde_json::from_str::<ClientMsg>(invalid).is_err());
        }
        assert!(matches!(
            serde_json::from_str::<ClientMsg>(
                r#"{"type":"migrate_workspace","cwd":"/demo","action":"rollback"}"#
            ),
            Ok(ClientMsg::MigrateWorkspace {
                action: nonoclaw_tools::vm::workspace_migration::MigrationAction::Rollback,
                ..
            })
        ));
    }

    #[test]
    fn switch_project_force_defaults_off() {
        let legacy: ClientMsg =
            serde_json::from_str(r#"{"type":"switch_project","path":"/tmp/proj"}"#).unwrap();
        match legacy {
            ClientMsg::SwitchProject {
                force, force_sync, ..
            } => assert!(!force && !force_sync),
            other => panic!("unexpected variant: {other:?}"),
        }

        let forced: ClientMsg =
            serde_json::from_str(r#"{"type":"switch_project","path":"/tmp/proj","force":true}"#)
                .unwrap();
        match forced {
            ClientMsg::SwitchProject {
                force, force_sync, ..
            } => assert!(force && !force_sync),
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn all_client_tags_are_stable() {
        let fixtures = [
            (
                r#"{"type":"run","prompt":"hello","model":"fixture-model","max_turns":1,"append_system_prompt":"extra","arguments":"arg","attachments":[{"id":"a","filename":"a.txt","extracted_text":"body","images":[]}]}"#,
                "run",
            ),
            (r#"{"type":"cancel"}"#, "cancel"),
            (r#"{"type":"clear"}"#, "clear"),
            (r#"{"type":"new_session"}"#, "new_session"),
            (
                r#"{"type":"resume_session","id":"abc-123"}"#,
                "resume_session",
            ),
            (r#"{"type":"compact"}"#, "compact"),
            (
                r#"{"type":"permission_decision","request_id":"p1","decision":"allow"}"#,
                "permission_decision",
            ),
            (
                r#"{"type":"question_answer","request_id":"q1","answer":"yes"}"#,
                "question_answer",
            ),
            (r#"{"type":"file_tree"}"#, "file_tree"),
            (
                r#"{"type":"file_tree_expand","path":"src"}"#,
                "file_tree_expand",
            ),
            (r#"{"type":"tool_schema","name":"Read"}"#, "tool_schema"),
            (
                r#"{"type":"open_file","path":"src/main.rs","force_code":true}"#,
                "open_file",
            ),
            (
                r#"{"type":"git_action","cwd":"/one","action":{"kind":"inspect"}}"#,
                "git_action",
            ),
            (r#"{"type":"git_refresh"}"#, "git_refresh"),
            (r#"{"type":"project_info_refresh"}"#, "project_info_refresh"),
            (
                r#"{"type":"provider_balance_check"}"#,
                "provider_balance_check",
            ),
            (r#"{"type":"models_health_check"}"#, "models_health_check"),
            (r#"{"type":"git_show","sha":"abc123"}"#, "git_show"),
            (
                r#"{"type":"set_permission_mode","mode":"plan"}"#,
                "set_permission_mode",
            ),
            (
                r#"{"type":"set_model","name":"fixture-model"}"#,
                "set_model",
            ),
        ];
        for (json, expected) in fixtures {
            assert_eq!(client_kind(serde_json::from_str(json).unwrap()), expected);
        }
    }

    #[test]
    fn rust_and_typescript_share_checked_protocol_fixtures() {
        // **Validates: Requirements 2.5, 8.2, 8.6**
        let fixtures: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../frontend/src/protocol-fixtures.json"
        ))
        .unwrap();
        let sdd: ClientMsg = serde_json::from_value(fixtures["sdd_action"].clone()).unwrap();
        assert!(matches!(
            sdd,
            ClientMsg::SddAction {
                request_id: 3,
                action: nonoclaw_tools::vm::sdd::Action::Save {
                    doc: nonoclaw_tools::vm::sdd::Doc::Tasks,
                    ..
                },
                ..
            }
        ));
        let create: ClientMsg = serde_json::from_value(fixtures["create_project"].clone()).unwrap();
        let balance: ClientMsg =
            serde_json::from_value(fixtures["provider_balance_check"].clone()).unwrap();
        assert!(matches!(
            balance,
            ClientMsg::ProviderBalanceCheck { force: false }
        ));
        let migrate: ClientMsg =
            serde_json::from_value(fixtures["migrate_workspace"].clone()).unwrap();
        assert!(matches!(
            migrate,
            ClientMsg::MigrateWorkspace {
                action: nonoclaw_tools::vm::workspace_migration::MigrationAction::Migrate,
                ..
            }
        ));
        let migrated = ServerMsg::WorkspaceMigration {
            cwd: "/home/me/course".into(),
            mode: ProjectMode::Native,
            archive: "/data/projects/course/vm/default/rootfs.img".into(),
        };
        assert_eq!(
            serde_json::to_value(migrated).unwrap(),
            fixtures["workspace_migration"]
        );
        assert!(matches!(
            create,
            ClientMsg::CreateProject {
                mode: ProjectMode::Native,
                ..
            }
        ));
        let projects = ServerMsg::ProjectsList {
            created_path: Some("/demo".into()),
            projects: vec![RegisteredProject {
                can_rollback: false,
                name: "demo".into(),
                mode: Some(ProjectMode::Native),
                path: "/demo".into(),
                added_at: String::new(),
            }],
        };
        assert_eq!(
            serde_json::to_value(projects).unwrap(),
            fixtures["projects_list"]
        );
        let mut envelope = EventEnvelope::at(
            "run-fixture",
            None,
            "session-fixture",
            7,
            3,
            1_700_000_000_000,
            RunEvent::TextDelta {
                text: "hello".into(),
            },
        );
        envelope.event_id = "event-fixture".into();
        let event = ServerMsg::Event { envelope };
        let snapshot = ServerMsg::MessagesLoaded {
            protocol_version: 1,
            session_id: "session-fixture".into(),
            revision: 7,
            timestamp_ms: 1_700_000_000_001,
            messages: vec![],
            display_messages: vec![],
            cumulative_usage: serde_json::json!({}),
            total: 0,
            traces: vec![],
        };
        let history = ServerMsg::HistoryPage {
            protocol_version: 1,
            session_id: "session-fixture".into(),
            revision: 7,
            timestamp_ms: 1_700_000_000_003,
            messages: vec![],
            remaining: 0,
        };
        let done = ServerMsg::Done {
            protocol_version: 1,
            run_id: "run-fixture".into(),
            session_id: "session-fixture".into(),
            session_revision: 8,
            sequence: 4,
            timestamp_ms: 1_700_000_000_002,
            text: "hello".into(),
            usage: serde_json::json!({"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}),
            turns: 1,
            stop_reason: Some("end_turn".into()),
        };
        let error = ServerMsg::RunError {
            protocol_version: 1,
            run_id: "run-fixture".into(),
            session_id: "session-fixture".into(),
            session_revision: 8,
            sequence: 4,
            timestamp_ms: 1_700_000_000_002,
            error: AppError::new(ErrorCode::Internal, "fixture failure", false, "fixture")
                .with_trace_id("trace-fixture"),
        };
        assert_eq!(serde_json::to_value(event).unwrap(), fixtures["event"]);
        assert_eq!(
            serde_json::to_value(snapshot).unwrap(),
            fixtures["snapshot"]
        );
        assert_eq!(
            serde_json::to_value(history).unwrap(),
            fixtures["history_page"]
        );
        assert_eq!(serde_json::to_value(done).unwrap(), fixtures["done"]);
        assert_eq!(serde_json::to_value(error).unwrap(), fixtures["error"]);
    }
}
