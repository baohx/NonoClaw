//! Host half of isolated sync. Compare with the displaced file as well as
//! the preflight hash, so a save racing the commit doesn't vanish.
use super::workspace::is_sync_excluded;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const TEMP: &str = ".nonoclaw-sync-";

struct Directory {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    _handle: File,
}

impl Directory {
    fn open(path: &Path) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
            // Pin each parent across checks and publication, including when
            // an editor renames the directory or replaces it with a symlink.
            use rustix::fs::OFlags;
            let file = File::options()
                .read(true)
                .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW).bits() as i32)
                .open(path)?;
            Ok(Self {
                path: format!("/proc/self/fd/{}", file.as_raw_fd()).into(),
                _handle: file,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::Error::other("expected real project directory"));
            }
            Ok(Self {
                path: path.to_owned(),
            })
        }
    }
}

fn target(root: &Path, path: &str, create: bool) -> io::Result<(Directory, PathBuf)> {
    let valid = path.split('/').all(|name| {
        !matches!(name, "" | "." | "..")
            && !name.contains(['\\', '\0', ':'])
            && !name.starts_with(TEMP)
            && !is_sync_excluded(name.as_ref())
    });
    if !valid {
        return Err(io::Error::other("unsafe sync path"));
    }
    let mut dir = Directory::open(root)?;
    let mut parts = path.rsplitn(2, '/');
    let name = parts.next().unwrap();
    if let Some(parent) = parts.next() {
        for part in parent.split('/') {
            let next = dir.path.join(part);
            if create {
                match fs::create_dir(&next) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                    _ => {}
                }
            }
            dir = Directory::open(&next)?;
        }
    }
    let file = dir.path.join(name);
    Ok((dir, file))
}

fn open_regular(path: &Path) -> io::Result<File> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("expected regular project file"));
    }
    let mut opts = File::options();
    opts.read(true);
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("project file changed type"));
    }
    Ok(file)
}

fn verify_read(path: &Path, before: &fs::Metadata) -> io::Result<()> {
    let after = path.symlink_metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (
            before.dev(),
            before.ino(),
            before.ctime(),
            before.ctime_nsec(),
        ) != (after.dev(), after.ino(), after.ctime(), after.ctime_nsec())
        {
            return Err(io::Error::other("host file replaced during read"));
        }
    }
    if !after.is_file() || before.len() != after.len() || before.modified()? != after.modified()? {
        return Err(io::Error::other("host file changed during read"));
    }
    Ok(())
}

fn hash(path: &Path) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut file = open_regular(path)?;
    let before = file.metadata()?;
    io::copy(&mut file, &mut digest)?;
    verify_read(path, &before)?;
    Ok(format!("{:x}", digest.finalize()))
}

#[derive(Default)]
pub(super) struct Scan {
    pub files: BTreeMap<String, String>,
    pub blocked: Vec<String>,
    pub executable: BTreeSet<String>,
}

pub(super) fn scan(root: &Path) -> io::Result<Scan> {
    fn walk(dir: Directory, prefix: &str, result: &mut Scan) -> io::Result<()> {
        for entry in fs::read_dir(&dir.path)? {
            let entry = entry?;
            if is_sync_excluded(&entry.file_name()) {
                continue;
            }
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("non-UTF8 project filename"))?;
            if name.starts_with(TEMP) {
                continue;
            }
            let path = format!("{prefix}{name}");
            let kind = entry.file_type()?;
            if name.contains(['\\', ':']) {
                result.blocked.push(path);
            } else if kind.is_dir() {
                walk(Directory::open(&entry.path())?, &format!("{path}/"), result)?;
            } else if kind.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if entry.metadata()?.permissions().mode() & 0o100 != 0 {
                        result.executable.insert(path.clone());
                    }
                }
                result.files.insert(path, hash(&entry.path())?);
            } else {
                result.blocked.push(path);
            }
        }
        Ok(())
    }
    let mut result = Scan::default();
    walk(Directory::open(root)?, "", &mut result)?;
    Ok(result)
}

pub(super) fn executable(root: &Path, path: &str) -> io::Result<bool> {
    let (_parent, file) = target(root, path, false)?;
    let meta = open_regular(&file)?.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(meta.permissions().mode() & 0o100 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        Ok(false)
    }
}

pub(super) fn get(root: &Path, path: &str, expected: &str) -> io::Result<(Vec<u8>, u32)> {
    let (bytes, mode) = read_bounded(root, path, u64::MAX)?;
    if format!("{:x}", Sha256::digest(&bytes)) != expected {
        return Err(io::Error::other(format!(
            "host changed during sync: {path}"
        )));
    }
    Ok((bytes, mode))
}

pub(super) fn read_bounded(root: &Path, path: &str, limit: u64) -> io::Result<(Vec<u8>, u32)> {
    let (_parent, file) = target(root, path, false)?;
    let mut source = open_regular(&file)?;
    let mut bytes = Vec::new();
    let before = source.metadata()?;
    if before.len() > limit {
        return Err(io::Error::other("文件超出导入大小限制"));
    }
    Read::by_ref(&mut source)
        .take(limit)
        .read_to_end(&mut bytes)?;
    verify_read(&file, &before)?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        before.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = 0o644;
    Ok((bytes, mode))
}

