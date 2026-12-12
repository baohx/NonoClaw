//! Tool trait, registry, permission engine, and core tool implementations.
//! Mirrors `src/Tool.ts`, `src/tools/`, `src/utils/permissions/`.

pub mod background;
pub mod builtin;
pub mod environment;
pub mod executor;
pub mod mcp;
pub mod mcp_server;
pub mod memory;
pub mod permissions;
pub mod registry;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod sandbox;
pub mod sensitive;
pub mod session_index;
pub mod task_store;
pub mod tool;
pub mod vm;

pub use builtin::register_all;
pub use executor::{
    max_tool_concurrency_from_env, NoopToolHooks, PermissionResolverFuture, ToolCall,
    ToolExecutionContext, ToolExecutionResult, ToolExecutor, ToolHookRunner, ToolPermissionRequest,
    ToolPermissionResolver, ToolRiskMetadata, ToolTraceRecord, ToolTraceStage,
};
pub use mcp::{
    load_config as load_mcp_config, register as register_mcp, McpClient, McpServerConfig,
};
pub use permissions::{pattern_matches, wildcard_match, PermissionGate};
pub use registry::ToolRegistry;
pub use task_store::{TaskItem, TaskPatch, TaskStore, TodoItem};
pub use tool::{
    allow_if_read_only, matches_name, QuestionFormat, QuestionRequest, QuestionResolver,
    QuestionUrgency, RecoveredToolResult, SessionReader, SubagentRequest, SubagentRunner, Tool,
    ToolDefinition, ToolOptions, ToolResult,
};
pub use vm::tools::{VmBrowserTool, VmExecTool, VmFsTool, VmTool};

pub use background::{
    BackgroundTask, BackgroundTaskManager, BackgroundTaskRegistry,
    TaskStatus as BackgroundTaskStatus,
};
pub use builtin::{TodoStatus, TodoStore};
pub use environment::{CommandOutput, DockerEnvironment, Environment, GlobEntry, LocalEnvironment};
