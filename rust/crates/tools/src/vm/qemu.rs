//! QEMU backend (macOS + Linux).
//!
//! Fully unprivileged: user-mode networking (slirp) + hostfwd for SSH(22) and
//! CDP(9222), no root, no vmnet entitlement needed. Acceleration: `-accel hvf`
//! on macOS aarch64/x86_64, `-accel kvm` on Linux (required).
//! Persistent rootfs is the same ext4 image as the Firecracker backend.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::process::Command;

use super::backend::{instance_dir, vm_assets_dir, VmInstance, VmSupervisor};

pub struct QemuBackend;

#[async_trait::async_trait]
impl VmSupervisor for QemuBackend {
    async fn start(&self, cwd: &Path, inst: &VmInstance) -> Result<(), String> {
        let name = &inst.name;
        let dir = instance_dir(cwd, name);
        let assets = vm_assets_dir();
        // Prefer the Debian distro bzImage (kernel-qemu.img) — it has virtio-pci
        // + PCI + ACPI, which QEMU q35 needs. The FC vmlinux (kernel.img) has
        // none of those and never finds the disk under QEMU. Fall back to
        // kernel.img for older asset sets that predate the split.
        let kernel_qemu = assets.join("kernel-qemu.img");
        let kernel = if kernel_qemu.is_file() {
            kernel_qemu
        } else {
            assets.join("kernel.img")
        };
        let rootfs = dir.join("rootfs.img");
        if !rootfs.is_file() {
            return Err(format!(
                "instance disk missing at {} — use Vm action=create first",
                rootfs.display()
            ));
        }
        let initrd = assets.join("initrd.img");
        if !kernel.is_file() || !initrd.is_file() {
            return Err(format!(
                "kernel/initrd not found under {} — run scripts/vm/build-image.sh (on Linux) first",
                assets.display()
            ));
        }
        // Same assets as the Firecracker backend: direct kernel boot with the
        // bare ext4 rootfs (no partition table — the whole virtio-blk device
        // IS the root fs, so root=/dev/vda; root=/dev/vda1 would never find
        // the partition node). DHCP: slirp serves 10.0.2.15 natively.
        let kernel_args = "root=/dev/vda rw console=ttyS0".to_string();

        // Stop any previous qemu for this instance.
        stop_qemu(&dir).await?;

        // User-mode net: guest 10.0.2.15, hostfwd to chosen free ports.
        let ssh_port = inst.ssh_port;
        let cdp_port = inst.cdp_port;
        // VNC human-viewer: hostfwd a free host port to guest 5900 (x11vnc).
        let vnc_port = if inst.vnc_port != 0 {
            inst.vnc_port
        } else {
            5900
        };
        let bin = qemu_binary()?;
        let mut cmd = Command::new(bin);
        cmd.args([
            "-machine", "q35",
            "-m", &inst.mem_mb.to_string(),
            "-smp", &inst.cpus.to_string(),
            // Origin CLI and other modern guest workloads require the CPU
            // feature set exposed by the host, including SSE4.2. KVM can
            // safely pass these features through without changing the disk.
            "-cpu", "host",
        ])
        .args(["-accel", accelerator(), "-display", "none"])
        .args([
            "-daemonize",
            "-pidfile", dir.join("qemu.pid").to_string_lossy().as_ref(),
            "-serial", format!("file:{}", dir.join("console.log").display()).as_str(),
            "-drive", &format!("file={},format=raw,if=virtio", rootfs.display()),
            "-netdev", &format!(
                "user,id=n0,hostfwd=tcp:127.0.0.1:{ssh_port}-:22,hostfwd=tcp:127.0.0.1:{cdp_port}-:9222,hostfwd=tcp:127.0.0.1:{vnc_port}-:5900"
            ),
            "-device", "virtio-net-pci,netdev=n0",
        ]);
        cmd.args([
            "-kernel",
            kernel.to_string_lossy().as_ref(),
            "-initrd",
            initrd.to_string_lossy().as_ref(),
            "-append",
            &kernel_args,
        ]);
        let out = cmd
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .map_err(|e| {
                format!("qemu spawn failed: {e} — brew install qemu / apt install qemu-system-x86")
            })?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).to_string());
        }

        // Wait for SSH.
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            // slirp accepts TCP before the guest has even loaded its kernel.
            if matches!(super::ssh::exec(cwd, inst, "true", 4).await, Ok((0, _))) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err("timeout waiting for guest SSH (120s)".into())
    }

    async fn stop(&self, cwd: &Path, inst: &VmInstance) -> Result<(), String> {
        stop_qemu(&instance_dir(cwd, &inst.name)).await
    }
}

fn read_pid(dir: &Path) -> std::io::Result<Option<i32>> {
    let raw = match fs::read_to_string(dir.join("qemu.pid")) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    raw.trim()
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 1)
        .map(Some)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid QEMU pid"))
}

pub(super) fn process_up(dir: &Path) -> bool {
    matches!(read_pid(dir), Ok(Some(pid)) if is_instance(dir, pid).unwrap_or(false))
}

