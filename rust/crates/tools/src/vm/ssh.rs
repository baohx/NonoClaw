//! Host↔guest SSH channel: exec / put / get, using the system `ssh` binary.
//!
//! A single ed25519 keypair in the global VM assets dir is shared by all
//! instances: its public half is baked into the base rootfs at build time
//! (scripts/vm/build-image.sh), so every instance cloned from it accepts it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;

use super::backend::{guest_ip_for, instance_dir, vm_assets_dir, VmInstance};

/// Generate the global keypair if missing (idempotent).
pub fn ensure_key(_cwd: &Path, _name: &str) -> Result<(), String> {
    let dir = vm_assets_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let key = dir.join("ssh_key");
    if key.exists() {
        return Ok(());
    }
    let out = std::process::Command::new("ssh-keygen")
        .args([
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            &format!("nonoclaw-vm-global"),
            "-f",
        ])
        .arg(&key)
        .output()
        .map_err(|e| format!("ssh-keygen missing: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    Ok(())
}

/// Guest-side user (root on the nocloud image).
pub const VM_USER: &str = "root";

/// Per-instance known_hosts file: first connect pins the guest's host key
/// (TOFU), later connects fail on mismatch — a different guest reusing the
/// slot's IP/port (or a hijacked tap) is caught instead of silently trusted.
/// Lives in the per-project instance dir so it survives instance restarts and
/// stays out of the user's personal known_hosts.
fn known_hosts_path(cwd: &Path, inst: &VmInstance) -> PathBuf {
    instance_dir(cwd, &inst.name).join("known_hosts")
}

pub(super) fn base_ssh_args(cwd: &Path, inst: &VmInstance) -> Vec<String> {
    let key = vm_assets_dir().join("ssh_key");
    let ip = ssh_host_for(inst);
    vec![
        // Strict guest identity: accept our pinned key, no password prompts.
        "-i".into(),
        key.to_string_lossy().into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        format!(
            "UserKnownHostsFile={}",
            known_hosts_path(cwd, inst).to_string_lossy()
        ),
        "-o".into(),
        "LogLevel=ERROR".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-p".into(),
        ssh_port_for(inst).to_string(),
        format!("{VM_USER}@{ip}"),
    ]
}

/// scp shares every ssh option EXCEPT the port flag: ssh uses `-p PORT` but
/// scp uses `-P PORT`. Reusing the ssh args verbatim makes scp read `-p` as
/// its "preserve mode" flag and treat the bare port number as a source file
/// (`scp: stat local "22"`). This builder swaps the flag and drops the
/// trailing `user@host` (callers append host-qualified paths themselves).
fn scp_opts(cwd: &Path, inst: &VmInstance) -> Vec<String> {
    base_ssh_args(cwd, inst)
        .into_iter()
        .filter(|a| !a.starts_with(&format!("{VM_USER}@")))
        .map(|a| if a == "-p" { "-P".to_string() } else { a })
        .collect()
}

pub(super) fn ssh_host_for(inst: &VmInstance) -> String {
    match inst.backend {
        super::backend::VmBackend::Firecracker => guest_ip_for(inst.slot),
        // QEMU hostfwd binds on 127.0.0.1
        super::backend::VmBackend::Qemu => "127.0.0.1".into(),
    }
}

pub(super) fn ssh_port_for(inst: &VmInstance) -> u16 {
    match inst.backend {
        // direct L3 → guest port 22
        super::backend::VmBackend::Firecracker => 22,
        super::backend::VmBackend::Qemu => inst.ssh_port,
    }
}

// Never embed host credentials, paths or query parameters in guest commands.
fn guest_network(
    backend: &super::backend::VmBackend,
    route: nonoclaw_api::network::Route,
) -> (Vec<String>, String) {
    use nonoclaw_api::network::Route;
    let mut args = vec![];
    let blocked = "http://127.0.0.1:0".to_string();
    let address = match route {
        Route::Environment => return (args, String::new()),
        Route::Direct => {
            return (
                args,
                "unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY; ".into(),
            )
        }
        Route::Blocked => blocked,
        Route::Proxy(url) => {
            let host = url.host_str().unwrap_or_default();
            let port = url.port_or_known_default().unwrap_or(0);
            let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
            if !url.username().is_empty()
                || url.password().is_some()
                || port == 0
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
            {
                blocked
            } else if !local {
                format!("{}://{host}:{port}", url.scheme())
            } else if url.scheme() == "https" {
                // Rewriting the hostname would invalidate TLS verification.
                blocked
            } else if matches!(backend, super::backend::VmBackend::Qemu) && host != "[::1]" {
                format!("{}://10.0.2.2:{port}", url.scheme())
            } else {
                let guest_port = 30000 + (uuid::Uuid::new_v4().as_u128() % 30000);
                args.extend([
                    "-o".into(),
                    "ExitOnForwardFailure=yes".into(),
                    "-R".into(),
                    format!("127.0.0.1:{guest_port}:{host}:{port}"),
                ]);
                format!("{}://127.0.0.1:{guest_port}", url.scheme())
            }
        }
    };
    let bypass = "localhost,127.0.0.1,::1";
    (args,format!("export http_proxy={address} https_proxy={address} all_proxy={address} HTTP_PROXY={address} HTTPS_PROXY={address} ALL_PROXY={address} NO_PROXY={bypass} no_proxy={bypass}; "))
}

pub(super) fn network_args(cwd: &Path, inst: &VmInstance, script: &str) -> Vec<String> {
    let (mut args, prefix) = guest_network(&inst.backend, nonoclaw_api::network::route());
    args.extend(base_ssh_args(cwd, inst));
    args.push(format!("{prefix}{script}"));
    args
}

pub(super) async fn exec_network(
    cwd: &Path,
    inst: &VmInstance,
    command: &str,
    timeout_secs: u64,
) -> Result<(i32, String), String> {
    run(network_args(cwd, inst, command), timeout_secs).await
}

/// Run a command inside the guest, returning (exit_code, combined_output).
pub async fn exec(
    cwd: &Path,
    inst: &VmInstance,
    command: &str,
    timeout_secs: u64,
) -> Result<(i32, String), String> {
    let mut args = base_ssh_args(cwd, inst);
    args.push(command.to_owned());
    run(args, timeout_secs).await
}

async fn run(args: Vec<String>, timeout_secs: u64) -> Result<(i32, String), String> {
    let mut cmd = Command::new("ssh");
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), cmd.output())
        .await
        .map_err(|_| format!("SSH exec timed out after {timeout_secs}s"))?
        .map_err(|e| format!("ssh failed: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    Ok((out.status.code().unwrap_or(-1), text))
}

// Use a private guest temporary file. No shared directory or host path is exposed.
const SAVE_SCREENSHOT: &str = r#"set -eu
umask 077
file=$(mktemp /tmp/nonoclaw-shot-XXXXXXXX.png)
trap 'rm -f "$file"' EXIT
cat > "$file"
test "$(wc -c < "$file")" -eq SIZE
printf '%s' "$file"
trap - EXIT"#;

pub(super) async fn save_screenshot(
    cwd: &Path,
    inst: &VmInstance,
    bytes: &[u8],
) -> Result<String, String> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let output = tokio::time::timeout(Duration::from_secs(20), async {
        let mut child = Command::new("ssh")
            .args(base_ssh_args(cwd, inst))
            .arg(SAVE_SCREENSHOT.replace("SIZE", &bytes.len().to_string()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        child.stdin.take().unwrap().write_all(bytes).await?;
        child.wait_with_output().await
    })
    .await
    .map_err(|_| "VM screenshot transfer timed out".to_string())?
    .map_err(|e| e.to_string())?;
    let path = String::from_utf8(output.stdout).map_err(|e| e.to_string())?;
    if output.status.success()
        && path
            .strip_prefix("/tmp/nonoclaw-shot-")
            .and_then(|s| s.strip_suffix(".png"))
            .is_some_and(|id| id.len() == 8 && id.bytes().all(|c| c.is_ascii_alphanumeric()))
    {
        Ok(path)
    } else {
        Err("Could not save screenshot in VM".into())
    }
}

/// Upload a file/dir via `scp -r` (or `ssh cat >` for single small files).
pub async fn put(cwd: &Path, inst: &VmInstance, local: &Path, remote: &str) -> Result<(), String> {
    let local_str = local.to_string_lossy().to_string();
    let is_dir = local.is_dir();
    let remote_path = if is_dir && !remote.ends_with('/') {
        format!("{remote}/")
    } else {
        remote.to_string()
    };
    let mut cmd = Command::new("scp");
    cmd.arg("-r")
        .args(scp_opts(cwd, inst))
        .arg(&local_str)
        // Remote destination needs the `user@host:` prefix, otherwise scp
        // treats it as a second local path (bogus "Permission denied" on /root)
        // and defaults to the local login user instead of the guest's root.
        .arg(format!("{VM_USER}@{}:{remote_path}", ssh_host_for(inst)))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(180), cmd.output())
        .await
        .map_err(|_| "scp put timed out (180s)".to_string())?
        .map_err(|e| format!("scp failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    Ok(())
}

/// Download a file from the guest. Images come back as bytes for the tool
/// layer to decide text-vs-image presentation.
pub async fn get(cwd: &Path, inst: &VmInstance, remote: &str, local: &Path) -> Result<(), String> {
    let mut cmd = Command::new("scp");
    // VM workspace sync downloads a project directory. `scp` treats a
    // directory as a non-regular file unless recursive mode is enabled.
    // `-r` is also valid for the single-file callers, so keeping it here
    // makes the helper safe for both forms.
    cmd.arg("-r")
        .args(scp_opts(cwd, inst))
        .arg(format!("{VM_USER}@{}:{remote}", ssh_host_for(inst)))
        .arg(local)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(180), cmd.output())
        .await
        .map_err(|_| "scp get timed out (180s)".to_string())?
        .map_err(|e| format!("scp failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    Ok(())
}

/// Where downloaded files land on the host (per-instance spool).
pub fn spool_dir(cwd: &Path, name: &str) -> PathBuf {
    crate::vm::backend::vm_shared_root(cwd)
        .join(name)
        .join("spool")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::backend::{VmBackend, VmState};

    fn inst(slot: u16) -> VmInstance {
        VmInstance {
            name: format!("inst-{slot}"),
            backend: VmBackend::Qemu,
            state: VmState::Running,
            slot,
            cpus: 2,
            mem_mb: 512,
            disk_mb: 1024,
            image: "base".into(),
            created_at: 0,
            updated_at: 0,
            ssh_port: 2222,
            cdp_port: 0,
            vnc_port: 0,
            started_project: None,
            pending_migration: None,
        }
    }

    #[test]
    fn guest_proxy_is_scoped_and_credential_free() {
        use nonoclaw_api::network::Route;
        let local = Route::Proxy("http://127.0.0.1:20171".parse().unwrap());
        let (args, script) = guest_network(&VmBackend::Qemu, local.clone());
        assert!(args.is_empty() && script.contains("https_proxy=http://10.0.2.2:20171"));
        let (args, script) = guest_network(&VmBackend::Firecracker, local);
        assert!(
            args.last().unwrap().ends_with(":127.0.0.1:20171")
                && script.contains("https_proxy=http://127.0.0.1:")
        );
        let secret = Route::Proxy("http://user:pass@localhost:8080".parse().unwrap());
        let (args, script) = guest_network(&VmBackend::Qemu, secret);
        assert!(args.is_empty() && !script.contains("pass") && script.contains("127.0.0.1:0"));
        assert!(guest_network(&VmBackend::Qemu, Route::Direct)
            .1
            .starts_with("unset "));
    }

    #[test]
    fn ssh_args_use_tofu_known_hosts_per_instance() {
        let cwd = std::path::Path::new("/tmp/proj");
        let args = base_ssh_args(cwd, &inst(3));
        let joined = args.join(" ");
        // TOFU: pin on first connect, refuse on mismatch — never blanket-accept.
        assert!(!joined.contains("StrictHostKeyChecking=no"), "{joined}");
        assert!(
            joined.contains("StrictHostKeyChecking=accept-new"),
            "{joined}"
        );
        // known_hosts is per-instance, not /dev/null and not the user's file.
        assert!(!joined.contains("/dev/null"), "{joined}");
        let expected = instance_dir(cwd, "inst-3").join("known_hosts");
        assert!(
            joined.contains(expected.to_str().unwrap()),
            "{joined} lacks {expected:?}"
        );
        // BatchMode stays on: no interactive prompts.
        assert!(joined.contains("BatchMode=yes"), "{joined}");
    }

    #[test]
    fn known_hosts_path_is_per_instance() {
        let cwd = std::path::Path::new("/tmp/proj");
        assert_ne!(
            known_hosts_path(cwd, &inst(1)),
            known_hosts_path(cwd, &inst(2)),
            "each instance pins its own guest identity"
        );
    }
}
