//! Agent-facing VM tools: `Vm`, `VmExec`, `VmFs`, `VmBrowser`.
//!
//! These follow the house style of the other builtin tools: struct + const
//! PROMPT + JsonSchema input struct + `call()` dispatch on `action`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::tool::{Tool, ToolCtx, ToolResult};
use nonoclaw_core::{Error, PermissionDecision, Result};

use super::backend::{
    backend_for, clear_supervisor_owner, foreign_guest_live, free_port, guest_ip_for,
    guest_ready_for_project, guest_running_for_project, instance_dir, instance_name_ok,
    instances_on_disk, is_native, load_instance, migrate_legacy_instance, next_slot, save_instance,
    scan_instances, settings_for, supervisor_owned_by, vm_assets_dir, write_supervisor_owner,
    VmBackend, VmInstance, VmState, VM_LIFECYCLE_LOCK,
};
use super::{migration, ssh};

// ---------------------------------------------------------------------------
// Vm — lifecycle
// ---------------------------------------------------------------------------

pub struct VmTool;

#[async_trait]
impl Tool for VmTool {
    fn name(&self) -> &str {
        "Vm"
    }
    fn prompt(&self) -> &str {
        "Manage persistent Linux microVM instances. Actions: list, status, ensure, \
create, start, stop, destroy. VM mode starts default automatically. For named VMs use 'ensure', which \
idempotently creates+starts the instance and returns once it's running. \
Input: {\"type\": <action>, \"name\": <instance>, \"image\"?: string}. The \
default instance is named \"default\". The VM's disk survives stop/start and \
across sessions. QEMU is the default (Linux KVM, macOS HVF). Firecracker is optional on Linux."
    }
    fn description(&self) -> &str {
        "Persistent Linux microVM lifecycle (QEMU or Firecracker)."
    }
    fn snippet(&self) -> String {
        "Persistent Linux microVM lifecycle: create/start/stop/status/list/destroy.".into()
    }
    fn prompt_guidelines(&self) -> &[&str] {
        &[
            "Create the VM once and reuse it across sessions — the disk survives stop/start.",
            "Check status/list before assuming a VM exists; the default instance is \"default\".",
        ]
    }
    fn is_read_only(&self, input: &Value) -> bool {
        matches!(input["type"].as_str(), Some("list") | Some("status"))
    }
    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false // lifecycle ops mutate shared state
    }
    fn is_destructive(&self, input: &Value) -> bool {
        matches!(input["type"].as_str(), Some("destroy"))
    }
    async fn check_permissions(&self, input: &Value, _ctx: &ToolCtx<'_>) -> PermissionDecision {
        vm_permission(input)
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "type": {
                    "type": "string",
                    "enum": ["list", "status", "ensure", "create", "start", "stop", "destroy", "viewer"],
                    "description": "Lifecycle action. 'ensure' idempotently creates+starts the VM and returns once it's running. 'viewer' returns the VNC address for a human to watch/drive the live browser."
                },
                "name": {
                    "type": "string",
                    "description": "Instance name (default: \"default\")."
                },
                "image": {
                    "type": "string",
                    "description": "Rootfs image path override (rarely needed)."
                }
            },
            "required": ["type"]
        })
    }
    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        _cancel: CancellationToken,
    ) -> Result<ToolResult> {
        let action = input["type"].as_str().unwrap_or("list").to_string();
        let name = input["name"].as_str().unwrap_or("default").to_string();
        let cwd = ctx.cwd;

        if !instance_name_ok(&name) {
            return Err(Error::Other("invalid VM name".into()));
        }
        let _transfer = if action == "stop" || is_native(cwd) {
            Some(super::workspace::TRANSFER.lock().await)
        } else {
            None
        };
        let _guard = VM_LIFECYCLE_LOCK.lock().await;
        let _lock = if matches!(action.as_str(), "create" | "start" | "stop" | "destroy") {
            Some(migration::lock(cwd, &name)?)
        } else {
            None
        };
        // Migration can change policy while we wait for the lifecycle lock.
        if is_native(cwd)
            && (name != "default" || action == "destroy" || input["image"].is_string())
        {
            return Err(Error::Other(
                "原生项目仅使用持久化的 default VM，禁止销毁或替换其系统盘".into(),
            ));
        }
        match action.as_str() {
            "list" => {
                let insts = scan_instances(cwd);
                if insts.is_empty() {
                    return Ok(ToolResult::ok(
                        "No VM instances. Create one with {\"type\":\"create\"}.",
                    ));
                }
                let mut out = String::new();
                for i in insts {
                    out.push_str(&format!(
                        "{}: state={:?} backend={:?} ip={} ssh_port={} cdp_port={}\n",
                        i.name,
                        i.state,
                        i.backend,
                        ssh::ssh_host_for(&i),
                        ssh::ssh_port_for(&i),
                        i.cdp_port
                    ));
                }
                Ok(ToolResult::ok(out))
            }
            "status" => {
                let Some(inst) = load_instance(cwd, &name) else {
                    return Ok(ToolResult::error(format!("no VM instance named '{name}'")));
                };
                Ok(ToolResult::ok(
                    serde_json::to_string_pretty(&inst).unwrap_or_default(),
                ))
            }
            "viewer" => {
                // Human take-over: report the VNC address to watch/drive the
                // live browser (x11vnc mirrors the same Xvfb :99 screen the
                // agent drives via CDP). Firecracker is reached directly at the
                // guest IP; QEMU via the 127.0.0.1 hostfwd port.
                let Some(inst) = load_instance(cwd, &name) else {
                    return Ok(ToolResult::error(format!("no VM instance named '{name}'")));
                };
                if inst.state != VmState::Running {
                    return Ok(ToolResult::error(format!(
                        "'{name}' is not running (state={:?}); start it first",
                        inst.state
                    )));
                }
                let addr = match inst.backend {
                    VmBackend::Firecracker => format!("{}:5900", guest_ip_for(inst.slot)),
                    VmBackend::Qemu => format!("127.0.0.1:{}", inst.vnc_port),
                };
                Ok(ToolResult::ok(format!(
                    "VNC viewer for '{name}': connect any VNC client to {addr}\n\
                     (no password). You share the live browser window + profile \
                     with the agent — log in by hand, then let the agent continue."
                )))
            }
            "create" => {
                // reject if exists (idempotent success if already created)
                if load_instance(cwd, &name).is_some() {
                    return Ok(ToolResult::ok(format!("instance '{name}' already exists")));
                }
                let image = input["image"].as_str().map(str::to_string);
                let (dir, backend) = create_instance(cwd, &name, image)?;
                Ok(ToolResult::ok(format!(
                    "created instance '{name}' (backend={backend:?}) at {}",
                    dir.display()
                )))
            }
            "start" => {
                let inst = load_instance(cwd, &name)
                    .ok_or_else(|| Error::Other(format!("no VM instance named '{name}'")))?;
                if guest_running_for_project(cwd, &inst) {
                    let setup_needed = workspace_setup_needed(cwd);
                    if setup_needed {
                        setup_workspace(cwd, &inst).await?;
                    } else if browser_webgl_setup_needed(cwd, &inst) {
                        ensure_browser_webgl(cwd, &inst).await;
                    }
                    // Explicit starts are also the recovery point for the
                    // optional GitHub credential bridge. Keep that bridge
                    // refresh on this operator action while ordinary reads
                    // stay free of repeated setup SSH calls.
                    if !setup_needed {
                        super::github::ensure(cwd, &inst).await;
                    }
                    return Ok(ToolResult::ok(format!("'{name}' already running")));
                }
                retire_guest(cwd, &inst).await?;
                start_instance(cwd, inst).await
            }
            // Idempotent "make it ready": create the instance if missing, start
            // it if not already running, and return immediately if it is. This
            // is the single entry point used by session prewarm and by any
            // tool that needs the VM up (callers never juggle create/start).
            "ensure" => {
                let image = input["image"].as_str().map(str::to_string);
                let inst = ensure_locked(cwd, &name, image).await?;
                Ok(ToolResult::ok(format!(
                    "'{name}' running: ip={} ssh={}",
                    ssh::ssh_host_for(&inst),
                    ssh::ssh_port_for(&inst)
                )))
            }
            "stop" => {
                let mut inst = load_instance(cwd, &name)
                    .ok_or_else(|| Error::Other(format!("no VM instance named '{name}'")))?;
                if foreign_guest_live(cwd, &inst) {
                    return Err(Error::Other("VM belongs to another project".into()));
                }
                if supervisor_owned_by(cwd, &name) {
                    super::sync::flush(cwd, &inst, false)
                        .await
                        .map_err(|e| Error::Other(e.to_string()))?;
                }
                if super::backend::supervisor_process_up(cwd, &inst) {
                    retire_guest(cwd, &inst).await?;
                }
                clear_supervisor_owner(cwd, &inst.name);
                inst.state = VmState::Stopped;
                inst.started_project = None;
                save_instance(cwd, &inst).map_err(|e| Error::Other(e.to_string()))?;
                Ok(ToolResult::ok(format!("'{name}' stopped")))
            }
            "destroy" => {
                let Some(mut inst) = load_instance(cwd, &name) else {
                    return Ok(ToolResult::error(format!("no VM instance named '{name}'")));
                };
                if foreign_guest_live(cwd, &inst) {
                    return Err(Error::Other("VM belongs to another project".into()));
                }
                if super::backend::supervisor_process_up(cwd, &inst) {
                    let sup = backend_for(&inst);
                    sup.stop(cwd, &inst).await.map_err(Error::Other)?;
                    inst.state = VmState::Stopped;
                }
                clear_supervisor_owner(cwd, &inst.name);
                let dir = instance_dir(cwd, &name);
                std::fs::remove_dir_all(&dir).map_err(|e| Error::Other(format!("rm: {e}")))?;
                let shared = crate::vm::backend::vm_shared_root(cwd).join(&name);
                if shared.exists() {
                    std::fs::remove_dir_all(&shared)
                        .map_err(|e| Error::Other(format!("rm shared spool: {e}")))?;
                }
                Ok(ToolResult::ok(format!(
                    "destroyed '{name}' ({})",
                    dir.display()
                )))
            }
            other => Err(Error::Other(format!("unknown action '{other}'"))),
        }
    }
}

