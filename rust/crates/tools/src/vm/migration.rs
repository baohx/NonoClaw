//! Both supervisors boot a bare ext4 disk. A cold backup and a pending id in
//! state.json bracket the first boot. Only authenticated SSH commits a switch.
use super::backend::*;
use nonoclaw_core::{Error, Result};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

// Desktop, CLI and MCP can all own the same supervisor name.
pub(super) fn lock(cwd: &Path, name: &str) -> io::Result<fs::File> {
    if !instance_name_ok(name) {
        return Err(io::Error::other("invalid VM name"));
    }
    let locks = private_data_root(cwd).join("vm-locks");
    fs::create_dir_all(&locks)?;
    let f = fs::File::create(locks.join(name))?;
    #[cfg(unix)]
    rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|e| io::Error::other(format!("VM {name} lifecycle busy: {e}")))?;
    Ok(f)
}

fn backups(dir: &Path) -> PathBuf {
    dir.parent()
        .unwrap()
        .join(".backend-backups")
        .join(dir.file_name().unwrap())
}

fn copy_file(src: &Path, dest: &Path) -> io::Result<()> {
    if !src.symlink_metadata()?.is_file() {
        return Err(io::Error::other("expected regular VM file"));
    }
    let tmp = tempfile::NamedTempFile::new_in(dest.parent().unwrap())?;
    fs::copy(src, tmp.path())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest)?;
    #[cfg(unix)]
    fs::File::open(dest.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn snapshot(dir: &Path, old: &VmInstance) -> io::Result<String> {
    let root = backups(dir);
    fs::create_dir_all(&root)?;
    let tmp = tempfile::tempdir_in(&root)?;
    for name in ["rootfs.img", "known_hosts", "sync-v2.json"] {
        let src = dir.join(name);
        if name == "rootfs.img" || src.try_exists()? {
            copy_file(&src, &tmp.path().join(name))?;
        }
    }
    let state = fs::File::create(tmp.path().join("state.json"))?;
    serde_json::to_writer_pretty(&state, old)?;
    state.sync_all()?;
    let id = Uuid::new_v4().to_string();
    #[cfg(unix)]
    fs::File::open(tmp.path())?.sync_all()?;
    fs::rename(tmp.path(), root.join(&id))?;
    #[cfg(unix)]
    fs::File::open(root)?.sync_all()?;
    Ok(id)
}

fn restore(dir: &Path, inst: &VmInstance) -> io::Result<VmInstance> {
    let id = inst
        .pending_migration
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| io::Error::other("invalid VM backup id"))?;
    let src = backups(dir).join(id.to_string());
    let old: VmInstance = serde_json::from_reader(fs::File::open(src.join("state.json"))?)?;
    if old.name != inst.name
        || old.created_at != inst.created_at
        || old.state != VmState::Stopped
        || old.pending_migration.is_some()
    {
        return Err(io::Error::other("VM backup metadata mismatch"));
    }
    copy_file(&src.join("rootfs.img"), &dir.join("rootfs.img"))?;
    // The workspace manifest is never changed during a trial boot.
    let known = src.join("known_hosts");
    if known.try_exists()? {
        copy_file(&known, &dir.join("known_hosts"))?;
    } else if dir.join("known_hosts").try_exists()? {
        fs::remove_file(dir.join("known_hosts"))?;
    }
    Ok(old)
}

fn offline(cwd: &Path, inst: &VmInstance) -> Result<()> {
    if super::qemu::process_up(&instance_dir(cwd, &inst.name)) {
        return Err(Error::Other("cannot migrate a live QEMU guest".into()));
    }
    // A failed Docker probe is not evidence that the source disk is idle.
    #[cfg(target_os = "linux")]
    {
        let cid = super::firecracker::container_name(&inst.name);
        let list = std::process::Command::new("docker")
            .args(["ps", "--format", "{{.Names}}"])
            .output()?;
        if !list.status.success()
            || String::from_utf8_lossy(&list.stdout)
                .lines()
                .any(|s| s == cid)
        {
            return Err(Error::Other(format!(
                "cannot confirm Firecracker {cid} is stopped"
            )));
        }
    }
    Ok(())
}

pub(super) async fn rollback(cwd: &Path, inst: VmInstance) -> Result<VmInstance> {
    offline(cwd, &inst)?;
    let dir = instance_dir(cwd, &inst.name);
    let old = tokio::task::spawn_blocking(move || restore(&dir, &inst))
        .await
        .map_err(|e| Error::Other(e.to_string()))??;
    save_instance(cwd, &old)?;
    Ok(old)
}

pub(super) async fn prepare(
    cwd: &Path,
    mut inst: VmInstance,
    target: VmBackend,
) -> Result<VmInstance> {
    if inst.pending_migration.is_some() {
        inst = rollback(cwd, inst).await?;
    }
    if inst.backend == target {
        return Ok(inst);
    }
    offline(cwd, &inst)?;
    let dir = instance_dir(cwd, &inst.name);
    inst.started_project = None;
    let old = inst.clone();
    let id = tokio::task::spawn_blocking(move || snapshot(&dir, &old))
        .await
        .map_err(|e| Error::Other(e.to_string()))??;
    tracing::info!(%id,from=?inst.backend,to=?target,"VM cold backup ready");
    inst.pending_migration = Some(id);
    inst.backend = target;
    Ok(inst)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cold_copy_survives_trial_writes_and_restores_old_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("default");
        fs::create_dir(&dir).unwrap();
        let old:VmInstance=serde_json::from_str(r#"{"name":"default","backend":"Firecracker","state":"Stopped","slot":1,"cpus":2,"mem_mb":2048,"disk_mb":8192,"image":"base","created_at":1,"updated_at":2,"ssh_port":1,"cdp_port":2}"#).unwrap();
        let disk = dir.join("rootfs.img");
        fs::write(&disk, b"software and project").unwrap();
        let mut new = old.clone();
        new.backend = VmBackend::Qemu;
        new.pending_migration = Some(snapshot(&dir, &old).unwrap());
        fs::write(&disk, b"trial").unwrap();
        fs::write(dir.join("known_hosts"), b"trial").unwrap();
        let restored = restore(&dir, &new).unwrap();
        assert_eq!(restored.backend, VmBackend::Firecracker);
        assert!(restored.pending_migration.is_none());
        assert!(!dir.join("known_hosts").exists());
        assert_eq!(fs::read(&disk).unwrap(), b"software and project");
        new.created_at += 1;
        assert!(restore(&dir, &new).is_err());
        new.pending_migration = Some("../../outside".into());
        assert!(restore(&dir, &new).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_lock_excludes_other_clients() {
        let tmp = tempfile::tempdir().unwrap();
        let name = Uuid::new_v4().to_string();
        let first = lock(tmp.path(), &name).unwrap();
        assert!(lock(tmp.path(), &name).is_err());
        drop(first);
        assert!(lock(tmp.path(), &name).is_ok());
        fs::remove_file(private_data_root(tmp.path()).join("vm-locks").join(name)).unwrap();
    }
}
