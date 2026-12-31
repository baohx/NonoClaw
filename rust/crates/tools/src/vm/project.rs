//! Per-project execution policy. A native project's cwd is only an identity for
//! sessions, permissions and the UI. Its default disk owns the only worktree.
use super::{backend, git_action, workspace_migration, VmInstance, VmSettings};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectMode {
    #[default]
    Native,
    Hybrid,
    Local,
    // Existing Firecracker/NFS projects only.
    Shared,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
enum Workspace {
    Initializing { source: String, branch: String },
    Ready,
}

fn data_dir() -> Option<PathBuf> {
    let root = nonoclaw_core::nonoclaw_data_dir()?;
    let root = std::path::absolute(root).ok()?;
    Some(root.canonicalize().unwrap_or(root))
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn valid_name(name: &str) -> bool {
    name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

pub(super) fn native_root(cwd: &Path) -> Option<PathBuf> {
    let base = data_dir()?;
    let cwd = canonical(cwd);
    if !cwd.starts_with(base.join("native-workspaces")) {
        return workspace_migration::native_root(&cwd);
    }
    let name = cwd
        .strip_prefix(base.join("native-workspaces"))
        .ok()?
        .to_str()?;
    valid_name(name).then(|| base.join("native-vms").join(name))
}

pub fn is_native(cwd: &Path) -> bool {
    native_root(cwd).is_some()
}

fn state(root: &Path) -> Result<Workspace> {
    Ok(serde_json::from_slice(
        &fs::read(root.join("workspace.json"))
            .context("native workspace metadata unavailable; refusing to create a replacement")?,
    )?)
}

fn write_state(root: &Path, value: &Workspace) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(root.join("workspace.json"))?;
    #[cfg(unix)]
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

// Store explicit host policy outside the project. A checkout must not be able
// to opt into host execution by adding a settings file. Include directory
// identity so replacing a directory doesn't silently transfer the policy.
pub(super) fn policy_path(base: &Path, cwd: &Path) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(cwd.as_os_str().as_encoded_bytes());
    #[cfg(unix)]
    if let Ok(meta) = cwd.metadata() {
        use std::os::unix::fs::MetadataExt;
        hash.update(meta.dev().to_le_bytes());
        hash.update(meta.ino().to_le_bytes());
        if let Ok(birth) = meta.created().and_then(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .map_err(std::io::Error::other)
        }) {
            hash.update(birth.as_nanos().to_le_bytes());
        }
    }
    base.join("project-modes")
        .join(format!("{:x}.json", hash.finalize()))
}

pub fn settings_for(cwd: &Path) -> VmSettings {
    let mut settings = backend::load_vm_settings();
    let Some(base) = data_dir() else {
        return settings;
    };
    let cwd = canonical(cwd);
    let mode = if cwd.starts_with(base.join("native-workspaces")) {
        ProjectMode::Native
    } else if let Some(mode) = workspace_migration::mode(&cwd) {
        mode
    } else {
        match fs::read(policy_path(&base, &cwd)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return settings,
            Ok(bytes) if matches!(serde_json::from_slice(&bytes), Ok(ProjectMode::Local)) => {
                ProjectMode::Local
            }
            _ => ProjectMode::Hybrid,
        }
    };
    settings.default_execution = Some(
        if mode == ProjectMode::Local {
            "host"
        } else {
            "vm"
        }
        .into(),
    );
    settings.workspace_mode = Some("isolated".into());
    settings
}

pub fn vm_mode_for(cwd: &Path) -> bool {
    settings_for(cwd).vm_mode()
}

pub fn project_mode(cwd: &Path) -> ProjectMode {
    if is_native(cwd) {
        return ProjectMode::Native;
    }
    let settings = settings_for(cwd);
    if !settings.vm_mode() {
        ProjectMode::Local
    } else if settings.workspace_mode.as_deref() == Some("isolated") {
        ProjectMode::Hybrid
    } else {
        ProjectMode::Shared
    }
}

pub fn validate_project_dir(cwd: &Path) -> Result<()> {
    if let Some(base) = data_dir() {
        let cwd = canonical(cwd);
        ensure!(
            !cwd.starts_with(base.join("native-vms")),
            "private VM storage is not a project"
        );
        if cwd.starts_with(base.join("native-workspaces")) {
            let root = native_root(&cwd).context("invalid native workspace")?;
            state(&root)?;
        } else if let Some(root) = workspace_migration::validate(&cwd)? {
            ensure!(
                matches!(state(&root)?, Workspace::Ready),
                "迁移后的原生工作区状态无效"
            );
        }
    }
    Ok(())
}

pub(super) fn mark_ready(root: &Path) -> Result<()> {
    write_state(root, &Workspace::Ready)
}

pub fn create_project(
    mode: ProjectMode,
    name: &str,
    path: &str,
    source: &str,
    branch: &str,
) -> Result<PathBuf> {
    let base = data_dir().context("NonoClaw data directory is unavailable")?;
    fs::create_dir_all(&base)?;
    if mode == ProjectMode::Native {
        ensure!(
            path.is_empty() && valid_name(name),
            "请输入有效的项目名，首字符为字母或数字，可包含 . - _，最多 100 个字符"
        );
        git_action::validate_native_source(source, branch)?;
        let parent = base.join("native-workspaces");
        let vms = base.join("native-vms");
        for dir in [&parent, &vms] {
            fs::create_dir_all(dir)?;
            ensure!(
                dir.canonicalize()? == *dir,
                "native workspace storage must not be a symbolic link"
            );
        }
        let cwd = parent.join(name);
        let root = vms.join(name);
        fs::create_dir(&cwd).context("无法新建原生项目，请检查名称是否已经存在")?;
        if let Err(e) = fs::create_dir(&root) {
            let _ = fs::remove_dir(&cwd);
            anyhow::bail!("无法创建 VM 存储，已有磁盘不会被覆盖: {e}");
        }
        if let Err(e) = write_state(
            &root,
            &Workspace::Initializing {
                source: source.into(),
                branch: branch.into(),
            },
        ) {
            let _ = fs::remove_dir(&root);
            let _ = fs::remove_dir(&cwd);
            return Err(e);
        }
        return Ok(cwd);
    }
    ensure!(
        mode != ProjectMode::Shared && source.is_empty() && branch.is_empty(),
        "GitHub 克隆仅适用于 VM 原生项目"
    );
    let path = Path::new(path);
    ensure!(path.is_absolute(), "请选择新目录的绝对路径");
    let existed = path.exists();
    let cwd = if existed {
        ensure!(path.is_dir(), "所选项目路径不是文件夹");
        let cwd = path.canonicalize().context("无法解析所选项目文件夹")?;
        ensure!(
            cwd.read_dir()?.next().is_none(),
            "所选项目文件夹不为空，请使用“添加已有目录”打开现有项目"
        );
        cwd
    } else {
        let parent = path
            .parent()
            .context("missing project parent")?
            .canonicalize()?;
        parent.join(path.file_name().context("missing project name")?)
    };
    ensure!(
        !cwd.starts_with(&base),
        "不能在 NonoClaw 管理目录下创建本地目录"
    );
    let dir = base.join("project-modes");
    fs::create_dir_all(&dir)?;
    ensure!(
        !policy_path(&base, &cwd).exists(),
        "该目录已经注册为项目，请直接切换或使用“添加已有目录”"
    );
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &mode)?;
    file.as_file().sync_all()?;
    if !existed {
        fs::create_dir(&cwd).context("无法创建项目目录，请选择一个可创建的文件夹")?;
    }
    if let Err(e) = file.persist(policy_path(&base, &cwd)) {
        if !existed {
            let _ = fs::remove_dir(&cwd);
        }
        return Err(e.into());
    }
    Ok(cwd)
}

