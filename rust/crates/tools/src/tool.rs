//! The `Tool` abstraction. Mirrors the `Tool<Input, Output, Progress>`
//! interface in `src/Tool.ts:362` and the `ToolUseContext` at `src/Tool.ts:158`.
//!
//! Each built-in tool is a struct implementing [`Tool`]; the TS `buildTool`
//! builder is unnecessary in Rust. The model-facing description (`prompt.ts` in
//! the TS tree) is returned by [`Tool::prompt`]; the wire schema comes from
//! [`Tool::input_schema`].

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nonoclaw_core::{
    Error, Message, PermissionDecision, PermissionMode, PermissionResult, Result, ValidationResult,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub use crate::background::BackgroundTaskRegistry;
pub use crate::environment::Environment;

/// Owned description of one child run. Ownership keeps Coordinator fan-out
/// independent from the model input value and preserves stable scope metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRequest {
    pub prompt: String,
    pub description: String,
    pub profile: Option<String>,
    pub parent_tool_use_id: String,
    pub index: Option<u32>,
}

/// Normalize the model-facing optional profile field before constructing a
/// subagent request. Compatible providers commonly emit explicit null or an
/// empty string for omitted optional fields; both mean "no profile". Non-empty
/// names are trimmed here and still pass through the engine's strict safe-name
/// validation before any profile file is accessed.
pub(crate) fn normalize_optional_profile(
    value: Option<&Value>,
) -> std::result::Result<Option<String>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => {
            let name = name.trim();
            if name.is_empty() {
                Ok(None)
            } else {
                Ok(Some(name.to_owned()))
            }
        }
        Some(_) => Err(()),
    }
}

/// Spawns a subagent (a recursive engine run with its own message history and a
/// restricted toolset) and returns its final text answer. Provided by the
/// engine; tools that need it (Agent/Coordinator) read it from
/// [`ToolCtx::subagent`].
///
/// The returned future borrows `self` for its lifetime (the engine owns the
/// runner for the duration of the run).
pub trait SubagentRunner: Send + Sync {
    fn run_subagent<'a>(
        &'a self,
        request: SubagentRequest,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;

    /// Run multiple subagents; default preserves request/result cardinality and
    /// falls back to sequential execution.
    fn run_subagents<'a>(
        &'a self,
        requests: Vec<SubagentRequest>,
    ) -> Pin<Box<dyn Future<Output = Vec<Result<String>>> + Send + 'a>> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(requests.len());
            for request in requests {
                out.push(self.run_subagent(request).await);
            }
            out
        })
    }
}

/// Runs a named declarative agent graph (`.nonoclaw/graphs/<name>.md`) and
/// returns the graph's final text answer. Provided by the engine; the Graph
/// tool reads it from [`ToolCtx::graph_runner`]. `resume` re-runs from the
/// graph's last checkpoint (completed nodes are skipped).
pub trait GraphRunner: Send + Sync {
    fn run_graph<'a>(
        &'a self,
        name: &str,
        args: serde_json::Value,
        resume: bool,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;
}

/// Urgency level for a human-contact question (Factor 7 structured field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuestionUrgency {
    Low,
    #[default]
    Medium,
    High,
}

/// Response format the UI should present (Factor 7 structured field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuestionFormat {
    #[default]
    MultipleChoice,
    YesNo,
    FreeText,
}

/// A question put to the user by an interactive tool (AskUserQuestion).
/// Follows the 12-Factor Factor 7 pattern of structured human-contact tool calls.
#[derive(Debug, Clone)]
pub struct QuestionRequest {
    pub prompt: String,
    pub options: Vec<String>,
    /// Context/background explaining why the question is being asked.
    #[allow(dead_code)]
    pub context: Option<String>,
    /// Urgency hint for the UI (affects styling, e.g. high-stakes highlight).
    #[allow(dead_code)]
    pub urgency: QuestionUrgency,
    /// How the UI should present the answer input.
    #[allow(dead_code)]
    pub format: QuestionFormat,
}

