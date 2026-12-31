//! Explicit, read-only host export. No Git process, hooks or filters run on the host.
use super::{align, github, sync_host};
use anyhow::{ensure, Context, Result};
use git2::{DiffFormat, DiffOptions, IndexTime, Oid, Repository, StatusOptions};
use serde_json::{json, Value};
use std::{
    io::{Seek, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const LIMIT: usize = 128 * 1024 * 1024;

pub(super) async fn export(cwd: &Path, source: &str, base: &str) -> Result<(NamedTempFile, Value)> {
    ensure!(
        matches!(source, "changes" | "commits"),
        "未知宿主机导入类型"
    );
    let cwd = cwd.to_owned();
    let commits = (source == "commits").then(|| base.to_owned());
    tokio::task::spawn_blocking(move || snapshot(&cwd, commits.as_deref())).await?
}

fn snapshot(cwd: &Path, commits: Option<&str>) -> Result<(NamedTempFile, Value)> {
    let host = align::host(cwd)?.context("项目目录没有对应的宿主机 Git 仓库")?;
    let literal = github::config(&cwd.join(".git/config"), "[remote \"origin\"]", "url")
        .context("宿主机未配置 origin")?;
    ensure!(
        host.origin.as_ref() == Some(&literal),
        "宿主机 origin 已变化，请重试"
    );
    let origin = github::repo(&literal).context("请为宿主机配置唯一的 GitHub origin")?;
    let mut file = NamedTempFile::new()?;
    if let Some(base) = commits {
        let repo = Repository::open_bare(cwd.join(".git"))?;
        let previous = Oid::from_str(base).context("VM 提交无效")?;
        let head = Oid::from_str(&host.head)?;
        ensure!(
            base == previous.to_string() && repo.find_commit(previous).is_ok(),
            "宿主机缺少 VM 当前提交，请先获取 VM 分支并核对历史"
        );
        if head != previous && !repo.graph_descendant_of(previous, head)? {
            ensure!(
                repo.graph_descendant_of(head, previous)?,
                "VM 与宿主机分支已分叉，请先合并分支"
            );
            let mut pack = align::history_pack(cwd, &host, base, LIMIT, true)?;
            write!(
                file,
                "# v2 git bundle\n-{base} base\n{} HEAD\n\n",
                host.head
            )?;
            std::io::copy(&mut pack, &mut file)?;
        }
    } else {
        changes(cwd, Oid::from_str(&host.head)?, &mut file)?;
    }
    ensure!(
        align::host(cwd)?.as_ref() == Some(&host),
        "宿主机版本已变化，请重新预览"
    );
    let size = file.stream_position()?;
    ensure!(size <= LIMIT as u64, "宿主机导入包超过 128 MiB");
    file.rewind()?;
    Ok((
        file,
        json!({"head":host.head, "branch":host.branch,"origin":origin,"size":size}),
    ))
}

fn changes(cwd: &Path, head: Oid, file: &mut NamedTempFile) -> Result<()> {
    let repo = Repository::open(cwd)?;
    ensure!(
        repo.workdir().context("需要宿主机工作树")?.canonicalize()? == cwd.canonicalize()?
            && !cwd.join(".git/index").is_symlink(),
        "宿主机工作树异常"
    );
    ensure!(!repo.index()?.has_conflicts(), "请先解决宿主机 Git 冲突");
    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .include_unreadable(true)
        .renames_head_to_index(false)
        .renames_index_to_workdir(false)
        .update_index(false);
    let statuses = repo.statuses(Some(&mut opts))?;
    ensure!(statuses.len() <= 4096, "单次最多导入 4096 个文件");

    // Keep both the synthetic index and new blobs outside the source repository.
    let dir = tempfile::tempdir()?;
    let scratch = Repository::init_opts(
        dir.path(),
        git2::RepositoryInitOptions::new()
            .bare(true)
            .external_template(false),
    )?;
    let odb = scratch.odb()?;
    odb.add_disk_alternate(
        cwd.join(".git/objects")
            .to_str()
            .context("仓库路径不是 UTF-8")?,
    )?;
    let tree = scratch.find_commit(head)?.tree()?;
    let mut index = scratch.index()?;
    index.read_tree(&tree)?;
    let mut remaining = LIMIT as u64;
    for entry in statuses.iter() {
        let path = entry.path().context("宿主机含非 UTF-8 路径")?;
        ensure!(
            !path.chars().any(char::is_control)
                && path.split('/').all(|p| !matches!(p, "" | "." | "..")
                    && !p.contains(['\\', ':'])
                    && !super::workspace::is_sync_excluded(p.as_ref()))
                && !crate::sensitive::sensitive_name(Path::new(path))
                && !crate::sensitive::is_sensitive_path(&cwd.join(path)),
            "宿主机变更包含敏感或不支持的路径 {path}"
        );
        let key = Path::new(path);
        if let Some(old) = index.get_path(key, 0) {
            ensure!(
                matches!(old.mode, 0o100644 | 0o100755),
                "无法导入链接或子模块 {path}"
            );
            remaining = remaining
                .checked_sub(odb.read_header(old.id)?.0 as u64)
                .context("原始文件超出导入大小限制")?;
            index.remove_path(key)?;
        }
        let status = entry.status();
        if status.contains(git2::Status::WT_DELETED)
            || (status.contains(git2::Status::INDEX_DELETED)
                && !status.contains(git2::Status::WT_NEW))
        {
            ensure!(
                !cwd.join(path).try_exists()? && !cwd.join(path).is_symlink(),
                "宿主机删除路径已重新出现 {path}"
            );
            continue;
        }
        let (bytes, mode) = sync_host::read_bounded(cwd, path, remaining)
            .with_context(|| format!("无法安全读取宿主机文件 {path}"))?;
        remaining -= bytes.len() as u64;
        index.add(&git2::IndexEntry {
            ctime: IndexTime::new(0, 0),
            mtime: IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode: if mode & 0o100 != 0 {
                0o100755
            } else {
                0o100644
            },
            uid: 0,
            gid: 0,
            file_size: bytes.len() as u32,
            id: scratch.blob(&bytes)?,
            flags: 0,
            flags_extended: 0,
            path: path.as_bytes().to_vec(),
        })?;
    }
    let mut options = DiffOptions::new();
    options.show_binary(true).id_abbrev(40);
    let diff = scratch.diff_tree_to_index(Some(&tree), Some(&index), Some(&mut options))?;
    let mut bytes = Vec::new();
    diff.print(DiffFormat::Patch, |_, _, line| {
        if bytes.len() + line.content().len() + 1 > LIMIT {
            return false;
        }
        if matches!(line.origin(), '+' | '-' | ' ') {
            bytes.push(line.origin() as u8);
        }
        bytes.extend_from_slice(line.content());
        true
    })
    .context("生成补丁失败或补丁超过 128 MiB")?;
    file.write_all(&bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    fn project() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let repo = Repository::init_opts(
            root,
            git2::RepositoryInitOptions::new()
                .initial_head("main")
                .external_template(false),
        )?;
        repo.remote("origin", "https://github.com/Org/Repo.git")?;
        let signature = git2::Signature::now("Test", "guest@example.invalid")?;
        let mut index = repo.index()?;
        for path in ["edit", "remove"] {
            fs::write(root.join(path), b"original\n")?;
            index.add_path(Path::new(path))?;
        }
        index.write()?;
        let tree = repo.find_tree(index.write_tree()?)?;
        repo.commit(Some("HEAD"), &signature, &signature, "initial", &tree, &[])?;
        Ok(dir)
    }

    #[test]
    fn roundtrip_bundle_and_binary_patch() -> Result<()> {
        let host = project()?;
        let cwd = host.path();
        fs::write(cwd.join("edit"), b"no newline")?;
        fs::remove_file(cwd.join("remove"))?;
        fs::write(cwd.join("binary file"), b"\x00abc")?;
        fs::write(cwd.join(".git/info/exclude"), "ignored\n")?;
        fs::write(cwd.join("ignored"), "skip")?;
        let repo = Repository::open(cwd)?;
        let parent = repo.head()?.peel_to_commit()?;
        let base = parent.id().to_string();
        assert_eq!(snapshot(cwd, Some(&base))?.1["size"], 0);
        assert!(snapshot(cwd, Some("1234")).is_err());
        let guest = tempfile::tempdir()?;
        assert!(Command::new("git")
            .args(["clone", "-q", "--no-local"])
            .arg(cwd)
            .arg(guest.path())
            .status()?
            .success());
        let signature = git2::Signature::now("Test", "test@example.invalid")?;
        let mut tree = repo.treebuilder(Some(&parent.tree()?))?;
        tree.insert("committed", repo.blob(b"new")?, 0o100644)?;
        let next = repo.find_tree(tree.write()?)?;
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            "new commit",
            &next,
            &[&parent],
        )?;
        fs::write(cwd.join("committed"), b"new")?;
        let mut staging = repo.index()?;
        staging.read_tree(&next)?;
        staging.write()?;
        let original_index = fs::read(cwd.join(".git/index"))?;
        let (bundle, meta) = snapshot(cwd, Some(&base))?;
        assert_eq!(meta["origin"], "org/repo");
        let (patch, _) = snapshot(cwd, None)?;
        assert_eq!(fs::read(cwd.join(".git/index"))?, original_index);
        assert!(Command::new("git")
            .current_dir(guest.path())
            .args(["fetch", "-q"])
            .arg(bundle.path())
            .arg("HEAD")
            .status()?
            .success());
        assert!(Command::new("git")
            .current_dir(guest.path())
            .args(["merge", "--ff-only", "-q", "FETCH_HEAD"])
            .status()?
            .success());
        assert_eq!(fs::read(guest.path().join("committed"))?, b"new");
        assert!(Command::new("git")
            .current_dir(guest.path())
            .args(["apply", "--index"])
            .arg(patch.path())
            .status()?
            .success());
        assert_eq!(fs::read(guest.path().join("edit"))?, b"no newline");
        assert_eq!(fs::read(guest.path().join("binary file"))?, b"\x00abc");
        assert!(!guest.path().join("remove").exists() && !guest.path().join("ignored").exists());
        Ok(())
    }

    #[test]
    fn refuses_private_files_and_links() -> Result<()> {
        let dir = project()?;
        let cwd = dir.path();
        fs::write(cwd.join(".env.local"), "private")?;
        assert!(snapshot(cwd, None).is_err());
        #[cfg(unix)]
        {
            fs::remove_file(cwd.join(".env.local"))?;
            std::os::unix::fs::symlink("edit", cwd.join("link"))?;
            assert!(snapshot(cwd, None).is_err());
        }
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires a host GitHub checkout and local Git"]
async fn check_host_export() -> Result<()> {
    let root =
        std::env::var_os("NONOCLAW_EXPORT_TEST_ROOT").context("set NONOCLAW_EXPORT_TEST_ROOT")?;
    let cwd = Path::new(&root);
    let base = Repository::open(cwd)?
        .head()?
        .peel_to_commit()?
        .parent_id(0)?
        .to_string();
    let (bundle, head) = export(cwd, "commits", &base).await?;
    let (patch, changes) = export(cwd, "changes", "").await?;
    ensure!(head["head"] == changes["head"], "host moved");
    let guest = tempfile::tempdir()?;
    let git = || {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(guest.path()).args([
            "-c",
            "advice.detachedHead=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]);
        cmd
    };
    ensure!(
        git()
            .args(["clone", "-q", "--no-hardlinks"])
            .arg(cwd)
            .arg(".")
            .status()?
            .success(),
        "clone failed"
    );
    ensure!(
        git()
            .args(["bundle", "verify"])
            .arg(bundle.path())
            .status()?
            .success(),
        "invalid bundle"
    );
    if changes["size"] != 0 {
        ensure!(
            git()
                .args(["apply", "--index", "--check"])
                .arg(patch.path())
                .status()?
                .success(),
            "patch rejected"
        );
    }
    println!(
        "HEAD {} bundle {} bytes, patch {} bytes",
        head["head"], head["size"], changes["size"]
    );
    Ok(())
}