pub(super) fn allow_create(cwd: &Path) -> Result<()> {
    if let Some(root) = native_root(cwd) {
        ensure!(
            matches!(state(&root)?, Workspace::Initializing { .. }),
            "原生工作区磁盘或状态缺失，请从备份恢复，已阻止重新创建"
        );
    }
    Ok(())
}

pub(super) fn ready(cwd: &Path) -> bool {
    native_root(cwd).is_none_or(|root| matches!(state(&root), Ok(Workspace::Ready)))
}

// Called under the lifecycle and on-disk VM locks. A failed clone remains
// pending, never a usable (empty) workspace. A restart never resets HEAD.
pub(super) async fn initialize(cwd: &Path, inst: &VmInstance) -> Result<()> {
    let Some(root) = native_root(cwd) else {
        return Ok(());
    };
    if let Workspace::Initializing { source, branch } = state(&root)? {
        git_action::prepare_native(cwd, inst, &source, &branch).await?;
        mark_ready(&root)?;
    }
    Ok(())
}

// Keep workspace operations and VM shutdown fenced through the SSH request.
pub async fn native_files(
    cwd: &Path,
    target: Option<&str>,
    skip: &[&str],
    depth: u32,
    limit: usize,
) -> Result<String> {
    ensure!(is_native(cwd), "requires a native workspace");
    // Native workspaces have no host↔guest sync baseline. Read-only VM
    // queries must not wait behind an isolated-workspace transfer lock.
    let (inst, _guard) = super::workspace::prepare(cwd, "default", false).await?;
    let args = serde_json::to_string(&(
        super::workspace::workspace_root(cwd),
        target,
        skip,
        depth,
        limit,
    ))?;
    let quote = |s: &str| s.replace('\'', "'\\''");
    let cmd = format!(
        "python3 -I -c '{}' '{}'",
        quote(include_str!("native_tree.py")),
        quote(&args)
    );
    let (status, out) = super::ssh::exec(cwd, &inst, &cmd, 20)
        .await
        .map_err(anyhow::Error::msg)?;
    ensure!(
        status == 0,
        "无法访问 VM 内的项目文件，请检查工作区和文件路径"
    );
    Ok(out)
}