/// Materialise a new instance: pick backend, copy+grow the base rootfs, write
/// the instance record and SSH key. Returns (instance dir, chosen backend).
/// Shared by the `create` and `ensure` actions.
fn create_instance(cwd: &Path, name: &str, image: Option<String>) -> Result<(PathBuf, VmBackend)> {
    super::project::allow_create(cwd).map_err(|e| Error::Other(e.to_string()))?;
    let settings = settings_for(cwd);
    let backend = pick_backend(&settings);
    let slot = next_slot(cwd).ok_or_else(|| {
        Error::Other("VM 地址池已满（最多 250 个实例），请先停止并清理不用的 VM".into())
    })?;
    let dir = instance_dir(cwd, name);
    if dir.join("rootfs.img").exists() || dir.join("state.json").exists() {
        return Err(Error::Other(format!(
            "VM {name:?} has incomplete or invalid state; refusing to overwrite its disk"
        )));
    }
    std::fs::create_dir_all(&dir).map_err(|e| Error::Other(format!("mkdir: {e}")))?;
    let inst_image = image.unwrap_or_else(|| "rootfs-bare.ext4".into());
    let assets = vm_assets_dir();
    let base = assets.join(&inst_image);
    let rootfs = dir.join("rootfs.img");
    let staging = dir.join(format!(".rootfs-{}", uuid::Uuid::new_v4()));
    // Publish only complete disks and never replace a concurrent creator's disk.
    let publish =
        std::fs::copy(&base, &staging).and_then(|_| std::fs::hard_link(&staging, &rootfs));
    let _ = std::fs::remove_file(&staging);
    publish.map_err(|e| {
        if matches!(e.raw_os_error(), Some(28 | 122)) {
            return Error::Other("创建 VM 磁盘失败，请检查宿主机存储空间及磁盘配额后重试".into());
        }
        if e.kind() == std::io::ErrorKind::NotFound {
            return Error::Other("未找到 VM 基础镜像，请先构建镜像并检查 VM 资源目录".into());
        }
        Error::Other(format!(
            "copy rootfs: {e} (expected at {}; run scripts/vm/build-image.sh)",
            base.display()
        ))
    })?;
    // Sparse-grow the instance disk; the guest's firstboot-growfs service
    // expands p1 + the ext4 fs to match on first boot.
    let target = (settings.default_disk_mb.unwrap_or(8192) as u64) * 1024 * 1024;
    if rootfs.metadata().map(|m| m.len()).unwrap_or(0) < target {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&rootfs)
            .map_err(|e| Error::Other(format!("open rootfs: {e}")))?;
        f.set_len(target)
            .map_err(|e| Error::Other(format!("truncate rootfs: {e}")))?;
    }
    let now = chrono::Utc::now().timestamp();
    let inst = VmInstance {
        name: name.to_string(),
        backend,
        state: VmState::Stopped,
        slot,
        cpus: settings.default_cpus.unwrap_or(2),
        mem_mb: settings.default_mem_mb.unwrap_or(2048),
        disk_mb: settings.default_disk_mb.unwrap_or(8192),
        image: inst_image,
        created_at: now,
        updated_at: now,
        ssh_port: 0,
        cdp_port: 0,
        vnc_port: 0,
        started_project: None,
        pending_migration: None,
    };
    save_instance(cwd, &inst).map_err(|e| Error::Other(e.to_string()))?;
    ssh::ensure_key(cwd, name).map_err(Error::Other)?;
    Ok((dir, backend))
}

