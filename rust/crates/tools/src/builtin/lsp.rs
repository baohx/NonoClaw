//! LSP tool — code intelligence via grep-based symbol search.
//!
//! Operations: goToDefinition, findReferences, documentSymbol, workspaceSymbol.
//! Uses ripgrep (rg) for symbol search. Falls back to grep if rg is unavailable.
//! No language server installation required.

use async_trait::async_trait;
use nonoclaw_core::{Error, PermissionResult, Result};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::builtin::resolve_path;
use crate::tool::{Tool, ToolCtx, ToolResult};
use crate::vm::{project, workspace};

const PROMPT: &str = "LSP tool — code intelligence via grep-based symbol search.\n\nOperations:\n- `goToDefinition`: find where a symbol is defined using regex pattern\n- `findReferences`: find all references to a symbol\n- `documentSymbol`: list all top-level symbols (fn, struct, impl, class, def, etc.) in a file\n- `workspaceSymbol`: search for a symbol by name across the entire workspace\n\nUse `filePath`, `line`, `character` (1-based) for position-based ops. `workspaceSymbol` uses `query`.";

#[derive(Default)]
pub struct LspTool;

impl LspTool {
    pub fn new() -> Self {
        LspTool
    }
}

// The host directory for a native project contains no source files. Use the
// same checked paths and search exclusions as Read and Grep, including for MCP.
struct Navigation<'a> {
    cwd: &'a std::path::Path,
    native: bool,
    cancel: &'a CancellationToken,
}

impl Navigation<'_> {
    async fn guest(&self, request: Value) -> Result<Value> {
        workspace::run(self.cwd, request, self.cancel)
            .await?
            .ok_or_else(|| Error::Tool {
                tool: "LSP".into(),
                message: "native VM workspace unavailable".into(),
            })
    }

    async fn read(&self, file: &str) -> Result<(String, String)> {
        if self.native {
            let mut reply = self
                .guest(json!({
                    "op":"read", "path":file, "snapshot":true, "limit":0
                }))
                .await?;
            if let Value::String(content) = reply["raw"].take() {
                return Ok((reply["path"].as_str().unwrap_or(file).to_owned(), content));
            }
            return Err(Error::Tool {
                tool: "LSP".into(),
                message: "expected a text file".into(),
            });
        }
        let path = resolve_path(self.cwd, file);
        let content = std::fs::read_to_string(&path).map_err(|e| Error::Tool {
            tool: "LSP".into(),
            message: format!("read: {e}"),
        })?;
        Ok((path.display().to_string(), content))
    }

    async fn rg(&self, pattern: &str, args: &[&str]) -> Result<String> {
        if self.native {
            let reply = self
                .guest(json!({
                    "op":"grep", "base":".", "pattern":pattern, "args":args
                }))
                .await?;
            let data = reply["data"].as_str().ok_or_else(|| Error::Tool {
                tool: "LSP".into(),
                message: "invalid VM search result".into(),
            })?;
            return Ok(workspace::display_guest_search_output(self.cwd, data, true));
        }
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(RG_TIMEOUT_SECS),
            tokio::process::Command::new("rg")
                .args(args)
                .current_dir(self.cwd)
                .arg("--no-heading")
                .arg("--color=never")
                .arg("--")
                .arg(pattern)
                .arg(".")
                .output(),
        )
        .await;
        match result {
            Ok(Ok(o)) => Ok(String::from_utf8_lossy(&o.stdout).to_string()),
            Ok(Err(e)) => Err(Error::Tool {
                tool: "LSP".into(),
                message: format!("rg: {e}"),
            }),
            Err(_) => Err(Error::Tool {
                tool: "LSP".into(),
                message: "rg timed out".into(),
            }),
        }
    }
}

const RG_TIMEOUT_SECS: u64 = 15;

fn capped(mut text: String) -> String {
    if let Some((i, _)) = text.match_indices('\n').nth(39) {
        if i + 1 < text.len() {
            text.truncate(i + 1);
            text.push_str("... (truncated)");
        }
    }
    text
}