/// Open a native-workspace file in the guest desktop. Memory files can be
/// created by the host-side session service even though the native checkout
/// itself lives only in the VM. Import a missing memory file once so Insight
/// links remain usable, while never replacing a guest version that already
/// exists.
pub async fn native_open_file(cwd: &Path, target: &str) -> Result<()> {
    ensure!(is_native(cwd), "requires a native workspace");
    let guest_root = super::workspace::workspace_root(cwd);
    let relative = Path::new(target)
        .strip_prefix(&guest_root)
        .or_else(|_| Path::new(target).strip_prefix(cwd))
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(target);
    let relative_path = Path::new(relative);
    let safe = relative_path.components().all(|component| {
        matches!(component, std::path::Component::Normal(name)
            if name != ".git" && !name.to_string_lossy().starts_with(".nonoclaw-sync-"))
            || matches!(component, std::path::Component::CurDir)
    });
    ensure!(
        safe && !relative.is_empty(),
        "invalid native workspace path"
    );
    let (inst, _guard) = super::workspace::prepare(cwd, "default", false).await?;
    let root = guest_root;
    let quote = |value: &str| value.replace('\'', "'\\''");
    // Native VM contents are authoritative. A missing file is reported to the
    // UI and is never silently repopulated from the host checkout.
    let args = serde_json::to_string(&(root, Some(relative), Vec::<&str>::new(), 0_u32, 0_usize))?;
    let cmd = format!(
        "python3 -I -c '{}' '{}'",
        quote(include_str!("native_tree.py")),
        quote(&args)
    );
    let (open_status, _) = super::ssh::exec(cwd, &inst, &cmd, 20)
        .await
        .map_err(anyhow::Error::msg)?;
    ensure!(open_status == 0, "无法在 VM 桌面打开文件，请检查文件路径");
    Ok(())
}

/// Read project memory from the native VM. Native workspaces have no
/// host-side project checkout, so Insight and the memory tool must use the
/// guest as their source of truth.
pub async fn native_memory_files(cwd: &Path, kind: &str) -> Result<Vec<(String, String)>> {
    ensure!(is_native(cwd), "requires a native workspace");
    ensure!(
        matches!(kind, "facts" | "beads"),
        "invalid native memory kind"
    );
    let (inst, _guard) = super::workspace::prepare(cwd, "default", false).await?;
    let root = format!(
        "{}/.nonoclaw/memory/{kind}",
        super::workspace::workspace_root(cwd)
    );
    let quote = |value: &str| value.replace('\'', "'\\''");
    let script = r#"import json, pathlib, sys
root = pathlib.Path(sys.argv[1])
files = []
if root.is_dir():
    for path in sorted(root.glob('*.md')):
        if path.is_file():
            files.append((path.name, path.read_text(encoding='utf-8', errors='replace')))
print(json.dumps(files, ensure_ascii=False))"#;
    let cmd = format!("python3 -I -c '{}' '{}'", quote(script), quote(&root));
    let (status, output) = super::ssh::exec(cwd, &inst, &cmd, 20)
        .await
        .map_err(anyhow::Error::msg)?;
    ensure!(status == 0, "无法读取 VM 记忆目录");
    serde_json::from_str(&output).map_err(|_| anyhow::anyhow!("VM 记忆内容格式无效"))
}

