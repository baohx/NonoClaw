//! Structured file operations executed inside the selected VM workspace.
use crate::vm::{backend, ready_instance, ssh};
use nonoclaw_core::{Error, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

// The desktop watcher and tools share a single per-instance baseline.
// Hold through execution and sync-out, not just the upload.
pub(super) static TRANSFER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// Keep the guard in the caller through the operation and any write-back.
pub(super) async fn prepare(
    cwd: &Path,
    name: &str,
    isolated: bool,
) -> Result<(
    super::VmInstance,
    Option<tokio::sync::MutexGuard<'static, ()>>,
)> {
    let guard = if isolated {
        Some(TRANSFER.lock().await)
    } else {
        None
    };
    let inst = ready_instance(cwd, name).await.map_err(unavailable)?;
    if isolated && !backend::is_native(cwd) {
        super::sync::reconcile(cwd, &inst).await?;
    }
    Ok((inst, guard))
}

const WORKSPACE: &str = "/workspace";

// Isolated VMs need the source tree and user-authored assets. Dependency
// installs, compiler outputs, caches, and NonoClaw's own state are either
// reproducible or private to the host. Copying them made small projects fill
// an 8 GiB guest disk before the agent could start working.
pub(super) const SYNC_EXCLUDED_DIRS: &[&str] = &[
    ".git",
    "release",
    ".nonoclaw",
    "node_modules",
    "target",
    ".cache",
    "coverage",
    ".next",
    ".code-review-graph",
];

pub(super) fn is_sync_excluded(name: &std::ffi::OsStr) -> bool {
    SYNC_EXCLUDED_DIRS
        .iter()
        .any(|excluded| name == std::ffi::OsStr::new(excluded))
}

/// Validate a relative path before it is taken from a sync manifest. This is
/// deliberately shared by file tools and reconciliation so old manifests
/// cannot reintroduce excluded metadata such as `.nonoclaw/plans`.
pub(super) fn is_sync_path_allowed(path: &str) -> bool {
    !path.split('/').any(|part| {
        part.is_empty()
            || part == "."
            || part == ".."
            || part.contains(['\\', ':', '\0'])
            || part.starts_with(".nonoclaw-sync-")
            || is_sync_excluded(part.as_ref())
    })
}

fn isolated(settings: &crate::vm::VmSettings) -> bool {
    settings.workspace_mode.as_deref() == Some("isolated")
}

pub fn workspace_root(cwd: &Path) -> String {
    let name = cwd
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project");
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("/workspace/{safe}")
}

fn host_path_for_input(cwd: &Path, raw: &str, isolated: bool) -> PathBuf {
    let guest_root = if isolated {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    let raw_path = Path::new(raw);
    if raw_path.is_absolute() {
        if raw_path == Path::new(&guest_root) {
            return cwd.to_path_buf();
        }
        if let Ok(relative) = raw_path.strip_prefix(&guest_root) {
            return cwd.join(relative);
        }
        return raw_path.to_path_buf();
    }

    // Older isolated-mode Glob responses used `project-name/file` after
    // stripping only `/workspace/`. Accept that shape while the model's
    // context still contains it, but keep ordinary project-relative paths
    // unchanged when they already resolve on the host.
    if isolated {
        let guest_name = guest_root.strip_prefix("/workspace/").unwrap_or_default();
        if !guest_name.is_empty()
            && raw_path.starts_with(guest_name)
            && !cwd.join(raw_path).exists()
        {
            if let Ok(relative) = raw_path.strip_prefix(guest_name) {
                return cwd.join(relative);
            }
        }
    }
    cwd.join(raw_path)
}

pub fn display_guest_path(cwd: &Path, path: &str, isolated: bool) -> String {
    let root = if isolated {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    path.strip_prefix(&format!("{root}/"))
        .or_else(|| path.strip_prefix(&root))
        .unwrap_or(path)
        .trim_start_matches('/')
        .to_string()
}

pub fn display_guest_search_output(cwd: &Path, output: &str, isolated: bool) -> String {
    let root = if isolated {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    let prefix = format!("{root}/");
    output
        .lines()
        .map(|line| {
            if let Some(rest) = line.strip_prefix(&prefix) {
                rest.to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

const PY: &str = include_str!("workspace.py");

/// The host path is only an identity for native projects. Never resolve or
/// probe relative paths there, even to remove a repeated project name.
fn native_path(cwd: &Path, raw: &str) -> Result<String> {
    use std::path::Component;
    let root = workspace_root(cwd);
    let path = Path::new(raw);
    let relative = if path.is_absolute() {
        path.strip_prefix(&root)
            .or_else(|_| path.strip_prefix(cwd))
            .map_err(|_| unavailable("path outside the current VM project"))?
    } else {
        path
    };
    let mut safe = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(p)
                if p != ".git" && !p.to_string_lossy().starts_with(".nonoclaw-sync-") =>
            {
                safe.push(p)
            }
            Component::CurDir => (),
            Component::ParentDir if safe.pop() => (),
            _ => {
                return Err(unavailable(
                    "path outside the current VM project or reserved by Git",
                ))
            }
        }
    }
    if crate::sensitive::sensitive_name(&safe) {
        return Err(unavailable(
            "VM file tools refuse paths that may contain credentials",
        ));
    }
    Ok(if safe.as_os_str().is_empty() {
        root
    } else {
        Path::new(&root).join(safe).to_string_lossy().into_owned()
    })
}

fn mapped_path(cwd: &Path, raw: &str, isolated_mode: bool, native: bool) -> Result<String> {
    if native {
        return native_path(cwd, raw);
    }
    let path = host_path_for_input(cwd, raw, isolated_mode);
    let path = path.canonicalize().unwrap_or(path);
    let relative = path
        .strip_prefix(cwd)
        .map_err(|_| unavailable("VM file tools only allow paths inside the current project"))?;
    let root = if isolated_mode {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    Ok(format!("{root}/{}", relative.display()))
}

pub fn project_path(cwd: &Path, raw: &str) -> Result<String> {
    mapped_path(
        cwd,
        raw,
        isolated(&backend::settings_for(cwd)),
        backend::is_native(cwd),
    )
}

/// Resolve a local workspace path with the same containment and credential
/// checks used by VM-backed file tools. This is used by local-only readers
/// such as LSP, which must not turn an absolute path into an arbitrary host
/// file read when no VM backend is active.
pub fn local_path(cwd: &Path, raw: &str) -> Result<PathBuf> {
    let root = cwd
        .canonicalize()
        .map_err(|e| unavailable(format!("workspace is unavailable: {e}")))?;
    let candidate = host_path_for_input(&root, raw, false);
    let path = candidate
        .canonicalize()
        .map_err(|e| unavailable(format!("path is unavailable: {e}")))?;
    if !path.starts_with(&root) {
        return Err(unavailable(
            "path outside the current project is not allowed",
        ));
    }
    if crate::sensitive::is_sensitive_path(&path) {
        return Err(unavailable(
            "paths that may contain credentials are not allowed",
        ));
    }
    Ok(path)
}

async fn instruction_lock<'a>(
    lock: &'a tokio::sync::Mutex<()>,
    cancel: &CancellationToken,
) -> Result<tokio::sync::MutexGuard<'a, ()>> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        guard = lock.lock() => Ok(guard),
    }
}

/// Fetch project guidance only from the active guest. Never fall back to
/// files left in the old checkout after migration.
pub async fn native_instructions(
    cwd: &Path,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<std::collections::BTreeMap<String, String>> {
    if !backend::is_native(cwd) {
        return Err(unavailable("requires native workspace"));
    }
    let _transfer = instruction_lock(&TRANSFER, cancel).await?;
    let inst = {
        let _lifecycle = instruction_lock(&backend::VM_LIFECYCLE_LOCK, cancel).await?;
        // Once startup begins, finish the transition before releasing its locks.
        super::tools::ready_instance_locked(cwd, "default")
            .await
            .map_err(unavailable)?
    };
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let root = workspace_root(cwd);
    let request = serde_json::json!({"version":1, "op":"instructions","native":true,
        "root":root,"path":root,"relative":"","limit":limit.saturating_mul(4)});
    let response = execute(cwd, &inst, &request, cancel).await?;
    serde_json::from_value(response["files"].clone())
        .map_err(|_| unavailable("failed to load VM project rules"))
}

pub async fn run(
    cwd: &Path,
    mut request: Value,
    cancel: &CancellationToken,
) -> Result<Option<Value>> {
    let settings = backend::settings_for(cwd);
    let native = backend::is_native(cwd);
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let isolated = native || isolated(&settings);
    let key = match request["op"].as_str() {
        Some("glob" | "grep") => "base",
        Some("read" | "write" | "edit") => "path",
        _ => return Err(unavailable("unknown workspace operation")),
    };
    let raw = request[key]
        .as_str()
        .ok_or_else(|| unavailable("missing VM workspace path"))?;
    // Validate the requested scope before either route, including local writes.
    let path = mapped_path(cwd, raw, isolated, native)?;
    if !native && (cfg!(test) || !settings.vm_mode()) {
        return Ok(None);
    }
    let root = workspace_root(cwd);
    let relative = path
        .strip_prefix(&format!("{root}/"))
        .unwrap_or("")
        .to_owned();
    request[key] = Value::String(path);
    request["version"] = Value::from(1);
    let sync_write =
        isolated && !native && matches!(request["op"].as_str(), Some("write" | "edit"));
    if sync_write
        && (!is_sync_path_allowed(&relative)
            || relative.is_empty()
            || crate::sensitive::is_sensitive_path(&cwd.join(&relative)))
    {
        return Err(unavailable("file excluded from isolated workspace sync"));
    }
    let (inst, _transfer) = prepare(cwd, "default", isolated).await?;
    if native || sync_write {
        request["root"] = Value::String(root);
        request["relative"] = Value::String(relative.clone());
        request["native"] = Value::Bool(native);
        request["exclude"] = if native {
            serde_json::json!([".git"])
        } else {
            serde_json::json!(SYNC_EXCLUDED_DIRS)
        };
    }
    if sync_write {
        let expected = super::sync::expected(cwd, &inst, &relative)?;
        if !request["expected_hash"].is_null() && request["expected_hash"] != expected {
            return Err(unavailable("file changed since read"));
        }
        request["expected_hash"] = expected;
    }
    let value = execute(cwd, &inst, &request, cancel).await?;
    if sync_write {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = super::sync::reconcile(cwd, &inst) => result?,
        }
        if value["ok"] == true && value["hash"] != super::sync::expected(cwd, &inst, &relative)? {
            return Err(unavailable(
                "Concurrent host save took precedence. Re-read the file before editing again.",
            ));
        }
    }
    if value["ok"] != true {
        return Err(unavailable(
            value["error"]
                .as_str()
                .unwrap_or("VM file operation failed"),
        ));
    }
    Ok(Some(value))
}

// Stream the request on stdin. File contents must never be part of the SSH
// command line (visible in process listings and subject to argv size limits).
async fn execute(
    cwd: &Path,
    inst: &super::VmInstance,
    request: &Value,
    cancel: &CancellationToken,
) -> Result<Value> {
    use std::{process::Stdio, time::Duration};
    use tokio::{io::AsyncWriteExt, process::Command};
    let helper = include_str!("sync_guest.py")
        .split_once("if __name__ ==")
        .unwrap()
        .0;
    let script = shell_quote(&format!("{helper}\n{PY}"));
    let data = serde_json::to_vec(request).map_err(|e| unavailable(e.to_string()))?;
    let run = async {
        let mut child = Command::new("ssh")
            .args(ssh::base_ssh_args(cwd, inst))
            .arg(format!("python3 -I -c {script}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let (_, output) = tokio::try_join!(
            async move { stdin.write_all(&data).await },
            child.wait_with_output(),
        )?;
        Ok::<_, std::io::Error>(output)
    };
    let output = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(120), run) =>
            result.map_err(|_| unavailable("VM workspace timed out"))?.map_err(|e| unavailable(e.to_string()))?,
        _ = cancel.cancelled() => return Err(Error::Cancelled),
    };
    if !output.status.success() {
        return Err(unavailable(format!(
            "VM workspace exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| unavailable(format!("invalid VM workspace response: {e}")))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn unavailable(message: impl Into<String>) -> Error {
    Error::Tool {
        tool: "VmWorkspace".into(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_rules_cancel_while_waiting_for_transfer() {
        let _guard = TRANSFER.lock().await;
        let cancel = CancellationToken::new();
        let load = instruction_lock(&TRANSFER, &cancel);
        tokio::pin!(load);
        tokio::select! {
            biased;
            _ = &mut load => panic!("must wait for transfer"),
            _ = tokio::task::yield_now() => cancel.cancel(),
        }
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(1), load).await,
            Ok(Err(Error::Cancelled))
        ));
    }

    #[test]
    fn native_paths_do_not_probe_the_host_or_strip_real_directory_names() {
        let cwd = Path::new("/empty/anchor/sample");
        for path in [
            "./sample/src/main.rs",
            "/workspace/sample/sample/src/main.rs",
            "/empty/anchor/sample/sample/src/main.rs",
            "sample/other/../src/main.rs",
        ] {
            assert_eq!(
                native_path(cwd, path).unwrap(),
                "/workspace/sample/sample/src/main.rs"
            );
        }
        assert_eq!(native_path(cwd, ".").unwrap(), "/workspace/sample");
        assert_eq!(
            native_path(cwd, "node_modules/pkg/src").unwrap(),
            "/workspace/sample/node_modules/pkg/src"
        );
        for path in [
            "/etc/passwd",
            "../file",
            "/workspace/sample/../file",
            ".git/config",
            "sub/.ssh/authorized_keys",
            "file.PEM",
            "a/../.env.local",
            "/workspace/sample2/README",
        ] {
            assert!(native_path(cwd, path).is_err(), "accepted {path}");
        }
    }

    #[test]
    fn local_path_rejects_escape_and_sensitive_files() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("README.md"), "ok").unwrap();
        std::fs::write(root.path().join(".env"), "TOKEN=secret").unwrap();
        assert!(local_path(root.path(), "README.md").is_ok());
        assert!(local_path(root.path(), ".env").is_err());
        assert!(local_path(root.path(), "/etc/passwd").is_err());
        assert!(local_path(root.path(), "../passwd").is_err());
    }

    #[test]
    fn isolated_guest_paths_are_project_relative_for_display() {
        let cwd = Path::new("/tmp/todolist");
        assert_eq!(
            display_guest_path(cwd, "/workspace/todolist/src/App.tsx", true),
            "src/App.tsx"
        );
        assert_eq!(
            display_guest_search_output(
                cwd,
                "/workspace/todolist/src/App.tsx:12:const app = true\n",
                true,
            ),
            "src/App.tsx:12:const app = true"
        );
    }

    #[test]
    fn legacy_isolated_project_prefix_is_removed_when_host_path_is_missing() {
        let cwd = Path::new("/definitely-missing/todolist");
        assert_eq!(
            host_path_for_input(cwd, "todolist/src/App.tsx", true),
            cwd.join("src/App.tsx")
        );
    }

    #[test]
    fn sync_excludes_reproducible_and_private_directories() {
        for name in [
            ".nonoclaw",
            "node_modules",
            "target",
            ".cache",
            "coverage",
            ".next",
        ] {
            assert!(is_sync_excluded(std::ffi::OsStr::new(name)));
        }
        assert!(!is_sync_excluded(std::ffi::OsStr::new("src")));
    }
}
