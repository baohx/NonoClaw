//! Host-side `Bash` routing into the microVM.
//!
//! Commands run in the bound project's mounted, synchronized or native workspace.

use crate::tool::ToolResult;
use crate::vm::{backend, ssh};
use nonoclaw_core::Error;
use serde_json::Value;
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// Guest mount point for the host project directory.
const WORKSPACE: &str = crate::vm::firecracker::WORKSPACE_MOUNT;

/// Only explicit host mode permits host execution. VM errors stay errors.
pub async fn maybe_run_in_vm(
    cwd: &Path,
    command: &str,
    input: &Value,
    cancel: &CancellationToken,
) -> Option<Result<ToolResult, Error>> {
    let settings = backend::settings_for(cwd);
    let native = backend::is_native(cwd);
    if !native && (cfg!(test) || !settings.vm_mode()) {
        return None;
    }
    let isolated = native || settings.workspace_mode.as_deref() == Some("isolated");
    let (inst, _transfer) = match super::workspace::prepare(cwd, "default", isolated).await {
        Ok(prepared) => prepared,
        Err(e) => return Some(Err(e)),
    };
    if !isolated {
        match ssh::exec(cwd, &inst, &format!("mountpoint -q {WORKSPACE}"), 15).await {
            Ok((0, _)) => (),
            Ok(_) => {
                return Some(Err(vm_required(format!(
                    "VM workspace {WORKSPACE} is not mounted"
                ))))
            }
            Err(e) => return Some(Err(vm_required(e))),
        }
    }

    let timeout_secs = input["timeout_ms"]
        .as_u64()
        .map(|ms| (ms / 1000).max(1))
        .unwrap_or(120);

    let workdir = if isolated {
        crate::vm::workspace::workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    let translated = translate_to_workspace(command, &cwd.to_string_lossy(), &workdir);
    let dir = shell_quote(&workdir);
    let script = format!("cd {dir} || exit 1\n[ \"$(pwd -P)\" = {dir} ] || exit 1\n{translated}");
    let run = ssh::exec_network(cwd, &inst, &script, timeout_secs);
    let result = tokio::select! {
        r = run => r,
        _ = cancel.cancelled() => return Some(Err(Error::Cancelled)),
    };
    match result {
        Ok((exit_code, output)) => {
            if isolated && !native {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Some(Err(Error::Cancelled)),
                    result = super::sync::reconcile(cwd, &inst) => {
                        if let Err(e) = result {
                            return Some(Err(vm_required(e.to_string())));
                        }
                    }
                }
            }
            Some(Ok(ToolResult::ok(format!(
                "[vm] {output}{}",
                if exit_code == 0 {
                    String::new()
                } else {
                    format!("\n[exit {exit_code}]")
                }
            ))
            .in_vm()))
        }
        Err(e) => Some(Err(vm_required(format!("[vm] failed: {e}")))),
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn vm_required(message: impl Into<String>) -> Error {
    Error::Tool {
        tool: "Bash".into(),
        message: message.into(),
    }
}

/// Rewrite absolute host paths that point into the project to the guest mount
/// (`/workspace`), so commands phrased with host paths (system prompts prefer
/// absolute paths) still find the files in the guest. Only literal matches of
/// the project root are translated — `~` is left alone (the guest home is a
/// different directory).
pub fn translate_to_workspace(command: &str, host_cwd: &str, workdir: &str) -> String {
    let cwd = host_cwd.trim_end_matches('/');
    if cwd.len() < 2 || !command.contains(cwd) {
        return command.to_string();
    }
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    while let Some(idx) = rest.find(cwd) {
        let after = &rest[idx + cwd.len()..];
        // Word boundary: the next char must not extend the path component
        // (`/x/NonoClaw2` must not match a cwd of `/x/NonoClaw`).
        let boundary_ok = after
            .chars()
            .next()
            .map(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '.'))
            .unwrap_or(true);
        out.push_str(&rest[..idx]);
        if boundary_ok {
            out.push_str(workdir);
        } else {
            // False positive: a longer path component shares the prefix; keep
            // the host text as-is and continue scanning after it.
            out.push_str(cwd);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_execution_setting_uses_vm_default() {
        let settings = crate::vm::backend::VmSettings::default();
        assert!(settings.vm_mode());
        let mut settings = settings;
        settings.default_execution = Some("host".into());
        assert!(!settings.vm_mode());
        settings.default_execution = Some("vm".into());
        assert!(settings.vm_mode());
    }

    #[test]
    fn workspace_path_translation() {
        assert_eq!(
            translate_to_workspace("cat /home/proj/a", "/home/proj", "/workspace/proj"),
            "cat /workspace/proj/a"
        );
        let cwd = "/home/baohx/NonoClaw";
        // absolute host paths are rewritten to the guest mount
        assert_eq!(
            translate_to_workspace("cd /home/baohx/NonoClaw && cargo test", cwd, WORKSPACE),
            "cd /workspace && cargo test"
        );
        assert_eq!(
            translate_to_workspace("cat /home/baohx/NonoClaw/docs/x.md", cwd, WORKSPACE),
            "cat /workspace/docs/x.md"
        );
        // multiple occurrences
        assert_eq!(
            translate_to_workspace(
                "cp /home/baohx/NonoClaw/a /home/baohx/NonoClaw/b",
                cwd,
                WORKSPACE
            ),
            "cp /workspace/a /workspace/b"
        );
        // longer components sharing the prefix are NOT rewritten
        assert_eq!(
            translate_to_workspace("ls /home/baohx/NonoClaw2", cwd, WORKSPACE),
            "ls /home/baohx/NonoClaw2"
        );
        assert_eq!(
            translate_to_workspace("ls /home/baohx/NonoClaw.old", cwd, WORKSPACE),
            "ls /home/baohx/NonoClaw.old"
        );
        // no match -> unchanged; relative paths and ~ are untouched
        assert_eq!(
            translate_to_workspace("cargo test -p nonoclaw-tools", cwd, WORKSPACE),
            "cargo test -p nonoclaw-tools"
        );
        assert_eq!(
            translate_to_workspace("cat ~/.nonoclaw/NONOCLAW.md", cwd, WORKSPACE),
            "cat ~/.nonoclaw/NONOCLAW.md"
        );
        // cwd with trailing slash normalizes
        assert_eq!(
            translate_to_workspace(
                "cd /home/baohx/NonoClaw/rust",
                "/home/baohx/NonoClaw/",
                WORKSPACE
            ),
            "cd /workspace/rust"
        );
    }
}