#[cfg(target_os = "linux")]
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    Ok(renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE)?)
}

pub(super) fn apply(
    root: &Path,
    path: &str,
    expected: Option<&str>,
    data: Option<&[u8]>,
    mode: u32,
) -> io::Result<()> {
    let (dir, file) = target(root, path, expected.is_none() && data.is_some())?;
    let stage = dir.path.join(format!("{TEMP}{}", uuid::Uuid::new_v4()));
    if let Some(bytes) = data {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode & 0o777);
        }
        let mut output = opts.open(&stage)?;
        if let Err(e) = output.write_all(bytes).and_then(|_| output.sync_all()) {
            let _ = fs::remove_file(&stage);
            return Err(e);
        }
    }
    let result = commit(&file, &stage, expected, data);
    if data.is_some() {
        let _ = fs::remove_file(&stage);
    }
    result.map_err(|e| io::Error::other(format!("sync {path}: {e}")))
}

fn commit(
    file: &Path,
    stage: &Path,
    expected: Option<&str>,
    data: Option<&[u8]>,
) -> io::Result<()> {
    let Some(expected) = expected else {
        if data.is_some() {
            return fs::hard_link(stage, file);
        }
        return match file.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err(io::Error::other("unexpected host file")),
        };
    };
    if hash(file)? != expected {
        return Err(io::Error::other("host changed during sync"));
    }
    let displaced = file.with_file_name(format!("{TEMP}{}", uuid::Uuid::new_v4()));
    #[cfg(target_os = "linux")]
    if data.is_some() {
        fs::hard_link(stage, &displaced)?;
        if let Err(e) = exchange(file, &displaced) {
            let _ = fs::remove_file(&displaced);
            return Err(e);
        }
        if !matches!(hash(&displaced),Ok(h) if h == expected) {
            // Never discard the second editor's version if publication itself raced.
            if hash(file).ok() == data.map(|bytes| format!("{:x}", Sha256::digest(bytes))) {
                exchange(file, &displaced)?;
            }
            return Err(io::Error::other(format!(
                "concurrent save, recovery file {:?}",
                displaced.file_name().unwrap()
            )));
        }
        return fs::remove_file(displaced);
    }
    fs::rename(file, &displaced)?;
    let publish = if !matches!(hash(&displaced),Ok(h) if h == expected) {
        Err(io::Error::other("host changed during sync"))
    } else if data.is_some() {
        fs::hard_link(stage, file)
    } else {
        Ok(())
    };
    if publish.is_err() && fs::hard_link(&displaced, file).is_err() {
        return Err(io::Error::other(format!(
            "concurrent save, recovery file {:?}",
            displaced.file_name().unwrap()
        )));
    }
    fs::remove_file(displaced)?;
    publish
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn conditional_save_delete_and_create_preserve_racing_host_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join("sub/a");
        apply(root, "sub/a", None, Some(b"base"), 0o644).unwrap();
        let base = scan(root).unwrap().files["sub/a"].clone();
        fs::write(&file, b"host").unwrap();
        assert!(get(root, "sub/a", &base).is_err());
        for expected in [None, Some(base.as_str())] {
            assert!(apply(root, "sub/a", expected, Some(b"guest"), 0o644).is_err());
        }
        assert!(apply(root, "sub/a", Some(&base), None, 0).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"host");
        apply(
            root,
            "sub/a",
            Some(&hash(&file).unwrap()),
            Some(b"guest"),
            0o644,
        )
        .unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"guest");
        apply(root, "sub/a", Some(&hash(&file).unwrap()), None, 0).unwrap();
        assert!(!file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_unsafe_paths_never_publish() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        let Scan { files, blocked, .. } = scan(root).unwrap();
        assert!(files.is_empty());
        assert_eq!(blocked, vec!["link"]);
        for path in [
            "link/file",
            "../file",
            "/absolute",
            "a/../file",
            ".nonoclaw/file",
            "a//b",
        ] {
            assert!(apply(root, path, None, Some(b"guest"), 0o644).is_err());
        }
        assert!(!outside.path().join("file").exists());
    }
}

// The import UI accepts one fixed export location, never a client-supplied host path.
pub(super) fn import_bundle(root: &Path) -> io::Result<File> {
    let dir = Directory::open(&root.join(".nonoclaw"))?;
    open_regular(&dir.path.join("import.bundle"))
}

// Only compare with an existing Git blob. Never send private workspace bytes.
pub(super) fn matches_document(root: &Path, relative: &str, blob: &[u8]) -> io::Result<bool> {
    let (_dir, path) = target(&root.join(".nonoclaw"), relative, false)?;
    let mut file = open_regular(&path)?;
    let before = file.metadata()?;
    if before.len() != blob.len() as u64 {
        return Ok(false);
    }
    let mut bytes = vec![0; blob.len()];
    file.read_exact(&mut bytes)?;
    verify_read(&path, &before)?;
    Ok(bytes == blob)
}
