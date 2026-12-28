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
pub mod project_identity;
pub mod registry;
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
pub use project_identity::{legacy_project_id, project_id, project_storage_dir};
pub use registry::ToolRegistry;
pub use task_store::{TaskItem, TaskPatch, TaskStore, TodoItem};
pub use tool::{
    allow_if_read_only, matches_name, QuestionFormat, QuestionRequest, QuestionResolver,
    QuestionUrgency, RecoveredToolResult, SessionReader, SubagentRequest, SubagentRunner, Tool,
    ToolDefinition, ToolOptions, ToolResult,
};
pub use vm::blender::VmBlenderTool;
pub use vm::tools::{VmBrowserTool, VmExecTool, VmFsTool, VmTool};

pub use background::{
    BackgroundTask, BackgroundTaskManager, BackgroundTaskRegistry,
    TaskStatus as BackgroundTaskStatus,
};
pub use builtin::{TodoStatus, TodoStore};
pub use environment::{CommandOutput, DockerEnvironment, Environment, GlobEntry, LocalEnvironment};

/// Legacy session indexes and VM screenshots accept line wrapping, stray padding
/// and unpadded tails. Keep those formats readable even on malformed input.
fn base64_decode(s: &str) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for &b in s.as_bytes() {
        let v = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return Err(format!("bad base64 byte {b:#x}")),
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Ok(out)
}
