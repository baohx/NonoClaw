//! VM instance state, settings, and the `VmBackend` abstraction.
//!
//! Linux + KVM  → Firecracker backend (run inside a docker "jailer" container:
//!                cap-drop ALL + NET_ADMIN, /dev/kvm + /dev/net/tun passthrough,
//!                host network ns so the tap device lands on the host).
//! macOS / Linux → QEMU backend (Hypervisor.framework accel, user-mode net +
//!                hostfwd; works fully unprivileged).
//!
//! Instance directories under the per-project NonoClaw data root:
//!   rootfs.img   — the VM's persistent disk (ext4 raw, grows with use)
//!   state.json   — instance metadata (state, ports, created_at, …)
//!   fc.sock      — firecracker API socket (when running)
//!   console.log  — serial console capture
//!
//! Firecracker exports the project tree over NFS, so private state must not
//! live there: every guest could otherwise modify every other instance. Only
//! the screenshot spool remains in `<cwd>/.nonoclaw/vm`. SSH keys are global
//! assets, outside both locations.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

pub use super::project::{is_native, project_mode, settings_for, vm_mode_for, ProjectMode};

/// Home of all VM instances for a project.
///
/// Lives under the per-project NonoClaw data root, not `<cwd>/.nonoclaw/vm`:
/// Firecracker NFS-exports the project tree at `/workspace`, so private VM
/// state inside it would be readable/writable by every guest (conflict B).
/// The key mirrors session storage so distinct cwd paths do not collide.
pub fn vm_root(cwd: &Path) -> PathBuf {
    super::project::native_root(cwd).unwrap_or_else(|| project_key(cwd).join("vm"))
}

/// Guest-visible files only (e.g. screenshots downloaded for the user).
/// Unlike private VM state this stays inside the project tree, where Read
/// resolves it without relaxing the project path boundary.
pub fn vm_shared_root(cwd: &Path) -> PathBuf {
    cwd.join(".nonoclaw/vm")
}

pub(super) fn project_key(cwd: &Path) -> PathBuf {
    project_key_with_roots(
        cwd,
        nonoclaw_core::nonoclaw_data_dir(),
        nonoclaw_core::home_dir(),
    )
}

fn project_key_with_roots(
    cwd: &Path,
    configured: Option<PathBuf>,
    home: Option<PathBuf>,
) -> PathBuf {
    let (canonical, root) = canonical_and_private_root(cwd, configured, home);
    super::super::project_identity::project_storage_dir(&root, &canonical)
}

pub(super) fn private_data_root(cwd: &Path) -> PathBuf {
    canonical_and_private_root(
        cwd,
        nonoclaw_core::nonoclaw_data_dir(),
        nonoclaw_core::home_dir(),
    )
    .1
}

fn canonical_and_private_root(
    cwd: &Path,
    configured: Option<PathBuf>,
    home: Option<PathBuf>,
) -> (PathBuf, PathBuf) {
    let canonical = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let configured = configured.map(|dir| {
        if dir.is_relative() {
            canonical.join(dir)
        } else {
            dir
        }
    });
    let home = home.filter(|home| home.is_absolute());
    // Portable mode may point NONOCLAW_HOME at <cwd>/.nonoclaw. That is valid
    // for sessions, but cannot hold VM secrets because the cwd is NFS-exported.
    let root = match configured {
        Some(dir) if dir == canonical || !dir.starts_with(&canonical) => dir,
        _ => home
            .filter(|home| !home.starts_with(&canonical))
            .map(|home| home.join(".nonoclaw"))
            .unwrap_or_else(|| std::env::temp_dir().join("nonoclaw")),
    };
    (canonical, root)
}

pub(super) fn instance_name_ok(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != ".."
}

fn supervisor_owner_file(cwd: &Path, name: &str) -> Option<PathBuf> {
    if !instance_name_ok(name) {
        return None;
    }
    Some(private_data_root(cwd).join("vm-supervisors").join(name))
}

