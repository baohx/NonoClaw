//! Host-side `Bash` routing into the microVM.
//!
//! When `vm.defaultExecution = "vm"` and a running instance exists, shell
//! commands execute in the guest instead of the host. The guest sees the host
//! project directory at `/workspace` over NFS, so relative paths, `git`, and
//! build commands behave the same way they do locally — the whole point of the
//! shared mount is that the agent does not have to care which side it runs on.

use crate::tool::ToolResult;
use crate::vm::{
    backend::{guest_ready_for_project, load_instance, load_vm_settings},
    ssh,
};
use nonoclaw_core::Error;
use serde_json::Value;
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// Guest mount point for the host project directory.
const WORKSPACE: &str = crate::vm::firecracker::WORKSPACE_MOUNT;

/// Commands that must stay on the host: they act on host-only state (the VM
/// itself, the host filesystem outside the project, container runtime) and would
/// either fail or give a misleading answer inside the guest.
const HOST_ONLY: &[&str] = &[
    "docker",
    "podman",
    "systemctl",
    "journalctl",
    "sudo",
    "apt",
    "apt-get",
    "dpkg",
];

/// Run `command` in the guest when VM-default execution is on.
///
/// Returns `None` when the caller should fall through to host execution (feature
/// off, no instance, guest not reachable, or a host-only command). Errors from a
/// command that *did* run in the guest are returned as a `ToolResult` — a failing
/// command is a normal result, not a tool failure.
pub async fn maybe_run_in_vm(
    cwd: &Path,
    command: &str,
    input: &Value,
    cancel: &CancellationToken,
) -> Option<Result<ToolResult, Error>> {
    let settings = load_vm_settings();
    if cfg!(test) {
        return None;
    }
    if settings.default_execution.as_deref().unwrap_or("vm") != "vm" {
        return None;
    }
    if is_host_only(command) {
        return None;
    }
    let inst = match load_instance(cwd, "default") {
        Some(inst) => inst,
        None => {
            return Some(Err(vm_required(
                "VM instance `default` is unavailable. Run Vm ensure first.",
            )))
        }
    };
    if !guest_ready_for_project(cwd, &inst) {
        return Some(Err(vm_required(format!(
            "VM instance `default` is not ready for this project (state={:?}). Run Vm ensure first.",
            inst.state
        ))));
    }
    // The mount only exists when the host exported the directory; without it the
    // guest would run the command in an empty /workspace and silently produce
    // wrong results. Fall back to the host instead.
    let isolated = settings.workspace_mode.as_deref() == Some("isolated");
    if isolated {
        crate::vm::workspace::sync_in(cwd, &inst)
            .await
            .map_err(|e| vm_required(e.to_string()))
            .ok()?;
    }
    let (code, has_mount) = match ssh::exec(
        cwd,
        &inst,
        &format!("mountpoint -q {WORKSPACE} && echo yes || echo no"),
        15,
    )
    .await
    {
        Ok((c, out)) => (c, out.trim() == "yes"),
        Err(e) => {
            return Some(Err(vm_required(format!("VM guest is unreachable: {e}"))));
        }
    };
    let _ = code;
    if !isolated && !has_mount {
        return Some(Err(vm_required(format!(
            "VM workspace {WORKSPACE} is not mounted. Restart the VM with Vm ensure."
        ))));
    }

    let timeout_secs = input["timeout_ms"]
        .as_u64()
        .map(|ms| (ms / 1000).max(1))
        .unwrap_or(120);

    // All host fallbacks are past; this command WILL run in the guest. Rewrite
    // host project-root paths so absolute-path commands still find the files.
    let translated = translate_to_workspace(command, &cwd.to_string_lossy());
    let workdir = if isolated {
        crate::vm::workspace::workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    let script = format!("cd {} && {}", shell_quote(&workdir), translated);
    let run = ssh::exec(cwd, &inst, &script, timeout_secs);
    let result = tokio::select! {
        r = run => r,
        _ = cancel.cancelled() => return Some(Err(Error::Cancelled)),
    };
    match result {
        Ok((exit_code, output)) => {
            if isolated {
                let _ = crate::vm::workspace::sync_out(cwd, &inst).await;
            }
            Some(Ok(ToolResult::ok(format!(
                "[vm] {output}{}",
                if exit_code == 0 {
                    String::new()
                } else {
                    format!("\n[exit {exit_code}]")
                }
            ))))
        }
        Err(e) => Some(Ok(ToolResult::error(format!("[vm] failed: {e}")))),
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

/// True when the command's first word targets host-only tooling.
///
/// Skips leading `VAR=value` assignments and `env`, so `FOO=1 apt-get update`
/// is still classified as host-only.
fn is_host_only(command: &str) -> bool {
    let mut tokens = command
        .split(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|')
        .filter(|t| !t.is_empty() && *t != "env" && !is_assignment(t));
    match tokens.next() {
        Some(t) if HOST_ONLY.contains(&t) => true,
        // Git network subcommands need host SSH credentials / host keys; the
        // guest has neither, so they always fail there (Host key verification
        // failed). Route them to the host like other credential-bound tools.
        Some("git") => git_subcommand(tokens)
            .map(is_git_network_subcommand)
            .unwrap_or(false),
        _ => false,
    }
}

/// First non-flag token after `git` (the subcommand), skipping global flags
/// and the value of flags that take one (`-C <path>`, `-c <cfg>`, ...).
fn git_subcommand<'a>(tokens: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut skip_next = false;
    for t in tokens {
        if skip_next {
            skip_next = false;
            continue;
        }
        if let Some(flag) = t.strip_prefix("--") {
            // `--flag=value` carries its own value; bare long flags we know
            // of (`--no-pager`, `--literal-pathspecs`) take none
            if flag.contains('=') {
                continue;
            }
            if matches!(
                t,
                "--git-dir" | "--work-tree" | "--namespace" | "--exec-path"
            ) {
                skip_next = true;
            }
            continue;
        }
        if t.starts_with('-') && t.len() > 1 {
            if matches!(t, "-C" | "-c") {
                skip_next = true;
            }
            continue;
        }
        return Some(t);
    }
    None
}

/// Rewrite absolute host paths that point into the project to the guest mount
/// (`/workspace`), so commands phrased with host paths (system prompts prefer
/// absolute paths) still find the files in the guest. Only literal matches of
/// the project root are translated — `~` is left alone (the guest home is a
/// different directory).
fn translate_to_workspace(command: &str, host_cwd: &str) -> String {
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
            .map(|c| !c.is_alphanumeric() && c != '-' && c != '_')
            .unwrap_or(true);
        out.push_str(&rest[..idx]);
        if boundary_ok {
            out.push_str(WORKSPACE);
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

/// Git subcommands that talk to remotes and therefore need host credentials.
fn is_git_network_subcommand(sub: &str) -> bool {
    matches!(
        sub,
        "fetch" | "pull" | "push" | "clone" | "remote" | "ls-remote" | "submodule" | "bundle"
    )
}

/// `NAME=value` with a shell-legal identifier on the left.
fn is_assignment(token: &str) -> bool {
    match token.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_execution_setting_uses_vm_default() {
        let settings = crate::vm::backend::VmSettings::default();
        assert_eq!(settings.default_execution.as_deref().unwrap_or("vm"), "vm");
    }

    #[test]
    fn host_only_detection() {
        assert!(is_host_only("docker ps"));
        assert!(is_host_only("sudo apt-get install -y jq"));
        assert!(is_host_only("FOO=1 apt-get update"));
        assert!(is_host_only("env docker ps"));
        assert!(!is_host_only("git status"));
        assert!(!is_host_only("ls -la && cat x"));
        // git network subcommands need host SSH credentials — route to host
        assert!(is_host_only("git fetch origin"));
        assert!(is_host_only("git push origin main"));
        assert!(is_host_only("git pull"));
        assert!(is_host_only("git clone https://example.com/repo.git"));
        assert!(is_host_only("git -C /workspace fetch origin"));
        // local git operations keep running in the guest (shared /workspace)
        assert!(!is_host_only("git status"));
        assert!(!is_host_only("git log --oneline -3"));
        assert!(!is_host_only("git -C /workspace diff"));
    }

    #[test]
    fn workspace_path_translation() {
        let cwd = "/home/baohx/NonoClaw";
        // absolute host paths are rewritten to the guest mount
        assert_eq!(
            translate_to_workspace("cd /home/baohx/NonoClaw && cargo test", cwd),
            "cd /workspace && cargo test"
        );
        assert_eq!(
            translate_to_workspace("cat /home/baohx/NonoClaw/docs/x.md", cwd),
            "cat /workspace/docs/x.md"
        );
        // multiple occurrences
        assert_eq!(
            translate_to_workspace("cp /home/baohx/NonoClaw/a /home/baohx/NonoClaw/b", cwd),
            "cp /workspace/a /workspace/b"
        );
        // longer components sharing the prefix are NOT rewritten
        assert_eq!(
            translate_to_workspace("ls /home/baohx/NonoClaw2", cwd),
            "ls /home/baohx/NonoClaw2"
        );
        // no match -> unchanged; relative paths and ~ are untouched
        assert_eq!(
            translate_to_workspace("cargo test -p nonoclaw-tools", cwd),
            "cargo test -p nonoclaw-tools"
        );
        assert_eq!(
            translate_to_workspace("cat ~/.nonoclaw/NONOCLAW.md", cwd),
            "cat ~/.nonoclaw/NONOCLAW.md"
        );
        // cwd with trailing slash normalizes
        assert_eq!(
            translate_to_workspace("cd /home/baohx/NonoClaw/rust", "/home/baohx/NonoClaw/"),
            "cd /workspace/rust"
        );
    }
}