/// Asks the user a multiple-choice question and returns the chosen option text
/// (or `None` if dismissed). Provided by an interactive UI adapter; headless
/// runs have none.
pub trait QuestionResolver: Send + Sync {
    fn ask<'a>(
        &'a self,
        req: QuestionRequest,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;
}

/// Session-wide options shared by every tool invocation.
#[derive(Debug, Clone)]
pub struct ToolOptions {
    pub video_models: std::sync::Arc<[crate::builtin::video_generate::VideoModelProfile]>,
    pub model: String,
    pub permission_mode: PermissionMode,
    /// `true` for `--print` / SDK mode; tools that need interaction must degrade.
    pub is_non_interactive: bool,
    pub max_budget_usd: Option<f64>,
}

/// Context passed into each tool method. Mirrors `ToolUseContext`.
pub struct ToolCtx<'a> {
    pub cwd: &'a Path,
    pub options: &'a ToolOptions,
    pub cancel: &'a CancellationToken,
    /// Current model tool-use identifier. Agent/Coordinator propagate this as
    /// the parent scope for all child events.
    pub tool_use_id: &'a str,
    /// Stable agent/session scope used by scoped in-memory tools such as
    /// TodoWrite. Child agents receive a distinct scope.
    pub task_scope: Option<&'a str>,
    /// Subagent runner (set by the engine). `None` in tests / when subagents
    /// are unavailable; the Agent tool errors if it's missing.
    pub subagent: Option<&'a dyn SubagentRunner>,
    /// Declarative graph runner (set by the engine). `None` when graphs are
    /// unavailable; the Graph tool errors if it's missing.
    pub graph_runner: Option<&'a dyn GraphRunner>,
    /// Interactive question resolver (AskUserQuestion). `None` when headless.
    pub question: Option<&'a dyn QuestionResolver>,
    /// Background task registry for `run_in_background` bash commands.
    pub background_registry: Option<Arc<Mutex<BackgroundTaskRegistry>>>,
    /// Shell execution backend (local host or container). Defaults to the local
    /// environment; the engine injects a `DockerEnvironment` for sandboxed runs.
    pub environment: &'a dyn Environment,
    /// Read-only accessor to the current session's persisted tool results
    /// (set by the engine when the run owns a session file). `None` for
    /// subagents/headless contexts without session persistence.
    pub session_reader: Option<&'a dyn SessionReader>,
}

/// Read-only view over one session's persisted records, including entries
/// before a compaction boundary. Implemented by the engine on top of the
/// session JSONL; consumed by `RecoverToolResult` to restore pruned tool
/// results without mutating history or re-executing tools.
pub trait SessionReader: Send + Sync {
    /// Original text of the persisted tool result for `tool_use_id`, with its
    /// error flag. `None` when the id is unknown or nothing was persisted.
    fn tool_result(&self, tool_use_id: &str) -> Option<RecoveredToolResult>;
}

/// A tool result as originally persisted, before any in-context pruning.
#[derive(Debug, Clone)]
pub struct RecoveredToolResult {
    pub text: String,
    pub is_error: bool,
}

impl<'a> ToolCtx<'a> {
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn task_scope(&self) -> &str {
        self.task_scope.unwrap_or("default")
    }
}

/// What a tool returns from [`Tool::call`]. Mirrors `ToolResult` (`src/Tool.ts:321`).
/// `data` is the primary string result sent back to the model; `new_messages`
/// lets a tool inject extra transcript messages.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolResult {
    pub data: String,
    #[serde(default)]
    pub new_messages: Vec<Message>,
    #[serde(skip)]
    pub desktop_frame: Option<nonoclaw_core::ImageSource>,
    #[serde(skip)]
    pub ran_in_vm: bool,
    /// Internal structured mutations for the engine event stream. Omitted from
    /// the legacy serialized shape when no task tool was involved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_changes: Vec<nonoclaw_core::TaskChange>,
}

impl ToolResult {
    pub fn ok<S: Into<String>>(data: S) -> Self {
        ToolResult {
            data: data.into(),
            ..Default::default()
        }
    }
    pub fn error<S: Into<String>>(message: S) -> Self {
        ToolResult {
            data: message.into(),
            ..Default::default()
        }
    }

