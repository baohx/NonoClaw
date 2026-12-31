//! Stable, collision-resistant identity for project-scoped private data.
//!
//! Project paths are used as keys for sessions, uploads, indexes, and VM
//! state.  A display slug is not a safe identity because replacing path
//! separators is non-injective (`/a/b` and `/a-b` collide).  Keep the key
//! opaque and derive it from the canonical absolute path instead.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Return a stable project identifier for private per-project storage.
///
/// Existing projects are canonicalized when possible.  For a not-yet-created
/// path, an absolute fallback is used so relative spellings do not create a
/// second identity.  The `v2-` prefix leaves room for a future migration if
/// the identity scheme ever changes.
pub fn project_id(cwd: &Path) -> String {
    let path = cwd
        .canonicalize()
        .or_else(|_| absolute_fallback(cwd))
        .unwrap_or_else(|_| cwd.to_path_buf());
    // Hash the native path bytes directly where available. `to_string_lossy`
    // would map distinct non-UTF-8 Unix paths to the same replacement text.
    #[cfg(unix)]
    let identity_bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(windows)]
    let identity_bytes: Vec<u8> = path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    #[cfg(not(any(unix, windows)))]
    let identity_bytes = path.to_string_lossy().replace('\\', "/").into_bytes();
    let digest = Sha256::digest(identity_bytes.as_slice());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("v2-{hex}")
}

/// Return the pre-v2 directory name used by older releases.
///
/// This is retained only for the one-time migration path. New storage must
/// always use project_id.
pub fn legacy_project_id(cwd: &Path) -> String {
    let path = cwd
        .canonicalize()
        .or_else(|_| absolute_fallback(cwd))
        .unwrap_or_else(|_| cwd.to_path_buf());
    path.to_string_lossy()
        .trim_start_matches(['/', '\\'])
        .replace(['/', '\\', ':'], "-")
}

/// Resolve a project storage directory and migrate an old slug directory when
/// possible. The rename is atomic because both directories share one parent.
/// If the process cannot migrate, the legacy directory remains usable so an
/// upgrade never hides existing data.
pub fn project_storage_dir(root: &Path, cwd: &Path) -> PathBuf {
    let projects = root.join("projects");
    let current = projects.join(project_id(cwd));
    let legacy = projects.join(legacy_project_id(cwd));
    if current == legacy || current.exists() || !legacy.exists() {
        return current;
    }

    if std::fs::create_dir_all(&projects).is_ok() && std::fs::rename(&legacy, &current).is_ok() {
        return current;
    }
    if current.exists() {
        return current;
    }
    legacy
}

fn absolute_fallback(path: &Path) -> std::io::Result<std::path::PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_paths_have_distinct_ids() {
        assert_ne!(project_id(Path::new("/a/b")), project_id(Path::new("/a-b")));
    }

    #[test]
    fn relative_and_absolute_spellings_share_an_existing_project_id() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(project_id(&cwd), project_id(Path::new(".")));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_do_not_collapse_to_the_same_identity() {
        use std::os::unix::ffi::OsStrExt;

        let first = Path::new(std::ffi::OsStr::from_bytes(b"/project/\xff"));
        let second = Path::new(std::ffi::OsStr::from_bytes(b"/project/\xfe"));
        assert_ne!(project_id(first), project_id(second));
    }

    #[test]
    fn legacy_storage_is_migrated_to_the_v2_directory() {
        let root =
            std::env::temp_dir().join(format!("nonoclaw-project-id-{}", uuid::Uuid::new_v4()));
        let projects = root.join("projects");
        let cwd = Path::new("/home/user/project");
        let legacy = projects.join(legacy_project_id(cwd));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("marker"), b"old data").unwrap();

        let resolved = project_storage_dir(&root, cwd);
        assert_eq!(resolved, projects.join(project_id(cwd)));
        assert_eq!(std::fs::read(resolved.join("marker")).unwrap(), b"old data");
        assert!(!legacy.exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
