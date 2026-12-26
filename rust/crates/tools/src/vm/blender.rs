//! Optional Blender automation inside the selected project VM.
//!
//! Blender is deliberately not part of the base image. The tool can install it
//! on demand, then run a background Python script against a project-local
//! `.blend` file. Keeping the script and outputs in the guest workspace makes
//! the first phase useful on CPU-only VMs without changing the default VM size.

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use nonoclaw_core::{Error, PermissionDecision, Result};
use serde_json::{json, Value};
use std::path::Path;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{backend::settings_for, ssh, workspace};
use crate::tool::{Tool, ToolCtx, ToolResult};

pub struct VmBlenderTool;

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn workspace_path(cwd: &Path, raw: &str) -> Result<String> {
    if raw.trim().is_empty() {
        return Err(Error::Other("Blender project paths cannot be empty".into()));
    }
    workspace::project_path(cwd, raw).map_err(|e| Error::Other(e.to_string()))
}

fn timeout_seconds(input: &Value) -> u64 {
    input["timeoutMs"]
        .as_u64()
        .unwrap_or(120_000)
        .clamp(1_000, 1_200_000)
        .div_ceil(1_000)
}

#[async_trait]
impl Tool for VmBlenderTool {
    fn name(&self) -> &str {
        "VmBlender"
    }

    fn prompt(&self) -> &str {
        "Optional Blender automation inside the project's VM. Actions: status, install, run. Blender is not installed in the base image by default. Use status first, install only when requested or needed, then run with a Python script. Input: {type:'status'|'install'|'run', script?: string, blendPath?: string, timeoutMs?: number}. blendPath is relative to the project workspace. Scripts run with blender --background and cannot access files outside the VM project workspace through this tool."
    }

    fn description(&self) -> &str {
        "Run optional CPU Blender automation inside the project VM."
    }

    fn snippet(&self) -> String {
        "Check, install, or run Blender scripts in the project VM.".into()
    }

    fn prompt_guidelines(&self) -> &[&str] {
        &[
            "Check status before installing. Installation changes only the persistent VM disk and is never automatic.",
            "Use a project-relative blendPath and write renders under the project workspace so Read can access them.",
            "This first phase is CPU/background automation. Use VmDesktop only when you need the Blender GUI.",
        ]
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["type"],
            "properties": {
                "type": {"type": "string", "enum": ["status", "install", "run"]},
                "script": {"type": "string", "description": "Blender Python script for run"},
                "blendPath": {"type": "string", "description": "Optional project-relative .blend path"},
                "timeoutMs": {"type": "integer", "minimum": 1000, "maximum": 1200000, "description": "Command timeout, default 120000 ms"}
            }
        })
    }

    fn is_read_only(&self, input: &Value) -> bool {
        input["type"] == "status"
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn check_permissions(&self, input: &Value, _ctx: &ToolCtx<'_>) -> PermissionDecision {
        if self.is_read_only(input) {
            PermissionDecision::allow()
        } else {
            PermissionDecision::ask("run Blender inside the VM")
        }
    }

    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        cancel: CancellationToken,
    ) -> Result<ToolResult> {
        let action = input["type"].as_str().unwrap_or("status");
        let isolated = settings_for(ctx.cwd).workspace_mode.as_deref() == Some("isolated");
        let (inst, _transfer) = workspace::prepare(ctx.cwd, "default", isolated).await?;
        let workdir = if isolated || super::backend::is_native(ctx.cwd) {
            workspace::workspace_root(ctx.cwd)
        } else {
            super::firecracker::WORKSPACE_MOUNT.to_string()
        };
        let seconds = timeout_seconds(&input);

        let command = match action {
            "status" => "if command -v blender >/dev/null 2>&1; then blender --version | head -n 1; else echo 'Blender is not installed in this VM'; exit 127; fi".into(),
            "install" => "apt-get update && apt-get install -y blender && blender --version | head -n 1".into(),
            "run" => {
                let script = input["script"].as_str().ok_or_else(|| {
                    Error::Other("VmBlender run requires a Python script".into())
                })?;
                if script.is_empty() || script.len() > 512 * 1024 {
                    return Err(Error::Other(
                        "Blender script must be between 1 byte and 512 KiB".into(),
                    ));
                }
                let script_path = format!("/tmp/nonoclaw-blender-{}.py", Uuid::new_v4().simple());
                let encoded = STANDARD.encode(script.as_bytes());
                let blend = match input["blendPath"].as_str() {
                    Some(path) => Some(workspace_path(ctx.cwd, path)?),
                    None => None,
                };
                let blend_arg = blend
                    .as_deref()
                    .map(|path| format!(" {}", shell_quote(path)))
                    .unwrap_or_default();
                format!(
                    "command -v blender >/dev/null 2>&1 || {{ echo 'Blender is not installed in this VM; use VmBlender install first'; exit 127; }}; printf '%s' {encoded} | base64 -d > {script}; cd {workdir} || exit 1; blender --background{blend_arg} --python {script}; code=$?; rm -f {script}; exit $code",
                    encoded = shell_quote(&encoded),
                    script = shell_quote(&script_path),
                    workdir = shell_quote(&workdir),
                )
            }
            other => return Ok(ToolResult::error(format!("unknown Blender action {other:?}"))),
        };

        let (code, output) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            reply = ssh::exec_network(ctx.cwd, &inst, &command, seconds) => reply.map_err(Error::Other)?,
        };
        if action == "run" && isolated {
            // Background Blender renders are guest writes in isolated mode.
            // Reconcile them immediately so the result is available to the
            // host project and the next tool call sees one consistent tree.
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                result = super::sync::reconcile(ctx.cwd, &inst) => result?,
            }
        }
        let prefix = match action {
            "status" => "Blender status",
            "install" => "Blender installation",
            _ => "Blender script",
        };
        if code == 0 {
            Ok(ToolResult::ok(format!(
                "{prefix} succeeded in VM.\n{output}"
            )))
        } else {
            Ok(ToolResult::error(format!(
                "{prefix} failed with exit code {code}.\n{output}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_handles_python_content() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn timeout_is_bounded() {
        assert_eq!(timeout_seconds(&json!({"timeoutMs": 1})), 1);
        assert_eq!(timeout_seconds(&json!({"timeoutMs": 1_200_001})), 1200);
    }
}
