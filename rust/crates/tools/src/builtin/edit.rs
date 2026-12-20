//! Edit tool. Mirrors `src/tools/FileEditTool/`. Performs exact string
//! replacement; fails when `old_string` is absent or (without `replace_all`)
//! not unique.

use async_trait::async_trait;
use nonoclaw_core::{Error, PermissionDecision, PermissionResult, Result};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::builtin::read::require_str;
use crate::environment::Environment;
use crate::tool::{Tool, ToolCtx, ToolResult};

const PROMPT: &str = "Performs exact string replacements in files.\n\nUsage:\n- You must use your `Read` tool at least once in the conversation before editing. This tool will error if you attempt an edit without reading the file.\n- When editing text from Read tool output, ensure you preserve the exact indentation (tabs/spaces) as it appears AFTER the line number prefix.\n- ALWAYS prefer editing existing files in the codebase. NEVER write new files unless explicitly required.\n- Only use emojis if the user explicitly requests it.\n- The edit will FAIL if `old_string` is not unique in the file. Either provide a larger string with more surrounding context to make it unique or use `replace_all` to change every instance of `old_string`.\n- Use `replace_all` for replacing and renaming strings across the file.";

pub struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "Edit"
    }
    fn prompt(&self) -> &'static str {
        PROMPT
    }
    fn description(&self) -> &'static str {
        "Performs exact string replacements in files."
    }
    fn snippet(&self) -> String {
        "Replace an exact string in a file (surgical edits)".to_string()
    }
    fn prompt_guidelines(&self) -> &[&str] {
        &[
            "Make each edit with the smallest sufficient old_string so the match is unambiguous.",
            "If an Edit fails, re-Read the file to confirm current content before retrying.",
        ]
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type":"string","description":"The absolute path to the file to modify"},
                "old_string": {"type":"string","description":"The text to replace"},
                "new_string": {"type":"string","description":"The text to replace it with (must be different from old_string)"},
                "hash_line": {"type":"string","description":"Hash of the line to replace (alternative to old_string; survives whitespace/indentation drift)"},
                "replace_all": {"type":"boolean","description":"Replace all occurrences of old_string (default false)"}
            },
            "required": ["file_path", "new_string"]
        })
    }

    fn is_read_only(&self, _: &Value) -> bool {
        false
    }
    fn is_concurrency_safe(&self, _: &Value) -> bool {
        false
    }
    fn is_destructive(&self, _: &Value) -> bool {
        true
    }

    async fn check_permissions(&self, _: &Value, _: &ToolCtx<'_>) -> PermissionResult {
        PermissionDecision::ask("edit a file")
    }

    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        cancel: CancellationToken,
    ) -> Result<ToolResult> {
        let file_path = require_str(&input, "file_path")?;
        let new_string = require_str(&input, "new_string")?;
        let path = ctx.environment.resolve_user_path(ctx.cwd, file_path);

        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut remote_edit = json!({
            "op": "edit", "path": crate::vm::workspace::project_path(ctx.cwd, file_path)?,
            "old_string": input["old_string"].as_str().unwrap_or_default(),
            "new_string": new_string, "replace_all": input["replace_all"].as_bool().unwrap_or(false)
        });
        if let Some(target_hash) = input["hash_line"].as_str() {
            let snapshot = crate::vm::workspace::run(ctx.cwd, json!({
                "op": "read", "path": crate::vm::workspace::project_path(ctx.cwd, file_path)?, "offset": 1, "limit": 2000
            }), &cancel).await?.ok_or_else(|| Error::Tool { tool: "VmWorkspace".into(), message: "VM workspace is required for hash_line edits".into() })?;
            let raw = snapshot["raw"].as_str().unwrap_or_default();
            let index = raw.lines().position(|line| hash_line(line) == target_hash).ok_or_else(|| Error::Tool {
                tool: "Edit".into(), message: format!("hash_line '{target_hash}' not found. Re-read the file to get current line hashes.")
            })?;
            remote_edit["line_index"] = serde_json::json!(index);
            remote_edit["expected_hash"] = snapshot["hash"].clone();
        }
        if let Some(result) = crate::vm::workspace::run(ctx.cwd, remote_edit, &cancel).await? {
            if !result["ok"].as_bool().unwrap_or(false) {
                return Ok(
                    ToolResult::error(result["error"].as_str().unwrap_or("VM edit failed")).in_vm(),
                );
            }
            return Ok(
                ToolResult::ok(format!("Successfully edited {} [vm]", path.display())).in_vm(),
            );
        }

        let bytes = ctx.environment.read_bytes(&path).await?;
        let content = String::from_utf8(bytes).map_err(|e| Error::Tool {
            tool: "Edit".into(),
            message: format!("{}: not valid UTF-8 ({e})", path.display()),
        })?;

        // Hash-line mode: find a line by content fingerprint.
        if let Some(hash) = input["hash_line"].as_str() {
            return edit_by_hash_line(ctx.environment, &path, &content, hash, new_string).await;
        }

        let old_string = require_str(&input, "old_string")?;
        let replace_all = input["replace_all"].as_bool().unwrap_or(false);

        if old_string == new_string {
            return Err(Error::Tool {
                tool: "Edit".into(),
                message: "new_string must be different from old_string".into(),
            });
        }

        let count = content.matches(old_string).count();
        if count == 0 {
            return Err(Error::Tool {
                tool: "Edit".into(),
                message: format!(
                    "old_string not found in {}. Make sure it matches exactly, including whitespace.",
                    path.display()
                ),
            });
        }
        if count > 1 && !replace_all {
            return Err(Error::Tool {
                tool: "Edit".into(),
                message: format!(
                    "old_string is not unique ({count} matches) in {}. \
                     Provide more surrounding context or set replace_all=true.",
                    path.display()
                ),
            });
        }

        let new_content = if replace_all {
            content.replace(old_string, new_string)
        } else {
            content.replacen(old_string, new_string, 1)
        };

        ctx.environment
            .write_bytes(&path, new_content.as_bytes())
            .await?;

        let short_path = path
            .strip_prefix(std::env::current_dir().unwrap_or_default())
            .unwrap_or(&path);
        Ok(ToolResult::ok(format!(
            "{} ({} occurrence{})\n-{}\n+{}",
            short_path.display(),
            if replace_all { count } else { 1 },
            if count == 1 && !replace_all { "" } else { "s" },
            old_string,
            new_string,
        )))
    }
}