#[cfg(target_os = "linux")]
fn matches_cmdline(dir: &Path, cmdline: &[u8]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut args = cmdline.split(|b| *b == 0);
    let binary = args
        .next()
        .unwrap_or_default()
        .rsplit(|b| *b == b'/')
        .next();
    binary == Some(b"qemu-system-x86_64".as_slice())
        && args.by_ref().any(|arg| arg == b"-pidfile")
        && args.next() == Some(dir.join("qemu.pid").as_os_str().as_bytes())
}

#[cfg(target_os = "linux")]
fn is_instance(dir: &Path, pid: i32) -> std::io::Result<bool> {
    match fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(cmdline) => Ok(matches_cmdline(dir, &cmdline)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(not(target_os = "linux"))]
fn is_instance(dir: &Path, pid: i32) -> std::io::Result<bool> {
    let output = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()?;
    let cmd = String::from_utf8_lossy(&output.stdout);
    Ok(cmd
        .split_whitespace()
        .next()
        .is_some_and(|exe| Path::new(exe).ends_with("qemu-system-x86_64"))
        && cmd.contains(&format!(" -pidfile {} ", dir.join("qemu.pid").display())))
}

async fn stop_qemu(dir: &Path) -> Result<(), String> {
    let Some(pid) = read_pid(dir).map_err(|e| format!("reading QEMU pid: {e}"))? else {
        return Ok(());
    };
    terminate(dir, pid)
        .await
        .map_err(|e| format!("stopping QEMU pid {pid}: {e}"))?;
    // QEMU normally removes its own pidfile. Only clean up a stale copy.
    if read_pid(dir).map_err(|e| e.to_string())? == Some(pid) {
        fs::remove_file(dir.join("qemu.pid")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn terminate(dir: &Path, pid: i32) -> std::io::Result<()> {
    use rustix::io::Errno;
    use rustix::process::{pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal};
    // Pin the process before reading /proc so PID reuse cannot redirect SIGTERM.
    let fd = match pidfd_open(Pid::from_raw(pid).unwrap(), PidfdFlags::empty()) {
        Ok(fd) => tokio::io::unix::AsyncFd::new(fd)?,
        Err(Errno::SRCH) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if !is_instance(dir, pid)? {
        return Ok(());
    }
    match pidfd_send_signal(fd.get_ref(), Signal::TERM) {
        Ok(()) => (),
        Err(Errno::SRCH) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let _ready = tokio::time::timeout(Duration::from_secs(10), fd.readable()).await??;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
async fn terminate(dir: &Path, pid: i32) -> std::io::Result<()> {
    if !is_instance(dir, pid)? {
        return Ok(());
    }
    let out = Command::new("kill").arg(pid.to_string()).output().await?;
    if !out.status.success() && is_instance(dir, pid)? {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while is_instance(dir, pid)? {
        if Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    Ok(())
}

fn accelerator() -> &'static str {
    if cfg!(target_os = "linux") {
        "kvm"
    } else if cfg!(target_os = "macos") {
        "hvf"
    } else {
        "tcg"
    }
}

fn qemu_binary() -> Result<PathBuf, String> {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &["/opt/homebrew/bin/qemu-system-x86_64", "qemu-system-x86_64"]
    } else {
        &["qemu-system-x86_64"]
    };
    for c in candidates {
        if which_exists(c).unwrap_or(false) {
            return Ok(PathBuf::from(c));
        }
    }
    Err(
        "qemu-system-x86_64 not found (brew install qemu / sudo apt install qemu-system-x86)"
            .into(),
    )
}

fn which_exists(cmd: &str) -> Result<bool, String> {
    Ok(std::process::Command::new(cmd)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn linux_requires_kvm_and_exact_qemu_instance() {
        assert_eq!(accelerator(), "kvm");
        let dir = Path::new("/tmp/a b");
        let valid = b"/usr/bin/qemu-system-x86_64\0-daemonize\0-pidfile\0/tmp/a b/qemu.pid\0";
        assert!(matches_cmdline(dir, valid));
        assert!(!matches_cmdline(Path::new("/tmp/a"), valid));
        assert!(!matches_cmdline(
            dir,
            b"other\0-pidfile\0/tmp/a b/qemu.pid\0"
        ));
        assert!(!matches_cmdline(
            dir,
            b"qemu-system-x86_64\0/tmp/a b/qemu.pid\0"
        ));
    }

    #[tokio::test]
    async fn stop_waits_for_matching_process_to_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("qemu.pid");
        // Run a disposable process with the same argv markers as a daemon.
        let mut child = Command::new("/bin/sh")
            .arg0("qemu-system-x86_64")
            .args(["-c", "read line", "-pidfile"])
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        fs::write(&path, child.id().unwrap().to_string()).unwrap();
        assert!(process_up(tmp.path()));
        stop_qemu(tmp.path()).await.unwrap();
        assert!(!child.try_wait().unwrap().unwrap().success());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn stale_pid_is_not_a_running_instance() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("qemu.pid");
        for bad in ["", "-1", "0", "1", "abc"] {
            fs::write(&path, bad).unwrap();
            assert!(!process_up(tmp.path()));
            assert!(stop_qemu(tmp.path()).await.is_err());
        }
        fs::write(&path, std::process::id().to_string()).unwrap();
        assert!(!process_up(tmp.path()));
        stop_qemu(tmp.path()).await.unwrap();
        assert!(!path.exists());
    }
}