/// Allocate ports, boot the backend, and flip the instance to Running (or back
/// to Stopped on failure). Shared by the `start` and `ensure` actions.
async fn start_instance(cwd: &Path, mut inst: VmInstance) -> Result<ToolResult> {
    let name = inst.name.clone();
    super::backend::reclaim_orphan_owner(cwd, &name)
        .await
        .map_err(Error::Other)?;
    if foreign_guest_live(cwd, &inst) || super::backend::other_owner_live(cwd, &name) {
        return Err(Error::Other(format!(
            "VM {name:?} is running outside this project; stop it there first"
        )));
    }
    inst.state = VmState::Stopped;
    migrate_legacy_instance(cwd, &inst)
        .map_err(|e| Error::Other(format!("migrate VM state: {e}")))?;
    inst = migration::prepare(cwd, inst, pick_backend(&settings_for(cwd))).await?;
    let bound = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    inst.started_project = Some(bound.to_string_lossy().into_owned());
    inst.state = VmState::Starting;
    inst.ssh_port = free_port().await.map_err(|e| Error::Other(e.to_string()))?;
    inst.cdp_port = free_port().await.map_err(|e| Error::Other(e.to_string()))?;
    // VNC human-viewer port. Firecracker reaches the guest directly at its IP,
    // so the port is the in-guest 5900. QEMU needs a free host port to hostfwd
    // to guest 5900 (set before start()).
    inst.vnc_port = match inst.backend {
        VmBackend::Firecracker => 5900,
        VmBackend::Qemu => free_port().await.map_err(|e| Error::Other(e.to_string()))?,
    };
    save_instance(cwd, &inst).map_err(|e| Error::Other(e.to_string()))?;
    write_supervisor_owner(cwd, &inst.name).map_err(|e| Error::Other(e.to_string()))?;
    let sup = backend_for(&inst);
    let mut boot = sup.start(cwd, &inst).await;
    if boot.is_ok()
        && inst.pending_migration.is_some()
        && inst.backend == VmBackend::Firecracker
        && !matches!(ssh::exec(cwd, &inst, "true", 10).await, Ok((0, _)))
    {
        boot = Err("Firecracker SSH authentication failed".into());
    }
    match boot {
        Ok(()) => {
            inst.pending_migration = None;
            inst.updated_at = chrono::Utc::now().timestamp();
            inst.state = VmState::Running;
            save_instance(cwd, &inst).map_err(|e| Error::Other(e.to_string()))?;
            setup_workspace(cwd, &inst).await?;
            Ok(ToolResult::ok(format!(
                "'{name}' started: ip={} ssh={}",
                ssh::ssh_host_for(&inst),
                ssh::ssh_port_for(&inst)
            )))
        }
        Err(e) => {
            retire_guest(cwd, &inst).await?;
            if inst.pending_migration.is_some() {
                let old = migration::rollback(cwd, inst).await.map_err(|err| {
                    Error::Other(format!("boot failed: {e}, rollback pending: {err}"))
                })?;
                return Err(Error::Other(format!(
                    "boot failed: {e}, restored {:?} disk and state",
                    old.backend
                )));
            }
            inst.state = VmState::Stopped;
            inst.started_project = None;
            save_instance(cwd, &inst).map_err(|e| Error::Other(e.to_string()))?;
            Err(Error::Other(format!("start failed: {e}")))
        }
    }
}

async fn setup_workspace(cwd: &Path, inst: &VmInstance) -> Result<()> {
    // Older VM disks were built with --disable-gpu. Upgrade their browser
    // service in place so existing projects get software WebGL too, while
    // newly built images already contain the same flags.
    ensure_browser_webgl(cwd, inst).await;
    super::project::initialize(cwd, inst)
        .await
        .map_err(|e| Error::Other(format!("{e:#}")))?;
    if super::backend::is_native(cwd) && super::workspace_migration::needs_metadata_import(cwd) {
        super::project::import_native_metadata(cwd, inst)
            .await
            .map_err(|e| Error::Other(format!("{e:#}")))?;
        super::workspace_migration::mark_metadata_imported(cwd)
            .map_err(|e| Error::Other(format!("{e:#}")))?;
    }
    super::github::ensure(cwd, inst).await;
    Ok(())
}

async fn ensure_browser_webgl(cwd: &Path, inst: &VmInstance) {
    const SCRIPT: &str = r#"set -eu
unit=/etc/systemd/system/chromium-cdp.service
test -f "$unit" || exit 0
grep -q -- '--enable-unsafe-swiftshader' "$unit" && exit 0
grep -q -- '--disable-gpu' "$unit" || exit 0
sed -i 's/--disable-gpu/--ignore-gpu-blocklist --enable-unsafe-swiftshader --use-gl=angle --use-angle=swiftshader/' "$unit"
systemctl daemon-reload
systemctl restart chromium-cdp.service
"#;
    if matches!(ssh::exec(cwd, inst, SCRIPT, 20).await, Ok((0, _))) {
        let marker = instance_dir(cwd, &inst.name).join("browser-webgl.ready");
        if let Err(error) = std::fs::write(marker, format!("{}\n", inst.image)) {
            tracing::warn!(%error, "could not persist VM WebGL setup marker");
        }
    }
}