/// Compute a stable hash of a line's trimmed content.  Survives whitespace
/// and indentation drift — `"  let x = 1"` and `"let x = 1"` have the same hash.
pub fn hash_line(line: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    line.trim().hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Find a line by its content hash and replace it.
async fn edit_by_hash_line(
    env: &dyn Environment,
    path: &std::path::Path,
    content: &str,
    target_hash: &str,
    new_text: &str,
) -> Result<ToolResult> {
    let lines: Vec<&str> = content.lines().collect();
    let idx = lines
        .iter()
        .position(|line| hash_line(line) == target_hash)
        .ok_or_else(|| Error::Tool {
            tool: "Edit".into(),
            message: format!(
                "hash_line '{target_hash}' not found in {}. Re-read the file to get current line hashes.",
                path.display()
            ),
        })?;

    let mut updated = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i == idx {
            updated.push_str(new_text);
        } else {
            updated.push_str(line);
        }
        updated.push('\n');
    }
    env.write_bytes(path, updated.as_bytes()).await?;
    let short = path
        .strip_prefix(std::env::current_dir().unwrap_or_default())
        .unwrap_or(path);
    Ok(ToolResult::ok(format!(
        "{} (line {idx}, hash_line)\n-{}\n+{}",
        short.display(),
        lines[idx],
        new_text,
    )))
}

#[cfg(test)]
mod tests {
    #[test]
    fn replace_single_unique() {
        let s = "foo bar baz";
        assert_eq!(s.replacen("bar", "QUX", 1), "foo QUX baz");
    }

    #[test]
    fn counts_matches() {
        assert_eq!("a a a".matches("a").count(), 3);
        assert_eq!("abc".matches("z").count(), 0);
    }
}