    pub fn in_vm(mut self) -> Self {
        self.ran_in_vm = true;
        self
    }

    pub fn with_task_change(mut self, change: nonoclaw_core::TaskChange) -> Self {
        self.task_changes.push(change);
        self
    }
}

/// A tool definition in the shape sent to the API.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// The trait every tool implements. Method defaults mirror the TS interface's
/// defaults; `description`/`prompt`/`input_schema`/`call`/`check_permissions`
/// are required.
#[async_trait]
pub trait Tool: Send + Sync {
    /// A host-local integration must not become a second execution environment.
    fn requires_host_process(&self) -> bool {
        false
    }

    /// Primary tool name (e.g. `"Read"`). Borrows from `self` so dynamically
    /// named tools (MCP) can return a composed name.
    fn name(&self) -> &str;

    /// Backwards-compatible aliases. Looked up in addition to [`name`].
    fn aliases(&self) -> &[&str] {
        &[]
    }

    /// Short capability phrase for keyword search. 3–10 words.
    fn search_hint(&self) -> Option<&str> {
        None
    }

    /// Model-facing prompt text (the `prompt.ts` content).
    fn prompt(&self) -> &str;

    /// One-line human-facing description (shown in tool listings).
    fn description(&self) -> &str;

    /// Short (≤80 chars) one-line snippet shown in the system prompt's
    /// Available Tools list. Default: first line of `description()`, trimmed.
    /// Override to provide a model-tailored summary independent of the
    /// human-facing description.
    fn snippet(&self) -> String {
        let first = self.description().lines().next().unwrap_or("");
        first.chars().take(80).collect()
    }

    /// Behavioural guidelines this tool wants surfaced in the system prompt
    /// (e.g. "Use Grep instead of rg in Bash for file content searches").
    /// Collected across active tools and de-duplicated by the prompt builder.
    /// Default: empty.
    fn prompt_guidelines(&self) -> &[&str] {
        &[]
    }

    /// JSON Schema describing the input object. Serialized into the API request.
    fn input_schema(&self) -> Value;

    /// `true` if the operation does not mutate state. Read-only tools may be
    /// auto-approved more liberally.
    fn is_read_only(&self, input: &Value) -> bool;

    /// `true` if concurrent execution with other tools is safe.
    fn is_concurrency_safe(&self, input: &Value) -> bool;

    /// `true` for irreversible operations (delete, overwrite, send). Default false.
    fn is_destructive(&self, _input: &Value) -> bool {
        false
    }

    fn is_enabled(&self) -> bool {
        true
    }

    /// Deferred tools remain discoverable through ToolSearch.
    fn should_defer(&self) -> bool {
        false
    }

    /// Max result size before the engine persists the result to disk and gives
    /// the model a preview + path. Default 30k chars.
    fn max_result_size_chars(&self) -> usize {
        30_000
    }

    /// Pre-permission validation. Default passes.
    async fn validate_input(&self, _input: &Value, _ctx: &ToolCtx<'_>) -> ValidationResult {
        ValidationResult::ok()
    }

    /// Tool-specific permission logic. General (mode/rule) logic lives in the
    /// permission engine; this composes with it.
    async fn check_permissions(&self, input: &Value, ctx: &ToolCtx<'_>) -> PermissionResult;

    /// Execute the tool. Returns the result data or an error.
    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        cancel: CancellationToken,
    ) -> Result<ToolResult>;

    /// Convenience: build the API tool definition from this tool.
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_string(),
            description: self.description().to_string(),
            input_schema: self.input_schema(),
        }
    }
}

/// Match a query name against a tool's name + aliases. Mirrors `toolMatchesName`.
pub fn matches_name(name: &str, aliases: &[&str], query: &str) -> bool {
    name == query || aliases.contains(&query)
}

/// Permission decision helper used by tools: read-only tools allow by default.
pub fn allow_if_read_only(is_read_only: bool) -> PermissionResult {
    if is_read_only {
        PermissionDecision::allow()
    } else {
        PermissionDecision::ask("write operation requires permission")
    }
}

// Re-export core error alias for tool implementers.
pub type ToolError = Error;