pub fn write_supervisor_owner(cwd: &Path, name: &str) -> std::io::Result<()> {
    let path = supervisor_owner_file(cwd, name)
        .ok_or_else(|| std::io::Error::other("invalid VM instance name"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    fs::write(path, canon.to_string_lossy().as_bytes())
}

pub fn clear_supervisor_owner(cwd: &Path, name: &str) {
    if !supervisor_owned_by(cwd, name) {
        return;
    }
    if let Some(path) = supervisor_owner_file(cwd, name) {
        let _ = fs::remove_file(path);
    }
}

pub fn supervisor_owned_by(cwd: &Path, name: &str) -> bool {
    let Some(path) = supervisor_owner_file(cwd, name) else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    same_dir(cwd, Path::new(raw.trim()))
}

// QEMU pidfiles are project-local but the owner record is shared by name.
// Do not orphan a guest when another client opens a different project.
pub(super) fn other_owner_live(cwd: &Path, name: &str) -> bool {
    let Some(owner_file) = supervisor_owner_file(cwd, name) else {
        return false;
    };
    let Ok(owner) = fs::read_to_string(&owner_file) else {
        return false;
    };
    let other = Path::new(owner.trim());
    if !other.is_absolute() || same_dir(cwd, other) {
        return false;
    }
    let live = load_instance(other, name).is_some_and(|i| supervisor_process_up(other, &i));
    if !live {
        // A crashed or externally stopped server can leave this shared marker
        // behind. It is safe to reclaim only after the guest process is gone.
        // The disk and state record remain intact for the original project.
        let _ = fs::remove_file(owner_file);
    }
    live
}

/// Reclaim a VM whose owner directory was removed while its supervisor kept
/// running. This can happen after a temporary project or an interrupted
/// session is deleted. A live VM for an existing project remains protected and
/// is deliberately left untouched.
pub(super) async fn reclaim_orphan_owner(cwd: &Path, name: &str) -> Result<(), String> {
    let Some(owner_file) = supervisor_owner_file(cwd, name) else {
        return Ok(());
    };
    let Ok(raw) = fs::read_to_string(&owner_file) else {
        return Ok(());
    };
    let other = PathBuf::from(raw.trim());
    if !other.is_absolute() || same_dir(cwd, &other) || other.is_dir() {
        return Ok(());
    }

    let Some(inst) = load_instance(&other, name) else {
        let _ = fs::remove_file(owner_file);
        return Ok(());
    };
    if supervisor_process_up(&other, &inst) {
        tracing::warn!(
            owner = %other.display(),
            instance = name,
            "reclaiming VM left running after its project directory was removed"
        );
        backend_for(&inst).stop(&other, &inst).await?;
    }
    if !supervisor_process_up(&other, &inst) {
        let mut stopped = inst;
        stopped.state = VmState::Stopped;
        stopped.started_project = None;
        stopped.updated_at = chrono::Utc::now().timestamp();
        if let Err(error) = save_instance(&other, &stopped) {
            tracing::warn!(%error, owner = %other.display(), "could not persist reclaimed VM state");
        }
        let _ = fs::remove_file(owner_file);
    }
    Ok(())
}

pub fn same_dir(a: &Path, b: &Path) -> bool {
    let aa = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
    let bb = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
    aa == bb
}

pub fn workspace_bound_to(cwd: &Path, inst: &VmInstance) -> bool {
    inst.started_project
        .as_deref()
        .is_some_and(|bound| same_dir(cwd, Path::new(bound)))
}

pub fn guest_ready_for_project(cwd: &Path, inst: &VmInstance) -> bool {
    guest_running_for_project(cwd, inst) && super::project::ready(cwd)
}

pub fn guest_running_for_project(cwd: &Path, inst: &VmInstance) -> bool {
    inst.state == VmState::Running
        && workspace_bound_to(cwd, inst)
        && supervisor_owned_by(cwd, &inst.name)
}

/// Convenience alias: instances root == vm_root.
pub fn instances_dir(cwd: &Path) -> PathBuf {
    vm_root(cwd)
}

/// Directory for a specific instance. A legacy instance stays discoverable
/// until it is stopped and migrated by `start_instance`.
pub fn instance_dir(cwd: &Path, name: &str) -> PathBuf {
    let private = vm_root(cwd).join(name);
    let legacy = legacy_instance_dir(cwd, name);
    if !is_native(cwd)
        && !private.join("state.json").is_file()
        && legacy.join("state.json").is_file()
    {
        legacy
    } else {
        private
    }
}

/// Legacy instance directory, used only to find and migrate pre-relocation VMs.
pub fn legacy_instance_dir(cwd: &Path, name: &str) -> PathBuf {
    vm_shared_root(cwd).join(name)
}

/// Global VM assets (kernel, base rootfs image) shared across instances.
pub fn vm_assets_dir() -> PathBuf {
    if let Some(dir) = load_vm_settings().assets_dir {
        return dir.into();
    }
    if let Ok(dir) = std::env::var("NONOCLAW_VM_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".nonoclaw/vm"))
        .unwrap_or_else(|| PathBuf::from(".nonoclaw/vm"))
}

/// Stable per-instance guest IP (we assign a /30 subnet per instance:
/// 172.29.N.1 = host tap side, 172.29.N.2 = guest). Deterministic → no DHCP
/// needed, no state to persist beyond the instance index.
pub fn guest_ip_for(index: u16) -> String {
    format!("172.29.{}.2", (index % 250) + 1)
}

/// Host-side tap address for an instance index.
pub fn host_tap_ip_for(index: u16) -> String {
    format!("172.29.{}.1", (index % 250) + 1)
}

/// Which slot the instance occupies (mirrors `guest_ip_for` numbering).
pub fn slot_for(index: u16) -> u16 {
    (index % 250) + 1
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub enum VmState {
    #[default]
    Stopped,
    Starting,
    Running,
    Stopping,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmInstance {
    pub name: String,
    pub backend: VmBackend,
    pub state: VmState,
    /// Index into the 172.29.x address plan (1-based slot).
    pub slot: u16,
    pub cpus: u32,
    pub mem_mb: u32,
    pub disk_mb: u32,
    pub image: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Host port used for SSH (QEMU hostfwd / docker -p).
    pub ssh_port: u16,
    /// Host port used for Chrome CDP (QEMU hostfwd / docker -p).
    pub cdp_port: u16,
    /// Host port for the x11vnc human-viewer. Firecracker: always 5900 (reached
    /// directly at the guest IP over the tap net). QEMU: a free host port
    /// hostfwd-ed to guest 5900. 0 until the VM is started.
    #[serde(default)]
    pub vnc_port: u16,
    #[serde(default)]
    pub started_project: Option<String>,
    /// Cold backup until the destination passes authenticated SSH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_migration: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum VmBackend {
    /// Firecracker + KVM (Linux only).
    Firecracker,
    /// QEMU with HVF on macOS or KVM on Linux.
    #[default]
    Qemu,
}

/// User-level settings (`~/.nonoclaw/settings.json` → `vm` block).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct VmSettings {
    /// Directory holding kernel + base rootfs assets. Default `~/.nonoclaw/vm`.
    pub assets_dir: Option<String>,
    /// Preferred backend override: "firecracker" | "qemu".
    pub backend: Option<String>,
    /// Default memory in MB per VM (default 2048).
    pub default_mem_mb: Option<u32>,
    /// Default vCPUs (default 2).
    pub default_cpus: Option<u32>,
    /// Default disk size in MB for new instances (default 8192).
    pub default_disk_mb: Option<u32>,
    /// Where tasks execute by default: "vm" (run in the microVM, the default)
    /// or "host" (run directly on the host machine). Bash and workspace tools share this policy.
    pub default_execution: Option<String>,
    /// Project workspace policy: shared NFS or isolated guest copy.
    pub workspace_mode: Option<String>,
}

impl VmSettings {
    pub fn vm_mode(&self) -> bool {
        self.default_execution.as_deref() != Some("host")
    }
}

pub fn vm_mode() -> bool {
    load_vm_settings().vm_mode()
}

// Legacy projects inherit operator defaults. Explicit policies use settings_for(cwd).
static VM_SETTINGS: std::sync::OnceLock<VmSettings> = std::sync::OnceLock::new();

pub fn configure_vm(mut settings: VmSettings) {
    if settings.backend.as_deref() != Some("firecracker") {
        settings.workspace_mode = Some("isolated".into());
    }
    VM_SETTINGS
        .set(settings)
        .expect("VM policy already initialized");
}

pub fn load_vm_settings() -> VmSettings {
    VM_SETTINGS.get().cloned().unwrap_or_else(|| VmSettings {
        workspace_mode: Some("isolated".into()),
        ..Default::default()
    })
}

/// All currently known instances (dirs under either VM root with a state.json).
pub fn scan_instances(cwd: &Path) -> Vec<VmInstance> {
    instances_on_disk(cwd)
        .into_iter()
        .map(|inst| reconcile(cwd, inst))
        .collect()
}

fn reconcile(cwd: &Path, mut inst: VmInstance) -> VmInstance {
    if matches!(inst.state, VmState::Running | VmState::Starting)
        && !supervisor_live_for_project(cwd, &inst)
    {
        inst.state = VmState::Stopped;
    }
    inst
}

pub(super) fn foreign_guest_live(cwd: &Path, inst: &VmInstance) -> bool {
    !supervisor_owned_by(cwd, &inst.name) && supervisor_process_up(cwd, inst)
}

fn supervisor_live_for_project(cwd: &Path, inst: &VmInstance) -> bool {
    supervisor_process_up(cwd, inst) && supervisor_owned_by(cwd, &inst.name)
}

pub(super) fn supervisor_process_up(cwd: &Path, inst: &VmInstance) -> bool {
    match inst.backend {
        VmBackend::Firecracker => {
            let cid = crate::vm::firecracker::container_name(&inst.name);
            std::process::Command::new("docker")
                .args(["inspect", "-f", "{{.State.Running}}", &cid])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
                .unwrap_or(false)
        }
        VmBackend::Qemu => super::qemu::process_up(&instance_dir(cwd, &inst.name)),
    }
}

/// Instance records as stored on disk, without liveness reconciliation.
pub fn instances_on_disk(cwd: &Path) -> Vec<VmInstance> {
    let mut out = Vec::new();
    let mut roots = vec![vm_root(cwd)];
    if !is_native(cwd) {
        roots.push(vm_shared_root(cwd));
    }
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || seen.contains(&name) {
                continue;
            }
            let p = entry.path().join("state.json");
            let Ok(raw) = fs::read_to_string(&p) else {
                continue;
            };
            if let Ok(inst) = serde_json::from_str::<VmInstance>(&raw) {
                // A renamed backup still carries the active instance's name.
                if inst.name == name {
                    seen.insert(name);
                    out.push(inst);
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn load_instance(cwd: &Path, name: &str) -> Option<VmInstance> {
    if !instance_name_ok(name) {
        return None;
    }
    let raw = fs::read_to_string(instance_dir(cwd, name).join("state.json")).ok()?;
    let inst: VmInstance = serde_json::from_str(&raw).ok()?;
    (inst.name == name).then(|| reconcile(cwd, inst))
}

pub fn save_instance(cwd: &Path, inst: &VmInstance) -> std::io::Result<()> {
    let dir = instance_dir(cwd, &inst.name);
    fs::create_dir_all(&dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer_pretty(&mut tmp, inst)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join("state.json"))?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// Move a stopped legacy instance out of the NFS-exported project tree.
/// Running instances stay at their stable path so stop/SSH remain usable.
pub fn migrate_legacy_instance(cwd: &Path, inst: &VmInstance) -> std::io::Result<()> {
    if is_native(cwd) {
        return Ok(());
    }
    let legacy = legacy_instance_dir(cwd, &inst.name);
    let private = vm_root(cwd).join(&inst.name);
    if !legacy.join("state.json").is_file() {
        return Ok(());
    }
    if inst.state != VmState::Stopped || supervisor_live_for_project(cwd, inst) {
        return Err(std::io::Error::other(
            "stop the VM before migrating its private state",
        ));
    }
    if private.exists() {
        return Err(std::io::Error::other(format!(
            "both legacy and private state exist for '{}'; refusing to choose a disk: {} and {}",
            inst.name,
            legacy.display(),
            private.display()
        )));
    }
    migrate_instance_files(inst, &legacy, &private)
}

fn migrate_instance_files(inst: &VmInstance, legacy: &Path, private: &Path) -> std::io::Result<()> {
    if !legacy.join("state.json").is_file() {
        return Ok(());
    }
    if inst.state != VmState::Stopped {
        return Err(std::io::Error::other(
            "stop the VM before migrating its private state",
        ));
    }
    if private.exists() {
        return Err(std::io::Error::other(format!(
            "both legacy and private state exist for '{}'; refusing to choose a disk: {} and {}",
            inst.name,
            legacy.display(),
            private.display()
        )));
    }
    let parent = private
        .parent()
        .ok_or_else(|| std::io::Error::other("private VM instance path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let staging = parent.join(format!(".{}.migrating", inst.name));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir(&staging)?;
    if let Err(error) = copy_instance_files(legacy, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    fs::rename(&staging, private)?;
    // Activation is complete: never roll back the new copy during cleanup.
    // Remove the old state marker first so a partial cleanup cannot make the
    // legacy instance authoritative again. The shared spool stays in place.
    fs::remove_file(legacy.join("state.json"))?;
    for entry in fs::read_dir(legacy)? {
        let entry = entry?;
        if entry.file_name() != "spool" {
            if entry.file_type()?.is_dir() {
                let _ = fs::remove_dir_all(entry.path());
            } else {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

/// Copy private state without following links placed inside the exported tree.
fn copy_instance_files(source: &Path, target: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "spool" {
            continue;
        }
        let kind = entry.file_type()?;
        let destination = target.join(&name);
        if kind.is_dir() {
            fs::create_dir(&destination)?;
            copy_instance_files(&entry.path(), &destination)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), destination)?;
        } else {
            return Err(std::io::Error::other(format!(
                "refusing to migrate non-regular file: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// Reserve the next free slot (1..=250) not used by any existing instance.
/// Returning an error is intentionally required once the address plan is full.
/// Reusing slot 1 would alias guest IPs, TAP devices and MAC addresses.
pub fn next_slot(cwd: &Path) -> Option<u16> {
    let used: std::collections::HashSet<u16> =
        scan_instances(cwd).into_iter().map(|i| i.slot).collect();
    (1..=250).find(|&s| !used.contains(&s))
}

/// Pick a free host TCP port (bind 0, read port, drop).
pub async fn free_port() -> std::io::Result<u16> {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    Ok(l.local_addr()?.port())
}

/// Best-effort probe: does `cmd` exist on PATH?
pub async fn have(cmd: &str) -> bool {
    Command::new(cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .arg("--version")
        .status()
        .await
        .is_ok()
}

/// Global lock serializing VM lifecycle operations (start/stop race guard).
pub(super) static VM_LIFECYCLE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// --- backend module markers (implemented in firecracker.rs / qemu.rs via cfg) ---

pub use crate::vm::firecracker::FirecrackerBackend;
pub use crate::vm::qemu::QemuBackend;

#[async_trait::async_trait]
pub trait VmSupervisor: Send + Sync {
    /// Start the VM for this instance (blocking until SSH is reachable, or err).
    async fn start(&self, cwd: &Path, inst: &VmInstance) -> Result<(), String>;
    /// Stop (graceful ACPI → force kill).
    async fn stop(&self, cwd: &Path, inst: &VmInstance) -> Result<(), String>;
}

pub fn backend_for(inst: &VmInstance) -> std::sync::Arc<dyn VmSupervisor> {
    match inst.backend {
        VmBackend::Firecracker => std::sync::Arc::new(FirecrackerBackend),
        VmBackend::Qemu => std::sync::Arc::new(QemuBackend),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_root_escapes_an_exported_portable_data_dir() {
        let project = Path::new("/workspace/project");
        let home = PathBuf::from("/home/tester");
        let key =
            project_key_with_roots(project, Some(project.join(".nonoclaw")), Some(home.clone()));
        assert_eq!(
            key,
            home.join(".nonoclaw/projects")
                .join(crate::project_identity::project_id(project))
        );
        assert!(!key.starts_with(project));
        assert_eq!(
            project_key_with_roots(
                project,
                Some(PathBuf::from(".nonoclaw")),
                Some(home.clone()),
            ),
            key
        );

        let external = PathBuf::from("/var/lib/nonoclaw");
        assert_eq!(
            project_key_with_roots(project, Some(external.clone()), Some(home)),
            external
                .join("projects")
                .join(crate::project_identity::project_id(project))
        );
    }

    fn test_instance(state: VmState) -> VmInstance {
        VmInstance {
            name: "legacy".into(),
            backend: VmBackend::Qemu,
            state,
            slot: 1,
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
    fn workspace_binding_follows_the_started_project() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let other = root.path().join("other");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&other).unwrap();
        let mut inst = test_instance(VmState::Running);
        assert!(!workspace_bound_to(&project, &inst));
        inst.started_project = Some(project.to_string_lossy().into_owned());
        assert!(workspace_bound_to(&project, &inst));
        assert!(!workspace_bound_to(&other, &inst));
        assert!(!guest_ready_for_project(&project, &inst));
        write_supervisor_owner(&project, &inst.name).unwrap();
        assert!(supervisor_owned_by(&project, &inst.name));
        assert!(!supervisor_owned_by(&other, &inst.name));
        clear_supervisor_owner(&other, &inst.name);
        assert!(guest_ready_for_project(&project, &inst));
        clear_supervisor_owner(&project, &inst.name);
        assert!(!guest_ready_for_project(&project, &inst));
        let _ = fs::remove_dir(private_data_root(&project).join("vm-supervisors"));
    }

    #[test]
    fn renamed_backup_is_not_a_lifecycle_target() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path();
        let backup = vm_shared_root(project).join("legacy.old.123");
        fs::create_dir_all(&backup).unwrap();
        fs::write(
            backup.join("state.json"),
            serde_json::to_vec(&test_instance(VmState::Running)).unwrap(),
        )
        .unwrap();
        assert!(instances_on_disk(project).is_empty());
        assert!(load_instance(project, "legacy.old.123").is_none());
    }

    #[test]
    fn stopped_legacy_instance_moves_private_files_but_keeps_spool() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("project/.nonoclaw/vm/legacy");
        let private = temp.path().join("data/vm/legacy");
        fs::create_dir_all(legacy.join("spool")).unwrap();
        fs::write(legacy.join("state.json"), "{}").unwrap();
        fs::write(legacy.join("rootfs.img"), "disk").unwrap();
        fs::write(legacy.join("known_hosts"), "host-key").unwrap();
        fs::write(legacy.join("spool/screenshot.png"), "image").unwrap();

        migrate_instance_files(&test_instance(VmState::Stopped), &legacy, &private).unwrap();

        assert_eq!(fs::read(private.join("rootfs.img")).unwrap(), b"disk");
        assert_eq!(fs::read(private.join("known_hosts")).unwrap(), b"host-key");
        assert!(private.join("state.json").is_file());
        assert!(!legacy.join("state.json").exists());
        assert_eq!(
            fs::read(legacy.join("spool/screenshot.png")).unwrap(),
            b"image"
        );
        assert!(!private.join("spool").exists());
    }

    #[test]
    fn running_legacy_instance_is_never_moved() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy");
        let private = temp.path().join("private");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("state.json"), "{}").unwrap();

        let error = migrate_instance_files(&test_instance(VmState::Running), &legacy, &private)
            .unwrap_err();
        assert!(error.to_string().contains("stop the VM"));
        assert!(legacy.join("state.json").is_file());
        assert!(!private.exists());
    }

    #[test]
    fn migration_never_overwrites_an_existing_private_instance() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy");
        let private = temp.path().join("private");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&private).unwrap();
        fs::write(legacy.join("state.json"), "old").unwrap();
        fs::write(private.join("state.json"), "current").unwrap();

        let error = migrate_instance_files(&test_instance(VmState::Stopped), &legacy, &private)
            .unwrap_err();
        assert!(error.to_string().contains("refusing to choose a disk"));
        assert_eq!(
            fs::read_to_string(private.join("state.json")).unwrap(),
            "current"
        );
        assert_eq!(
            fs::read_to_string(legacy.join("state.json")).unwrap(),
            "old"
        );
    }
}