pub async fn release_project_vms(cwd: &Path, force: bool) -> anyhow::Result<()> {
    let _transfer = super::workspace::TRANSFER.lock().await;
    let _guard = VM_LIFECYCLE_LOCK.lock().await;
    let mut guests = Vec::new();
    let records = instances_on_disk(cwd);
    if !force
        && super::backend::vm_mode_for(cwd)
        && !is_native(cwd)
        && instance_dir(cwd, "default")
            .join("sync-pending")
            .try_exists()?
        && !supervisor_owned_by(cwd, "default")
    {
        anyhow::bail!("VM recovery is still pending");
    }
    if supervisor_owned_by(cwd, "default") && !records.iter().any(|i| i.name == "default") {
        anyhow::bail!("cannot read active VM state");
    }
    for record in records {
        if !supervisor_owned_by(cwd, &record.name) {
            continue;
        }
        let lock = migration::lock(cwd, &record.name)?;
        let inst =
            load_instance(cwd, &record.name).ok_or_else(|| anyhow::anyhow!("VM state missing"))?;
        if !supervisor_owned_by(cwd, &inst.name) {
            continue;
        }
        super::sync::flush(cwd, &inst, force).await?;
        guests.push((lock, inst));
    }
    for (_lock, inst) in guests {
        stop_and_save(cwd, inst).await?;
    }
    Ok(())
}

async fn stop_and_save(cwd: &Path, mut inst: VmInstance) -> anyhow::Result<()> {
    retire_guest(cwd, &inst).await?;
    inst.state = VmState::Stopped;
    inst.started_project = None;
    inst.updated_at = chrono::Utc::now().timestamp();
    Ok(save_instance(cwd, &inst)?)
}

/// Serialize the final sync, shutdown and cold copy with tools, desktop sync
/// and other VM supervisors. The caller fences project switches and runs.
pub async fn migrate_workspace(
    cwd: &Path,
    action: super::workspace_migration::MigrationAction,
) -> anyhow::Result<PathBuf> {
    use super::workspace_migration::{self, MigrationAction};
    use anyhow::{ensure, Context};

    let transfer = super::workspace::TRANSFER.lock().await;
    let lifecycle = VM_LIFECYCLE_LOCK.lock().await;
    let lock = migration::lock(cwd, "default")?;
    let migrate = action == MigrationAction::Migrate;
    ensure!(
        if migrate {
            super::project::project_mode(cwd) == super::project::ProjectMode::Hybrid
        } else {
            workspace_migration::can_rollback(cwd)
        },
        "工作区模式已变化或不支持此操作，请刷新项目列表"
    );
    super::backend::reclaim_orphan_owner(cwd, "default")
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    ensure!(
        !super::backend::other_owner_live(cwd, "default")
            && !instances_on_disk(cwd).iter().any(|i| i.name != "default"
                && (supervisor_owned_by(cwd, &i.name)
                    || super::backend::supervisor_process_up(cwd, i))),
        "还有其他 VM 在运行，请先停止后重试"
    );
    let mut inst = load_instance(cwd, "default").context("找不到原有 VM，已取消工作区切换")?;
    ensure!(
        !foreign_guest_live(cwd, &inst) && inst.pending_migration.is_none(),
        "VM 被其他项目占用或后端迁移尚未完成"
    );
    if !guest_running_for_project(cwd, &inst) {
        ensure!(
            !super::backend::supervisor_process_up(cwd, &inst) && inst.state == VmState::Stopped,
            "VM 尚未安全停机"
        );
        // A stopped native image can be rolled back even if it cannot boot.
        // Hybrid always requires a final live reconciliation. Never create
        // a replacement image when the source is missing.
        if migrate {
            start_instance(cwd, inst).await?;
            inst = load_instance(cwd, "default").context("无法读取启动后的 VM 状态")?;
        }
    }
    let mut files = None;
    if guest_running_for_project(cwd, &inst) {
        super::sync::flush(cwd, &inst, false).await?;
        if migrate {
            files = super::sync::lock_files(cwd, &inst, true).await?;
            ensure!(files.is_some(), "项目仍在同步，请稍后重试");
            ensure!(
                matches!(ssh::exec(cwd, &inst, "sync", 15).await, Ok((0, _))),
                "无法确认混合工作区已写入 VM 磁盘"
            );
        }
        stop_and_save(cwd, inst).await?;
    } else {
        ensure!(!migrate, "VM 尚未就绪，无法完成最终同步");
    }
    let path = cwd.to_owned();
    let archive = tokio::task::spawn_blocking(move || {
        // Keep ownership in the blocking task even if the socket disconnects.
        let _guards = (transfer, lifecycle, lock, files);
        workspace_migration::change_mode(&path, action)
    })
    .await??;
    Ok(archive)
}

async fn retire_guest(cwd: &Path, inst: &VmInstance) -> Result<()> {
    super::github::stop(cwd, inst).await;
    if supervisor_owned_by(cwd, &inst.name) {
        if super::backend::supervisor_process_up(cwd, inst) {
            if inst.state == VmState::Running {
                let _ = ssh::exec(cwd, inst, "sync", 10).await;
            }
            backend_for(inst)
                .stop(cwd, inst)
                .await
                .map_err(Error::Other)?;
        }
        clear_supervisor_owner(cwd, &inst.name);
    }
    Ok(())
}

// Callers hold VM_LIFECYCLE_LOCK across the entire load/create/start transition.
async fn ensure_locked(cwd: &Path, name: &str, image: Option<String>) -> Result<VmInstance> {
    let _lock = migration::lock(cwd, name)?;
    let inst = match load_instance(cwd, name) {
        Some(inst) => inst,
        None => {
            create_instance(cwd, name, image)?;
            load_instance(cwd, name)
                .ok_or_else(|| Error::Other(format!("VM {name:?} vanished after create")))?
        }
    };
    if guest_running_for_project(cwd, &inst) {
        // A running VM has already completed setup during start/prewarm. File
        // reads and project snapshots call `ensure` frequently, so repeating
        // browser, metadata, and GitHub bridge setup here turned every read
        // into several SSH round trips. Only resume setup for an interrupted
        // native migration or an unfinished initial workspace.
        if workspace_setup_needed(cwd) {
            setup_workspace(cwd, &inst).await?;
        } else if browser_webgl_setup_needed(cwd, &inst) {
            // Keep the one-time compatibility upgrade for disks created by
            // older images without making every read repeat the SSH probe.
            ensure_browser_webgl(cwd, &inst).await;
        }
        return Ok(inst);
    }
    retire_guest(cwd, &inst).await?;
    start_instance(cwd, inst).await?;
    load_instance(cwd, name)
        .filter(|i| guest_ready_for_project(cwd, i))
        .ok_or_else(|| Error::Other(format!("VM {name:?} lost project binding during startup")))
}