/// List symbols in a file by grepping for common patterns.
fn symbols_in_file(content: &str) -> String {
    let mut out = String::new();
    for (i, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        let is_symbol = trimmed.starts_with("fn ")
            || trimmed.starts_with("pub fn ")
            || trimmed.starts_with("struct ")
            || trimmed.starts_with("pub struct ")
            || trimmed.starts_with("enum ")
            || trimmed.starts_with("impl ")
            || trimmed.starts_with("trait ")
            || trimmed.starts_with("class ")
            || trimmed.starts_with("def ")
            || trimmed.starts_with("export ")
            || trimmed.starts_with("const ")
            || trimmed.starts_with("let ")
            || trimmed.starts_with("var ")
            || trimmed.starts_with("type ")
            || trimmed.starts_with("interface ")
            || trimmed.starts_with("mod ");
        if is_symbol {
            out.push_str(&format!("{:>6}\t{}\n", i + 1, line));
        }
    }
    if out.is_empty() {
        out = "(no symbols detected)".into();
    }
    out
}

#[async_trait]
impl Tool for LspTool {
    fn name(&self) -> &'static str {
        "LSP"
    }
    fn prompt(&self) -> &'static str {
        PROMPT
    }
    fn description(&self) -> &'static str {
        "Code intelligence: go-to-definition, find references, list symbols via ripgrep."
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "operation": {
                    "type": "string",
                    "description": "Operation: goToDefinition, findReferences, documentSymbol, workspaceSymbol",
                    "enum": ["goToDefinition", "findReferences", "documentSymbol", "workspaceSymbol"]
                },
                "filePath": { "type": "string", "description": "File path (absolute)" },
                "line": { "type": "integer", "description": "Line number (1-based)" },
                "character": { "type": "integer", "description": "Character offset (1-based)" },
                "query": { "type": "string", "description": "Symbol name or pattern to search (workspaceSymbol)" }
            },
            "required": ["operation", "filePath", "line", "character"]
        })
    }
    fn is_read_only(&self, _: &Value) -> bool {
        true
    }
    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn check_permissions(&self, _: &Value, _: &ToolCtx<'_>) -> PermissionResult {
        PermissionResult::allow()
    }

    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        cancel: CancellationToken,
    ) -> Result<ToolResult> {
        let op = input["operation"].as_str().unwrap_or("documentSymbol");
        let file_path = input["filePath"].as_str().unwrap_or("");
        let nav = Navigation {
            cwd: ctx.cwd,
            native: project::is_native(ctx.cwd),
            cancel: &cancel,
        };

        let result = match op {
            "documentSymbol" => {
                let (path, content) = nav.read(file_path).await?;
                let syms = symbols_in_file(&content);
                format!("Symbols in {path}:\n{syms}")
            }
            "workspaceSymbol" => {
                let query = input["query"].as_str().unwrap_or("");
                if query.is_empty() {
                    return Err(Error::Tool {
                        tool: "LSP".into(),
                        message: "query required for workspaceSymbol".into(),
                    });
                }
                let pattern = format!(
                    r"(fn|struct|enum|trait|impl|class|def|export|interface|mod|type|const)\s+.*{query}"
                );
                capped(nav.rg(&pattern, &["-n"]).await?)
            }
            "goToDefinition" | "findReferences" => {
                let (_, content) = nav.read(file_path).await?;
                let line = input["line"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                let definition = op == "goToDefinition";
                let word = content
                    .lines()
                    .nth(line)
                    .unwrap_or("")
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .find(|w| {
                        !w.is_empty()
                            && (definition || w.len() > 2)
                            && ![
                                "fn", "struct", "pub", "let", "const", "mut", "use", "mod", "impl",
                            ]
                            .contains(w)
                    })
                    .unwrap_or("unknown");
                if definition {
                    let pattern = format!(
                        r"^(pub\s+)?(fn|struct|enum|trait|impl|mod|type|const|static)\s+{word}\b"
                    );
                    let result = nav.rg(&pattern, &["-n"]).await?;
                    format!("Definition of '{word}':\n{result}")
                } else {
                    let result = capped(nav.rg(word, &["-n", "-w"]).await?);
                    format!("References to '{word}':\n{result}")
                }
            }
            _ => {
                return Err(Error::Tool {
                    tool: "LSP".into(),
                    message: format!("unknown operation: {op}"),
                })
            }
        };
        let result = ToolResult::ok(result);
        Ok(if nav.native { result.in_vm() } else { result })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_does_not_advertise_unimplemented_operations() {
        let schema = LspTool.input_schema();
        let ops = schema["properties"]["operation"]["enum"]
            .as_array()
            .expect("operation enum")
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            ops,
            &[
                "goToDefinition",
                "findReferences",
                "documentSymbol",
                "workspaceSymbol"
            ]
        );
        assert!(
            !ops.contains(&"hover"),
            "hover is advertised but not implemented"
        );
    }
}
