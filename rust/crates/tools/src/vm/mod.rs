//! microVM subsystem (QEMU by default, optional Firecracker on Linux/KVM).
//!
//! A persistent microVM gives the agent a complete disposable Linux machine with
//! a real browser (Chrome + CDP), a filesystem and terminal (SSH), MCP-style
//! structured access, and Computer Use (CDP-driven). Private instance state
//! lives under the per-project NonoClaw data root; screenshot spools stay in
//! `<cwd>/.nonoclaw/vm/<name>/spool/` so the project can read them.
//!
//! Layout:
//! - [`backend`]  — `VmBackend` trait, per-instance state, lifecycle (start/stop)
//! - [`ssh`]      — host↔guest channel: exec / put / get via system `ssh` binary
//! - [`cdp`]      — Chrome DevTools Protocol client over TCP (guest port forward)
//! - [`tools`]    — agent-facing tools: `Vm`, `VmExec`, `VmFs`, `VmBrowser`

mod align;
pub mod backend;
pub mod bash_route;
pub mod blender;
pub mod cdp;
pub mod desktop;
pub mod firecracker;
pub mod git;
pub mod git_action;
pub(crate) mod git_remote;
mod github;
mod github_api;
#[cfg(unix)]
mod github_app;
#[cfg(unix)]
mod github_cloud;
#[cfg(unix)]
mod github_publish;
mod github_wire;
mod incoming_host;
mod migration;
pub mod project;
pub mod qemu;
pub mod sdd;
pub mod ssh;
mod sync;
mod sync_host;
pub mod tools;
pub mod usage;
pub mod workspace;
pub mod workspace_migration;

pub use backend::{
    guest_ip_for, instances_dir, load_vm_settings, same_dir, scan_instances, vm_mode, vm_root,
    VmBackend, VmInstance, VmSettings, VmState,
};
pub use bash_route::maybe_run_in_vm;
pub use sync::{desktop_sync, sync_conflicts};
pub use tools::{
    prewarm_default, ready_instance, release_project_vms, VmBrowserTool, VmExecTool, VmFsTool,
    VmTool,
};
pub use usage::ensure_user_vm_usage;

pub fn validate_github_auth(cwd: &std::path::Path) -> anyhow::Result<()> {
    project::validate_project_dir(cwd)?;
    #[cfg(unix)]
    github::validate(cwd)?;
    #[cfg(not(unix))]
    anyhow::ensure!(
        std::env::var("NONOCLAW_VM_GITHUB_AUTH").as_deref() != Ok("app"),
        "GitHub App requires a Unix backend"
    );
    Ok(())
}