fn workspace_setup_needed(cwd: &Path) -> bool {
    !super::project::ready(cwd)
        || (super::backend::is_native(cwd)
            && super::workspace_migration::needs_metadata_import(cwd))
}

fn browser_webgl_setup_needed(cwd: &Path, inst: &VmInstance) -> bool {
    let marker = instance_dir(cwd, &inst.name).join("browser-webgl.ready");
    std::fs::read_to_string(marker)
        .map(|value| value.trim() != inst.image)
        .unwrap_or(true)
}

/// Join an in-flight prewarm. Only VM-mode default guests auto-start.
pub async fn ready_instance(cwd: &Path, name: &str) -> std::result::Result<VmInstance, String> {
    if !instance_name_ok(name) {
        return Err("invalid VM name".into());
    }
    let _guard = VM_LIFECYCLE_LOCK.lock().await;
    ready_instance_locked(cwd, name).await
}

pub(super) async fn ready_instance_locked(
    cwd: &Path,
    name: &str,
) -> std::result::Result<VmInstance, String> {
    if name == "default" && super::backend::vm_mode_for(cwd) {
        return ensure_locked(cwd, name, None)
            .await
            .map_err(|e| e.to_string());
    }
    load_instance(cwd, name)
        .filter(|i| guest_ready_for_project(cwd, i))
        .ok_or_else(|| format!("VM {name:?} is not ready for this project. Run Vm ensure first."))
}

pub async fn prewarm_default(cwd: &Path) {
    let _transfer = super::workspace::TRANSFER.lock().await;
    let _guard = VM_LIFECYCLE_LOCK.lock().await;
    if super::backend::vm_mode_for(cwd) {
        match ensure_locked(cwd, "default", None).await {
            Ok(inst)
                if !is_native(cwd)
                    && !super::workspace_migration::restored(cwd)
                    && settings_for(cwd).workspace_mode.as_deref() == Some("isolated") =>
            {
                super::align::run(cwd, &inst, false).await;
            }
            Err(error) => tracing::warn!(%error,"VM prewarm failed"),
            _ => {}
        }
    }
}

fn pick_backend(settings: &super::backend::VmSettings) -> VmBackend {
    match settings.backend.as_deref() {
        Some("firecracker") => VmBackend::Firecracker,
        _ => VmBackend::Qemu,
    }
}

// ---------------------------------------------------------------------------
// VmExec — terminal
// ---------------------------------------------------------------------------

pub struct VmExecTool;

#[async_trait]
impl Tool for VmExecTool {
    fn name(&self) -> &str {
        "VmExec"
    }
    fn prompt(&self) -> &str {
        "Run a shell command inside a persistent Linux microVM over SSH. Input: \"command\", \"vm\"? (default \"default\"), \"timeoutMs\"?. Like the Bash tool but inside the VM: full root, persistent filesystem, keeps installed packages across calls. The VM keeps state across calls and sessions."
    }
    fn description(&self) -> &str {
        "Execute a shell command inside a VM over SSH (persistent terminal environment)."
    }
    fn snippet(&self) -> String {
        "Run shell commands inside the microVM (SSH, like Bash but in the VM).".into()
    }
    fn prompt_guidelines(&self) -> &[&str] {
        &[
            "In VM mode the default VM starts automatically. Use VmBrowser for web UI, VmDesktop for GUI applications and VmExec for shell commands. Bash and project file tools also use the guest. Do not switch to host tools if the VM fails.",
            "VmExec starts in the selected project, mounted at /workspace or synchronized into /workspace/<project> in isolated mode. Prefer relative paths. Packages persist on the project VM disk across sessions.",
        ]
    }
    async fn check_permissions(&self, input: &Value, ctx: &ToolCtx<'_>) -> PermissionDecision {
        crate::builtin::BashTool.check_permissions(input, ctx).await
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "vm": {"type": "string", "description": "Instance name (default: \"default\")"},
                "command": {"type": "string", "description": "bash -lc command line to run"},
                "timeoutMs": {"type": "integer", "description": "default 60000"}
            },
            "required": ["command"]
        })
    }
    fn is_read_only(&self, input: &Value) -> bool {
        crate::builtin::BashTool.is_read_only(input)
    }
    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }
    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        cancel: CancellationToken,
    ) -> Result<ToolResult> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let name = input["vm"].as_str().unwrap_or("default");
        let command = input["command"].as_str().unwrap_or_default().to_string();
        let timeout_ms = input["timeoutMs"].as_u64().unwrap_or(60_000);
        let isolated = settings_for(ctx.cwd).workspace_mode.as_deref() == Some("isolated");
        let (inst, _transfer) = super::workspace::prepare(ctx.cwd, name, isolated).await?;
        let workdir = if isolated {
            super::workspace::workspace_root(ctx.cwd)
        } else {
            let mount = super::firecracker::WORKSPACE_MOUNT;
            let mount_check = format!("mountpoint -q {mount}");
            let (status, _) = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                result = ssh::exec(ctx.cwd, &inst, &mount_check, 15) => result.map_err(Error::Other)?,
            };
            if status != 0 {
                return Err(Error::Other(format!("VM workspace {mount} is not mounted")));
            }
            mount.to_string()
        };
        let command = super::bash_route::translate_to_workspace(
            &command,
            &ctx.cwd.to_string_lossy(),
            &workdir,
        );
        let cmdline = format!(
            "bash -lc {}",
            shell_quote(&format!(
                "cd {} || exit 1\n{command}",
                shell_quote(&workdir)
            ))
        );
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = ssh::exec_network(ctx.cwd, &inst, &cmdline, timeout_ms / 1000) => result,
        };
        if isolated {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                result = super::sync::reconcile(ctx.cwd, &inst) => result?,
            }
        }
        match result {
            Ok((code, out)) => Ok(ToolResult::ok(format!("[exit {code}]\n{out}"))),
            Err(e) => Ok(ToolResult::error(e)),
        }
    }
}

fn vm_permission(input: &Value) -> PermissionDecision {
    match input["type"].as_str() {
        Some("destroy") => PermissionDecision::ask(
            "destroying a persistent VM deletes its disk and cannot be undone",
        ),
        _ => PermissionDecision::allow(),
    }
}