/// Copy project-local NonoClaw metadata into a newly migrated native VM.
/// Runtime caches, sessions and VM state stay host-owned. User-authored
/// rules, artifacts, memory and SDD data move with the project.
pub async fn import_native_metadata(cwd: &Path, inst: &VmInstance) -> Result<()> {
    ensure!(is_native(cwd), "requires a native workspace");
    let source = cwd.join(".nonoclaw");
    if !source.is_dir() {
        return Ok(());
    }
    let root = super::workspace::workspace_root(cwd);
    let remote = format!("{root}/.nonoclaw");
    let quote = |value: &str| value.replace('\'', "'\\''");
    let (status, _) = super::ssh::exec(cwd, inst, &format!("mkdir -p '{}'", quote(&remote)), 15)
        .await
        .map_err(anyhow::Error::msg)?;
    ensure!(status == 0, "无法准备 VM 项目元数据目录");
    // Keep session/vector indexes host-owned. They are derived caches and can
    // be rebuilt, while facts and beads are project-authored metadata.
    let allowed = [
        "NONOCLAW.md",
        "NONOCLAW.local.md",
        "rules",
        "memory/facts",
        "memory/beads",
        "artifacts",
        "plans",
        "agents",
        "skills",
        "graphs",
        "todo.md",
        "todo-pi-borrow.md",
        "todo-round2.md",
        "todo-round3.md",
    ];
    for name in allowed {
        let local = source.join(name);
        if local.exists() {
            let remote_target = format!("{remote}/{name}");
            let remote_parent = Path::new(&remote_target)
                .parent()
                .context("无法计算 VM 元数据父目录")?
                .to_string_lossy()
                .into_owned();
            let (status, output) = super::ssh::exec(
                cwd,
                inst,
                &format!("mkdir -p '{}'", quote(&remote_parent)),
                15,
            )
            .await
            .map_err(anyhow::Error::msg)?;
            ensure!(status == 0, "无法准备 VM 项目元数据目录: {output}");
            // scp treats a directory source as an entry to place inside the
            // destination directory. Pass the parent for directories so
            // `plans` becomes `.nonoclaw/plans`, never `.nonoclaw/plans/plans`.
            let destination = if local.is_dir() {
                remote_parent.as_str()
            } else {
                remote_target.as_str()
            };
            super::ssh::put(cwd, inst, &local, destination)
                .await
                .map_err(anyhow::Error::msg)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_names_are_single_safe_components() {
        for name in [
            "",
            ".",
            "..",
            "-opt",
            "a/b",
            "a\\b",
            "x y",
            &"a".repeat(101),
        ] {
            assert!(!valid_name(name));
        }
        assert!(valid_name("Hello.World-1_a"));
    }

    #[test]
    fn native_metadata_directories_use_the_parent_as_scp_destination() {
        for name in ["plans", "memory/facts", "artifacts"] {
            let target = format!("/workspace/NonoClaw/.nonoclaw/{name}");
            let parent = Path::new(&target).parent().unwrap().to_string_lossy();
            assert!(!parent.ends_with(name));
        }
        assert!(Path::new("NONOCLAW.md").parent().is_some());
    }

    #[test]
    fn initialization_state_is_durable_and_drops_the_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(state(root).is_err());
        write_state(
            root,
            &Workspace::Initializing {
                source: "repo".into(),
                branch: "main".into(),
            },
        )
        .unwrap();
        assert!(matches!(state(root), Ok(Workspace::Initializing { .. })));
        write_state(root, &Workspace::Ready).unwrap();
        assert!(matches!(state(root), Ok(Workspace::Ready)));
        assert!(!fs::read_to_string(root.join("workspace.json"))
            .unwrap()
            .contains("repo"));
    }
}
