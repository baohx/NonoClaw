//! A single durable pointer selects the disk. The hybrid VM stays in place,
//! including its sync manifest, and each native VM gets a fresh private root.
use super::{backend, project, project::ProjectMode, VmBackend, VmInstance, VmState};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MigrationAction {
    Migrate,
    Rollback,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum State {
    Native,
    // Preserve the restored Git branch until an explicit host alignment.
    Restored,
    Hybrid,
}

#[derive(Serialize, Deserialize)]
struct Migration {
    id: String,
    identity: PathBuf,
    state: State,
    original: Disk,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Disk {
    created_at: i64,
    size: u64,
    modified: std::time::SystemTime,
    metadata_sha256: String,
    #[cfg(unix)]
    inode: u64,
}

fn marker(cwd: &Path) -> PathBuf {
    backend::project_key(cwd).join("workspace-migration.json")
}

fn identity(cwd: &Path) -> PathBuf {
    project::policy_path(Path::new(""), cwd)
}

fn storage(cwd: &Path) -> PathBuf {
    backend::private_data_root(cwd).join("native-vms/.migrations")
}

fn metadata_marker(cwd: &Path) -> PathBuf {
    backend::project_key(cwd).join("native-metadata-imported")
}

pub(super) fn needs_metadata_import(cwd: &Path) -> bool {
    read(cwd).is_ok_and(|migration| {
        migration.is_some_and(|m| m.state == State::Native && !metadata_marker(cwd).exists())
    })
}

pub(super) fn mark_metadata_imported(cwd: &Path) -> Result<()> {
    let path = metadata_marker(cwd);
    let parent = path.parent().context("迁移元数据目录不可用")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(b"imported\n")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn clear_metadata_marker(cwd: &Path) -> Result<()> {
    match fs::remove_file(metadata_marker(cwd)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn read(cwd: &Path) -> Result<Option<Migration>> {
    let path = marker(cwd);
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => ensure!(
            other?.is_file() && path.canonicalize()? == path,
            "迁移记录路径异常"
        ),
    }
    let m: Migration = serde_json::from_reader(File::open(path)?).context("迁移记录损坏")?;
    ensure!(
        m.identity == identity(&cwd.canonicalize()?) && Uuid::parse_str(&m.id)?.to_string() == m.id,
        "项目目录已替换或迁移记录不匹配，已阻止访问 VM"
    );
    Ok(Some(m))
}

fn save(cwd: &Path, migration: &Migration) -> Result<()> {
    let path = marker(cwd);
    let parent = path.parent().unwrap();
    ensure!(
        cwd.canonicalize()? == cwd
            && identity(cwd) == migration.identity
            && parent.canonicalize()? == parent,
        "项目或 VM 存储路径已改变，请重试"
    );
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, migration)?;
    file.as_file().sync_all()?;
    file.persist(&path)?;
    // The rename already committed. A subsequent directory sync failure must
    // never cause the staged disk to be removed by a caller's error cleanup.
    #[cfg(unix)]
    if let Err(error) = File::open(parent).and_then(|f| f.sync_all()) {
        tracing::error!(%error, "could not sync workspace migration directory");
    }
    Ok(())
}

pub fn can_rollback(cwd: &Path) -> bool {
    read(cwd).is_ok_and(|m| m.is_some_and(|m| m.state == State::Native))
}

pub fn restored(cwd: &Path) -> bool {
    read(cwd).is_ok_and(|m| m.is_some_and(|m| m.state == State::Restored))
}

pub(super) fn resume_alignment(cwd: &Path) -> Result<()> {
    if let Some(mut m) = read(cwd)? {
        if m.state == State::Restored {
            m.state = State::Hybrid;
            save(&cwd.canonicalize()?, &m)?;
        }
    }
    Ok(())
}

// Infallible policy lookups must never fall through to a host checkout or the
// old disk on a bad record. The normal project-open path reports the error.
pub(super) fn mode(cwd: &Path) -> Option<ProjectMode> {
    match read(cwd) {
        Ok(None) => None,
        Ok(Some(m)) if m.state != State::Native => Some(ProjectMode::Hybrid),
        _ => Some(ProjectMode::Native),
    }
}

pub(super) fn native_root(cwd: &Path) -> Option<PathBuf> {
    match read(cwd) {
        Ok(Some(m)) if m.state == State::Native => Some(storage(cwd).join(m.id)),
        Ok(_) => None,
        Err(_) => Some(marker(cwd).join("invalid")),
    }
}

pub(super) fn validate(cwd: &Path) -> Result<Option<PathBuf>> {
    if let Some(m) = read(cwd)? {
        if m.state == State::Native {
            let root = storage(cwd).join(m.id);
            regular(&root.join("workspace.json"))?;
            let (inst, disk) = instance(&root.join("default"))?;
            ensure!(
                inst.created_at == m.original.created_at && disk.len() >= m.original.size,
                "原生工作区磁盘和迁移记录不一致"
            );
            return Ok(Some(root));
        }
    }
    Ok(None)
}

fn regular(path: &Path) -> Result<fs::Metadata> {
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("无法访问 {}", path.display()))?;
    ensure!(
        meta.is_file() && path.canonicalize()? == path,
        "VM 文件路径异常 {}",
        path.display()
    );
    Ok(meta)
}

fn instance(dir: &Path) -> Result<(VmInstance, fs::Metadata)> {
    let state = dir.join("state.json");
    regular(&state)?;
    let inst: VmInstance = serde_json::from_reader(File::open(state)?)?;
    let disk = regular(&dir.join("rootfs.img"))?;
    ensure!(
        inst.name == "default"
            && disk.len() > 0
            && disk.len() >= u64::from(inst.disk_mb) * 1024 * 1024,
        "VM 磁盘为空或不完整"
    );
    Ok((inst, disk))
}

fn offline(dir: &Path, hybrid: bool) -> Result<Disk> {
    let (inst, disk) = instance(dir)?;
    ensure!(
        inst.state == VmState::Stopped
            && inst.started_project.is_none()
            && inst.pending_migration.is_none()
            && !dir.join("sync-pending").try_exists()?
            && !super::qemu::process_up(dir),
        "VM 尚未停止或同步未完成"
    );
    if inst.backend == VmBackend::Firecracker {
        let output = std::process::Command::new("docker")
            .args(["ps", "--format", "{{.Names}}"])
            .output()?;
        ensure!(
            output.status.success()
                && !String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|name| name == super::firecracker::container_name("default")),
            "无法确认 Firecracker 已停止"
        );
    }
    let mut hash = Sha256::new();
    hash.update(fs::read(dir.join("state.json"))?);
    if hybrid {
        let manifest = dir.join("sync-v2.json");
        regular(&manifest)?;
        hash.update(fs::read(manifest)?);
    }
    Ok(Disk {
        created_at: inst.created_at,
        size: disk.len(),
        modified: disk.modified()?,
        metadata_sha256: format!("{:x}", hash.finalize()),
        #[cfg(unix)]
        inode: std::os::unix::fs::MetadataExt::ino(&disk),
    })
}

fn copy_files(cwd: &Path, src: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for name in ["rootfs.img", "state.json", "known_hosts"] {
        let source = src.join(name);
        if name == "known_hosts" && !source.try_exists()? && !source.is_symlink() {
            continue;
        }
        let len = regular(&source)?.len();
        let target = dest.join(name);
        let copied =
            fs::copy(&source, &target).context("复制 VM 失败，请检查磁盘空间及目录权限")?;
        ensure!(copied == len, "复制 VM 文件时源文件发生变化");
        File::open(target)?.sync_all()?;
    }
    #[cfg(unix)]
    if let Some(repo) = super::github::bound(cwd) {
        use std::io::Write;
        let binding = super::github::binding_path(cwd).context("无法识别 GitHub 绑定")?;
        let mut file = File::create_new(dest.join(binding.file_name().unwrap()))?;
        write!(file, "https://github.com/{repo}.git")?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    File::open(dest)?.sync_all()?;
    Ok(())
}

pub(super) fn change_mode(cwd: &Path, action: MigrationAction) -> Result<PathBuf> {
    let cwd = cwd.canonicalize()?;
    let base = backend::private_data_root(&cwd);
    ensure!(
        !base.canonicalize()?.starts_with(&cwd) && !cwd.starts_with(&base),
        "不能在项目目录内存放 VM 迁移数据"
    );
    let hybrid = backend::project_key(&cwd).join("vm/default");
    let original = offline(&hybrid, true)?;
    match action {
        MigrationAction::Migrate => {
            ensure!(
                project::project_mode(&cwd) == ProjectMode::Hybrid,
                "仅支持从混合模式迁移"
            );
            let migration = Migration {
                id: Uuid::new_v4().to_string(),
                identity: identity(&cwd),
                state: State::Native,
                original,
            };
            let parent = storage(&cwd);
            fs::create_dir_all(&parent)?;
            ensure!(parent.canonicalize()? == parent, "VM 存储路径异常");
            let mut builder = tempfile::Builder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(fs::Permissions::from_mode(0o700));
            }
            let staged = builder
                .prefix(&migration.id)
                .rand_bytes(0)
                .tempdir_in(&parent)?;
            copy_files(&cwd, &hybrid, &staged.path().join("default"))?;
            project::mark_ready(staged.path())?;
            #[cfg(unix)]
            for dir in [&parent, parent.parent().unwrap(), &base] {
                File::open(dir)?.sync_all()?;
            }
            ensure!(
                offline(&hybrid, true)? == migration.original,
                "迁移期间原磁盘发生变化，请重试"
            );
            super::sync::verify_migration(&cwd, &hybrid)?;
            save(&cwd, &migration)?;
            clear_metadata_marker(&cwd)?;
            let _ = staged.keep();
            Ok(hybrid.join("rootfs.img"))
        }
        MigrationAction::Rollback => {
            let mut migration = read(&cwd)?.context("项目没有迁移记录")?;
            ensure!(migration.state == State::Native, "项目已回滚");
            ensure!(
                migration.original == original,
                "混合工作区磁盘或同步记录已被修改，已取消回滚"
            );
            let native = storage(&cwd).join(&migration.id).join("default");
            offline(&native, false)?;
            migration.state = State::Restored;
            save(&cwd, &migration)?;
            Ok(native.join("rootfs.img"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MigrationAction::*, *};

    // Configure a fresh data root without modifying the environment of other
    // tests. No supervisor, host checkout or real operator settings are used.
    #[test]
    fn cold_migration_and_rollback() -> Result<()> {
        const CHILD: &str = "NONOCLAW_COLD_MIGRATION_TEST";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir()?;
            let path = home.path().canonicalize()?;
            let result = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "vm::workspace_migration::tests::cold_migration_and_rollback",
                    "--exact",
                ])
                .env("HOME", &path)
                .env("NONOCLAW_HOME", path.join(".nonoclaw"))
                .env(CHILD, "1")
                .status()?;
            assert!(result.success());
            return Ok(());
        }
        let tmp = tempfile::tempdir()?;
        let cwd = tmp.path().canonicalize()?.join("project");
        fs::create_dir(&cwd)?;
        let source = backend::instance_dir(&cwd, "default");
        fs::create_dir_all(&source)?;
        let disk = source.join("rootfs.img");
        let sync = source.join("sync-v2.json");
        let manifest = br#"{"base":{},"pending":{},"conflicts":{},"executable":[]}"#;
        fs::write(&sync, manifest)?;
        fs::write(source.join("state.json"), br#"{"name":"default","backend":"Qemu","state":"Stopped","slot":1,"cpus":2,"mem_mb":2048,"disk_mb":0,"image":"base","created_at":1,"updated_at":2,"ssh_port":1,"cdp_port":2}"#)?;
        fs::write(source.join("known_hosts"), b"pinned host")?;
        fs::write(&disk, b"original")?;
        fs::create_dir(cwd.join(".git"))?;
        fs::write(
            cwd.join(".git/config"),
            "[remote \"origin\"]\nurl = git@github.com:org/test.git\n",
        )?;

        let pending = cwd.join("unsynced");
        fs::write(&pending, b"new")?;
        assert!(change_mode(&cwd, Migrate).is_err());
        assert!(!marker(&cwd).exists());
        assert_eq!(fs::read_dir(storage(&cwd))?.count(), 0);
        fs::remove_file(pending)?;

        assert_eq!(change_mode(&cwd, Migrate)?, disk);
        assert!(change_mode(&cwd, Migrate).is_err());
        assert!(can_rollback(&cwd));
        assert_eq!(project::project_mode(&cwd), ProjectMode::Native);
        assert!(project::allow_create(&cwd).is_err());
        project::validate_project_dir(&cwd)?;
        let native = backend::instance_dir(&cwd, "default");
        let copy = native.join("rootfs.img");
        assert_eq!(fs::read(&copy)?, b"original");
        assert_eq!(fs::read(native.join("known_hosts"))?, b"pinned host");
        assert!(!native.join("sync-v2.json").exists());
        fs::write(cwd.join(".git/config"), b"")?;
        #[cfg(unix)]
        assert_eq!(
            super::super::github::bound(&cwd).as_deref(),
            Some("org/test")
        );
        fs::write(&copy, b"native edits")?;
        assert_eq!(fs::read(&disk)?, b"original");

        fs::write(&sync, b"{}")?;
        assert!(change_mode(&cwd, Rollback).is_err());
        assert!(project::is_native(&cwd));
        fs::write(&sync, manifest)?;
        assert_eq!(change_mode(&cwd, Rollback)?, copy);
        assert!(change_mode(&cwd, Rollback).is_err());
        assert!(restored(&cwd));
        assert!(!can_rollback(&cwd));
        assert_eq!(project::project_mode(&cwd), ProjectMode::Hybrid);
        assert_eq!(backend::instance_dir(&cwd, "default"), source);
        resume_alignment(&cwd)?;
        assert!(!restored(&cwd));
        change_mode(&cwd, Migrate)?;
        assert_ne!(backend::instance_dir(&cwd, "default"), native);
        assert_eq!(fs::read(&copy)?, b"native edits");

        let current = backend::instance_dir(&cwd, "default");
        #[cfg(unix)]
        {
            let moved = tmp.path().join("moved");
            fs::rename(&cwd, &moved)?;
            fs::create_dir(&cwd)?;
            assert!(project::validate_project_dir(&cwd).is_err());
            assert!(project::is_native(&cwd));
            assert_ne!(backend::instance_dir(&cwd, "default"), current);
            assert!(!can_rollback(&cwd));
            fs::remove_dir(&cwd)?;
            fs::rename(moved, &cwd)?;
            project::validate_project_dir(&cwd)?;
        }
        fs::remove_file(current.join("rootfs.img"))?;
        assert!(project::validate_project_dir(&cwd).is_err());
        assert!(project::allow_create(&cwd).is_err());
        assert!(change_mode(&cwd, Rollback).is_err());
        fs::write(marker(&cwd), b"invalid")?;
        assert!(project::validate_project_dir(&cwd).is_err());
        assert!(project::is_native(&cwd));
        assert_ne!(backend::instance_dir(&cwd, "default"), source);
        Ok(())
    }
}
