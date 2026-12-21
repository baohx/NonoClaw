//! RecoverToolResult — restore the original text of a pruned tool result.
//!
//! Micro-compact and prune replace oversized tool results with head/tail
//! excerpts but keep the `tool_use_id`. This tool reads the original text
//! back from the session's persisted records (including entries before a
//! compaction boundary) as a NEW tool result — it never mutates history,
//! touches the frozen cache prefix, or re-executes the original tool.

use async_trait::async_trait;
use nonoclaw_core::{PermissionResult, Result};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::tool::{Tool, ToolCtx, ToolResult};

pub struct RecoverToolResultTool;

#[derive(Deserialize)]
struct RecoverInput {
    tool_use_id: String,
}

#[async_trait]
impl Tool for RecoverToolResultTool {
    fn name(&self) -> &str {
        "RecoverToolResult"
    }
    fn description(&self) -> &str {
        "Restore the original text of a pruned tool result by its tool_use_id."
    }
    fn prompt(&self) -> &str {
        "Restore the full original text of a tool result that was pruned in context (markers like \
         [micro-compact] / [middle pruned] / [aged]). Read-only: reads the persisted session \
         record; does not re-run the tool."
    }
    fn search_hint(&self) -> Option<&str> {
        Some("restore pruned tool result original text by id")
    }
    fn should_defer(&self) -> bool {
        false
    }
    fn is_read_only(&self, _: &Value) -> bool {
        true
    }
    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tool_use_id": {
                    "type": "string",
                    "description": "The tool_use id from the pruned result's marker or its ToolResult block."
                }
            },
            "required": ["tool_use_id"]
        })
    }

    async fn check_permissions(&self, _: &Value, _: &ToolCtx<'_>) -> PermissionResult {
        PermissionResult::allow()
    }

    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<ToolResult> {
        let parsed: RecoverInput = match serde_json::from_value(input) {
            Ok(v) => v,
            Err(e) => return Ok(ToolResult::error(format!("invalid input: {e}"))),
        };
        let id = parsed.tool_use_id.trim();
        if id.is_empty() {
            return Ok(ToolResult::error("tool_use_id must not be empty"));
        }
        let Some(reader) = ctx.session_reader else {
            return Ok(ToolResult::error(
                "session records are unavailable in this context (no persisted session); \
                 the original result cannot be recovered here",
            ));
        };
        match reader.tool_result(id) {
            Some(recovered) => {
                let mut data = recovered.text;
                if recovered.is_error {
                    data = format!("[original result was an error]\n{data}");
                }
                Ok(ToolResult::ok(data))
            }
            None => Ok(ToolResult::error(format!(
                "no persisted tool result found for tool_use_id '{id}'"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{RecoveredToolResult, SessionReader, ToolOptions};
    use nonoclaw_core::PermissionMode;
    use std::path::Path;

    struct FakeReader(std::collections::HashMap<String, RecoveredToolResult>);

    impl SessionReader for FakeReader {
        fn tool_result(&self, tool_use_id: &str) -> Option<RecoveredToolResult> {
            self.0.get(tool_use_id).cloned()
        }
    }

    fn options() -> ToolOptions {
        ToolOptions {
            video_models: Default::default(),
            model: "test-model".into(),
            permission_mode: PermissionMode::Default,
            is_non_interactive: true,
            max_budget_usd: None,
        }
    }

    fn ctx<'a>(
        options: &'a ToolOptions,
        cancel: &'a tokio_util::sync::CancellationToken,
        reader: Option<&'a dyn SessionReader>,
    ) -> ToolCtx<'a> {
        ToolCtx {
            cwd: Path::new("/tmp"),
            options,
            cancel,
            tool_use_id: "recover-call",
            task_scope: Some("recover-test"),
            subagent: None,
            graph_runner: None,
            question: None,
            background_registry: None,
            environment: &crate::environment::LocalEnvironment,
            session_reader: reader,
        }
    }

    #[tokio::test]
    async fn recovers_original_text_by_id() {
        let reader = FakeReader(std::collections::HashMap::from([(
            "toolu_1".to_string(),
            RecoveredToolResult {
                text: "the full original output".into(),
                is_error: false,
            },
        )]));
        let opts = options();
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = ctx(&opts, &cancel, Some(&reader));
        let out = RecoverToolResultTool
            .call(json!({"tool_use_id": "toolu_1"}), &ctx, cancel.clone())
            .await
            .unwrap();
        assert_eq!(out.data, "the full original output");
    }

    #[tokio::test]
    async fn unknown_id_is_error() {
        let reader = FakeReader(std::collections::HashMap::new());
        let opts = options();
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = ctx(&opts, &cancel, Some(&reader));
        let out = RecoverToolResultTool
            .call(json!({"tool_use_id": "missing"}), &ctx, cancel.clone())
            .await
            .unwrap();
        assert!(
            out.data.contains("no persisted tool result"),
            "unknown id must be an error result, got: {}",
            out.data
        );
    }

    #[tokio::test]
    async fn missing_session_reader_is_error() {
        let opts = options();
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = ctx(&opts, &cancel, None);
        let out = RecoverToolResultTool
            .call(json!({"tool_use_id": "any"}), &ctx, cancel.clone())
            .await
            .unwrap();
        assert!(
            out.data.contains("unavailable"),
            "missing reader must be an error result"
        );
    }

    #[tokio::test]
    async fn error_flag_is_surfaced() {
        let reader = FakeReader(std::collections::HashMap::from([(
            "e1".to_string(),
            RecoveredToolResult {
                text: "boom".into(),
                is_error: true,
            },
        )]));
        let opts = options();
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = ctx(&opts, &cancel, Some(&reader));
        let out = RecoverToolResultTool
            .call(json!({"tool_use_id": "e1"}), &ctx, cancel.clone())
            .await
            .unwrap();
        assert!(out.data.contains("[original result was an error]"));
        assert!(out.data.contains("boom"));
    }
}