fn vmfs_permission(input: &Value) -> PermissionDecision {
    match input["type"].as_str() {
        Some("put") => {
            PermissionDecision::ask("copying a host file into the VM requires permission")
        }
        Some("get") => {
            PermissionDecision::ask("copying a VM file onto the host requires permission")
        }
        _ => PermissionDecision::allow(),
    }
}

fn browser_permission(input: &Value) -> PermissionDecision {
    match input["type"].as_str() {
        Some("snapshot") | Some("screenshot") | Some("list-tabs") => PermissionDecision::allow(),
        Some(action) => PermissionDecision::ask(format!(
            "browser action `{action}` can alter a logged-in session or execute code"
        )),
        None => PermissionDecision::ask("browser action requires permission"),
    }
}

/// POSIX single-quote for wrapping the command in bash -lc '…'.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---------------------------------------------------------------------------
// VmFs — file bridge
// ---------------------------------------------------------------------------

pub struct VmFsTool;

#[async_trait]
impl Tool for VmFsTool {
    fn name(&self) -> &str {
        "VmFs"
    }
    fn prompt(&self) -> &str {
        "Move files between the host project and a microVM. Actions: put, get, list. put: \"localPath\", \"remotePath\"; get: \"remotePath\", \"localPath\"? (defaults to spool dir); list: \"path\"?. Retrieved files land under .nonoclaw/vm/<name>/spool/ where the Read tool can access them."
    }
    fn description(&self) -> &str {
        "File bridge host↔VM: put/get/list."
    }
    fn snippet(&self) -> String {
        "Copy files host→VM (put) and VM→host (get); list VM directories.".into()
    }
    fn prompt_guidelines(&self) -> &[&str] {
        &[
            "get files into the host spool dir then Read them — do not cat large files over SSH.",
            "put uses scp -r: both files and directories work.",
        ]
    }
    async fn check_permissions(&self, input: &Value, _ctx: &ToolCtx<'_>) -> PermissionDecision {
        vmfs_permission(input)
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "type": {"type": "string", "enum": ["put", "get", "list"],
                          "description": "put: host→VM; get: VM→host; list: VM dir listing"},
                "vm": {"type": "string"},
                "localPath": {"type": "string", "description": "host path (put/get)"},
                "vmPath": {"type": "string", "description": "VM path (put/get/list)"}
            },
            "required": ["type"]
        })
    }
    fn is_read_only(&self, input: &Value) -> bool {
        matches!(input["type"].as_str(), Some("list"))
    }
    fn is_destructive(&self, input: &Value) -> bool {
        matches!(input["type"].as_str(), Some("put") | Some("get"))
    }
    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false // scp copies race on same paths
    }
    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        _cancel: CancellationToken,
    ) -> Result<ToolResult> {
        let name = input["vm"].as_str().unwrap_or("default");
        let action = input["type"].as_str().unwrap_or_default();
        if is_native(ctx.cwd) && matches!(action, "put" | "get") {
            return Err(Error::Other(
                "VM 原生项目没有宿主机工作副本，请直接使用项目文件工具".into(),
            ));
        }
        let isolated = settings_for(ctx.cwd).workspace_mode.as_deref() == Some("isolated");
        let (inst, _transfer) = super::workspace::prepare(ctx.cwd, name, isolated).await?;
        match action {
            "put" => {
                let local = input["localPath"].as_str().unwrap_or_default();
                let vm_path = input["vmPath"].as_str().unwrap_or_default();
                if local.is_empty() || vm_path.is_empty() {
                    return Ok(ToolResult::error("localPath and vmPath required"));
                }
                let host = super::workspace::local_path(ctx.cwd, local)?;
                if !host.exists() {
                    return Ok(ToolResult::error(format!("{} not found", host.display())));
                }
                // ensure remote dir exists
                let parent = parent_of(vm_path);
                let _ = ssh::exec(
                    ctx.cwd,
                    &inst,
                    &format!("mkdir -p {}", shell_quote(&parent)),
                    15,
                )
                .await;
                match ssh::put(ctx.cwd, &inst, &host, vm_path).await {
                    Ok(()) => Ok(ToolResult::ok(format!(
                        "put {} → vm:{vm_path}",
                        host.display()
                    ))),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "get" => {
                let vm_path = input["vmPath"].as_str().unwrap_or_default();
                if vm_path.is_empty() {
                    return Ok(ToolResult::error("vmPath required"));
                }
                if crate::sensitive::is_sensitive_guest_path(vm_path) {
                    return Err(Error::Other(
                        "VM file tools refuse guest paths that may contain credentials".into(),
                    ));
                }
                let spool = ssh::spool_dir(ctx.cwd, name);
                tokio::fs::create_dir_all(&spool)
                    .await
                    .map_err(|e| Error::Other(e.to_string()))?;
                let file_name = Path::new(vm_path)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "file".into());
                let local = spool.join(&file_name);
                match ssh::get(ctx.cwd, &inst, vm_path, &local).await {
                    Ok(()) => {
                        let meta = tokio::fs::metadata(&local).await.ok();
                        Ok(ToolResult::ok(format!(
                            "got vm:{vm_path} → {} ({})",
                            local.display(),
                            meta.map(|m| format!("{} bytes", m.len()))
                                .unwrap_or_default()
                        )))
                    }
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "list" => {
                let vm_path = input["vmPath"].as_str().unwrap_or("/");
                match ssh::exec(
                    ctx.cwd,
                    &inst,
                    &format!("ls -la --time-style=+ {}", shell_quote(vm_path)),
                    20,
                )
                .await
                {
                    Ok((code, out)) => Ok(ToolResult::ok(format!("[exit {code}]\n{out}"))),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            other => Ok(ToolResult::error(format!("unknown action {other:?}"))),
        }
    }
}

fn parent_of(p: &str) -> String {
    match p.rfind('/') {
        Some(0) => "/".into(),
        Some(i) => p[..i].into(),
        None => ".".into(),
    }
}

// ---------------------------------------------------------------------------
// VmBrowser — Computer Use over CDP
// ---------------------------------------------------------------------------

pub struct VmBrowserTool;

static SHOT_SEQ: AtomicU32 = AtomicU32::new(1);

#[async_trait]
impl Tool for VmBrowserTool {
    fn name(&self) -> &str {
        "VmBrowser"
    }
    fn prompt(&self) -> &str {
        "Computer Use: drive the real Chrome inside a microVM via CDP. Actions: navigate, snapshot, screenshot, click, type, key, scroll, eval. click uses \"x\",\"y\" coordinates from snapshot; type inserts text into the focused element; eval runs JS. Screenshots are PNG saved under .nonoclaw/vm/<name>/spool/ for the user; the tool returns a DOM text snapshot with numbered clickable elements and coordinates."
    }
    fn description(&self) -> &str {
        "Computer Use: drive the real Chrome inside the VM (navigate/snapshot/screenshot/click/type/scroll/eval)."
    }
    fn snippet(&self) -> String {
        "Browser automation in the VM: navigate, element map, screenshot, click, type, eval.".into()
    }
    fn prompt_guidelines(&self) -> &[&str] {
        &[
            "Workflow: navigate → snapshot → click by coordinates / type / scroll → snapshot again.",
            "Snapshots carry precise coordinates; screenshots are for the user, not the model.",
        ]
    }
    async fn check_permissions(&self, input: &Value, _ctx: &ToolCtx<'_>) -> PermissionDecision {
        browser_permission(input)
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "type": {"type": "string",
                    "enum": ["navigate", "snapshot", "screenshot", "click", "type",
                             "scroll", "eval", "list-tabs", "new-tab"],
                    "description": "browser action"},
                "vm": {"type": "string"},
                "url": {"type": "string", "description": "navigate/new-tab"},
                "x": {"type": "integer", "description": "click/scroll viewport x"},
                "y": {"type": "integer", "description": "click/scroll viewport y"},
                "dx": {"type": "integer", "description": "scroll delta x"},
                "dy": {"type": "integer", "description": "scroll delta y"},
                "text": {"type": "string", "description": "type: text to enter"},
                "submit": {"type": "boolean", "description": "type: press Enter after"},
                "expression": {"type": "string", "description": "eval: JS expression"},
                "fullPage": {"type": "boolean", "description": "screenshot: capture full page"}
            },
            "required": ["type"]
        })
    }
    fn is_read_only(&self, input: &Value) -> bool {
        matches!(
            input["type"].as_str(),
            Some("snapshot") | Some("screenshot") | Some("list-tabs")
        )
    }
    fn is_destructive(&self, input: &Value) -> bool {
        matches!(
            input["type"].as_str(),
            Some("navigate")
                | Some("click")
                | Some("type")
                | Some("key")
                | Some("scroll")
                | Some("eval")
                | Some("new-tab")
        )
    }
    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }
    async fn call(
        &self,
        input: Value,
        ctx: &ToolCtx<'_>,
        _cancel: CancellationToken,
    ) -> Result<ToolResult> {
        let name = input["vm"].as_str().unwrap_or("default");
        let native = is_native(ctx.cwd);
        if native && name != "default" {
            return Err(Error::Other("Only the project browser is available".into()));
        }
        let action = input["type"].as_str().unwrap_or_default();
        let isolated = settings_for(ctx.cwd).workspace_mode.as_deref() == Some("isolated");
        let (inst, _transfer) = super::workspace::prepare(ctx.cwd, name, isolated).await?;
        match action {
            "navigate" => {
                let url = input["url"].as_str().unwrap_or("about:blank");
                match super::cdp::navigate(&inst, url).await {
                    Ok(_) => Ok(ToolResult::ok(format!(
                        "navigated to {url} — follow with snapshot"
                    ))),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "snapshot" => match super::cdp::eval(&inst, SNAPSHOT_JS).await {
                Ok(v) => Ok(ToolResult::ok(
                    v.as_str().unwrap_or("(empty snapshot)").to_string(),
                )),
                Err(e) => Ok(ToolResult::error(e)),
            },
            "screenshot" => {
                let full = input["fullPage"].as_bool().unwrap_or(false);
                match super::cdp::screenshot(&inst, full).await {
                    Ok(b64) => {
                        if native {
                            let bytes = crate::base64_decode(&b64).map_err(Error::Other)?;
                            let path = ssh::save_screenshot(ctx.cwd, &inst, &bytes)
                                .await
                                .map_err(Error::Other)?;
                            return Ok(ToolResult::ok(format!(
                                "VM screenshot: {path} ({} bytes). Use Bash for image processing or snapshot for DOM details.",
                                bytes.len()
                            )).in_vm());
                        }
                        let spool = ssh::spool_dir(ctx.cwd, name);
                        let _ = tokio::fs::create_dir_all(&spool).await;
                        let n = SHOT_SEQ.fetch_add(1, Ordering::SeqCst);
                        let path = spool.join(format!("shot-{n}.png"));
                        let bytes = crate::base64_decode(&b64).map_err(Error::Other)?;
                        tokio::fs::write(&path, &bytes)
                            .await
                            .map_err(|e| Error::Other(e.to_string()))?;
                        Ok(ToolResult::ok(format!(
                            "screenshot saved: {} ({} bytes)",
                            path.display(),
                            bytes.len()
                        )))
                    }
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "click" => {
                let x = input["x"].as_i64().unwrap_or(0);
                let y = input["y"].as_i64().unwrap_or(0);
                match super::cdp::click(&inst, x, y).await {
                    Ok(()) => Ok(ToolResult::ok(format!("clicked ({x},{y})"))),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "type" => {
                let text = input["text"].as_str().unwrap_or_default();
                let submit = input["submit"].as_bool().unwrap_or(false);
                match super::cdp::type_text(&inst, text, submit).await {
                    Ok(()) => Ok(ToolResult::ok(format!(
                        "typed {} chars{}",
                        text.len(),
                        if submit { " + Enter" } else { "" }
                    ))),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "scroll" => {
                let x = input["x"].as_i64().unwrap_or(640);
                let y = input["y"].as_i64().unwrap_or(400);
                let dx = input["dx"].as_i64().unwrap_or(0);
                let dy = input["dy"].as_i64().unwrap_or(600);
                match super::cdp::scroll(&inst, x, y, dx, dy).await {
                    Ok(()) => Ok(ToolResult::ok(format!("scrolled by ({dx},{dy})"))),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "eval" => {
                let expr = input["expression"].as_str().unwrap_or_default();
                match super::cdp::eval(&inst, expr).await {
                    Ok(v) => Ok(ToolResult::ok(
                        serde_json::to_string_pretty(&v).unwrap_or_default(),
                    )),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            "list-tabs" => match super::cdp::list_tabs(&inst).await {
                Ok(v) => {
                    let mut out = String::new();
                    if let Some(arr) = v.as_array() {
                        for t in arr {
                            out.push_str(&format!(
                                "- [{}] {} {}\n",
                                t.get("type").and_then(Value::as_str).unwrap_or("?"),
                                t.get("title").and_then(Value::as_str).unwrap_or(""),
                                t.get("url").and_then(Value::as_str).unwrap_or(""),
                            ));
                        }
                    }
                    Ok(ToolResult::ok(out))
                }
                Err(e) => Ok(ToolResult::error(e)),
            },
            "new-tab" => {
                let url = input["url"].as_str().unwrap_or("about:blank");
                match super::cdp::new_tab(&inst, url).await {
                    Ok(_) => Ok(ToolResult::ok(format!("opened {url}"))),
                    Err(e) => Ok(ToolResult::error(e)),
                }
            }
            other => Ok(ToolResult::error(format!("unknown action {other:?}"))),
        }
    }
}

/// DOM snapshot: visible text outline + numbered interactive elements with
/// viewport coordinates (the model's "eyes" — cheaper and more precise than
/// screenshots for most tasks).
const SNAPSHOT_JS: &str = r#"(() => {
  const out = [];
  const els = [...document.querySelectorAll('a,button,input,select,textarea,[role=button],[onclick],h1,h2,h3')];
  let i = 0;
  for (const el of els) {
    const r = el.getBoundingClientRect();
    if (r.width === 0 || r.height === 0) continue;
    const cx = Math.round(r.x + r.width/2), cy = Math.round(r.y + r.height/2);
    if (cy < -100 || cy > innerHeight + 100) continue;
    const label = (el.innerText || el.value || el.placeholder || el.getAttribute('aria-label') || '').trim().slice(0,80).replace(/\n/g,' ');
    out.push(`[${i}] (${cx},${cy}) <${el.tagName.toLowerCase()}> ${label}`);
    i++;
    if (i >= 120) break;
  }
  const text = document.body.innerText.replace(/\n{3,}/g,'\n\n').slice(0, 3000);
  return `URL: ${location.href}\nTITLE: ${document.title}\nscrollY: ${scrollY} viewport: ${innerWidth}x${innerHeight}\n\n== text ==\n${text}\n\n== interactive elements ==\n${out.join('\n')}`;
})()"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        let data = b"hello png \x00\x01\x02".to_vec();
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let enc = STANDARD.encode(&data);
        assert_eq!(crate::base64_decode(&enc).unwrap(), data);
    }

    #[test]
    fn accepts_wrapped_and_unpadded_base64() {
        assert_eq!(crate::base64_decode("a=G\r\nk").unwrap(), b"hi");
        assert_eq!(
            crate::base64_decode("?").unwrap_err(),
            "bad base64 byte 0x3f"
        );
    }

    #[test]
    fn shell_quote_escapes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn sensitive_vm_actions_require_confirmation() {
        assert!(matches!(
            vm_permission(&serde_json::json!({"type": "destroy"})),
            PermissionDecision::Ask { .. }
        ));
        assert!(matches!(
            vmfs_permission(&serde_json::json!({"type": "put"})),
            PermissionDecision::Ask { .. }
        ));
        assert!(matches!(
            vmfs_permission(&serde_json::json!({"type": "get"})),
            PermissionDecision::Ask { .. }
        ));
        assert!(matches!(
            browser_permission(&serde_json::json!({"type": "navigate"})),
            PermissionDecision::Ask { .. }
        ));
        assert!(matches!(
            browser_permission(&serde_json::json!({"type": "eval"})),
            PermissionDecision::Ask { .. }
        ));
        assert!(browser_permission(&serde_json::json!({"type": "snapshot"})).is_allow());
        assert!(VmFsTool.is_destructive(&serde_json::json!({"type": "put"})));
        assert!(VmBrowserTool.is_destructive(&serde_json::json!({"type": "navigate"})));
        assert!(!VmBrowserTool.is_destructive(&serde_json::json!({"type": "snapshot"})));
    }

    #[tokio::test]
    async fn tools_wait_for_pending_lifecycle_transitions() {
        let root = tempfile::tempdir().unwrap();
        let guard = VM_LIFECYCLE_LOCK.lock().await;
        let mut ready = Box::pin(ready_instance(root.path(), "missing-named-guest"));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut ready)
                .await
                .is_err()
        );
        drop(guard);
        assert!(ready.await.is_err());
        assert!(ready_instance(root.path(), "../default").await.is_err());
    }

    #[tokio::test]
    async fn release_project_vms_stops_guest_bound_to_that_project() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let name = format!("rel-{}", uuid::Uuid::new_v4());
        let inst = VmInstance {
            name: name.clone(),
            backend: VmBackend::Qemu,
            state: VmState::Running,
            slot: 1,
            cpus: 1,
            mem_mb: 256,
            disk_mb: 512,
            image: "base".into(),
            created_at: 1,
            updated_at: 1,
            ssh_port: 2222,
            cdp_port: 0,
            vnc_port: 0,
            started_project: Some(project.to_string_lossy().into_owned()),
            pending_migration: None,
        };
        save_instance(&project, &inst).unwrap();
        write_supervisor_owner(&project, &name).unwrap();
        assert!(crate::vm::backend::supervisor_owned_by(&project, &name));

        // A dead supervisor cannot certify the isolated worktree. Keep
        // ownership and recovery state until an explicit override.
        let dir = instance_dir(&project, &name);
        std::fs::write(dir.join("sync-v2.json"), b"{}").unwrap();
        assert!(release_project_vms(&project, false).await.is_err());
        assert!(supervisor_owned_by(&project, &name));
        assert!(dir.join("sync-pending").exists());
        release_project_vms(&project, true).await.unwrap();
        assert!(dir.join("sync-pending").exists());

        let raw =
            std::fs::read_to_string(instance_dir(&project, &name).join("state.json")).unwrap();
        let saved: VmInstance = serde_json::from_str(&raw).unwrap();
        assert_eq!(saved.state, VmState::Stopped);
        assert!(saved.started_project.is_none());
        assert!(!crate::vm::backend::supervisor_owned_by(&project, &name));
        let vm = crate::vm::backend::vm_root(&project);
        let _ = std::fs::remove_dir_all(&vm);
        if let Some(project_dir) = vm.parent() {
            let _ = std::fs::remove_dir(project_dir);
        }
    }
}
