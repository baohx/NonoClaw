use super::{
    backend::{self, VmInstance},
    github, migration, ssh, sync, sync_host, workspace,
};
use anyhow::{ensure, Context, Result};
use git2::{Oid, Repository};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Seek, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Host {
    pub(super) branch: String,
    pub(super) head: String,
    pub(super) origin: Option<String>,
}

#[derive(Deserialize)]
struct Guest {
    branch: String,
    head: String,
    present: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Status {
    branch: String,
    head: String,
    pub ok: bool,
    pub message: String,
}

// Local alignment never contacts the remote. Keep provider identity separate
// from github::repo, which also authorizes the GitHub credential bridge.
fn alignment_repo(url: &str) -> Option<String> {
    let provider = super::git_remote::validate(url).ok()?;
    let host_path = if let Some(rest) = url.strip_prefix("https://") {
        rest.to_owned()
    } else if let Some(rest) = url.strip_prefix("ssh://git@") {
        rest.to_owned()
    } else {
        url.strip_prefix("git@")?.replace(':', "/")
    };
    let host_path = host_path.strip_suffix(".git").unwrap_or(&host_path);
    let (actual_host, path) = host_path.split_once('/')?;
    let actual_host = actual_host.to_ascii_lowercase();
    let host = match provider {
        super::git_remote::Provider::Github => "github.com".to_owned(),
        super::git_remote::Provider::Cursor => "origin.cursor.com".to_owned(),
        super::git_remote::Provider::Gitlab | super::git_remote::Provider::Generic => actual_host,
    };
    Some(format!("{host}/{path}"))
}

pub(super) fn host_origin(repo: &Repository, cwd: &Path) -> Result<Option<String>> {
    let config = repo.config()?.open_level(git2::ConfigLevel::Local)?;
    let mut urls = config.entries(Some(r"^remote\.origin\.(url|pushurl)$"))?;
    let mut origin = None;
    let mut push = None;
    while let Some(entry) = urls.next() {
        let entry = entry?;
        let slot = if entry.name() == Some("remote.origin.url") {
            &mut origin
        } else {
            &mut push
        };
        let value = entry.value().context("宿主机 origin 无效")?;
        ensure!(
            entry.include_depth() == 0 && slot.is_none() && alignment_repo(value).is_some(),
            "请为宿主机 origin 配置唯一、不含凭据的 GitHub、GitLab、Cursor Origin 或其他 HTTPS/SSH Git 地址"
        );
        *slot = Some(value.to_owned());
    }
    ensure!(
        origin == github::config(&cwd.join(".git/config"), "[remote \"origin\"]", "url")
            && push
                .as_deref()
                .is_none_or(|url| alignment_repo(url) == origin.as_deref().and_then(alignment_repo)),
        "请核对宿主机 origin 的获取与推送地址"
    );
    Ok(origin)
}

pub(super) fn host(cwd: &Path) -> Result<Option<Host>> {
    let dir = cwd.join(".git");
    if !dir.try_exists()? && !dir.is_symlink() {
        return Ok(None);
    }
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "仅支持宿主机独立 Git 仓库"
    );
    for name in [
        "config",
        "HEAD",
        "objects",
        "objects/info",
        "refs",
        "packed-refs",
        "refs/heads",
    ] {
        ensure!(!dir.join(name).is_symlink(), "宿主机 Git 元数据含符号链接");
    }
    for name in [
        "commondir",
        "objects/info/alternates",
        "info/grafts",
        "refs/replace",
        "index.lock",
        "HEAD.lock",
        "packed-refs.lock",
        "config.lock",
    ] {
        ensure!(
            !dir.join(name).try_exists()?,
            "宿主机 Git 正忙或使用特殊对象库"
        );
    }
    let repo = Repository::open_bare(&dir).context("无法读取宿主机 Git 仓库")?;
    ensure!(
        !repo.is_shallow() && repo.state() == git2::RepositoryState::Clean,
        "请先完成宿主机 Git 操作或补全浅克隆"
    );
    let reference = repo.head().context("宿主机分支尚无有效提交")?;
    let branch = reference
        .name()
        .and_then(|s| s.strip_prefix("refs/heads/"))
        .context("请先在宿主机检出本地分支")?;
    ensure!(
        !branch.starts_with("nonoclaw-backup/"),
        "不能将备份分支作为对齐目标"
    );
    let head = reference.target().context("宿主机分支无提交")?.to_string();
    let origin = host_origin(&repo, cwd)?;
    #[cfg(unix)]
    let origin = origin.or_else(|| github::published_without_origin(cwd));
    Ok(Some(Host {
        branch: branch.into(),
        head,
        origin,
    }))
}

fn pack(cwd: &Path, target: &Host, base: &str) -> Result<File> {
    history_pack(cwd, target, base, 512 * 1024 * 1024, false)
}

pub(super) fn history_pack(
    cwd: &Path,
    target: &Host,
    base: &str,
    limit: usize,
    incremental: bool,
) -> Result<File> {
    ensure!(
        host(cwd)?.as_ref() == Some(target),
        "宿主机版本已变化，请重试"
    );
    let repo = Repository::open_bare(cwd.join(".git"))?;
    let tip = Oid::from_str(&target.head)?;
    let mut walk = repo.revwalk()?;
    walk.push(tip)?;
    let mut known = HashSet::new();
    if let Ok(id) = Oid::from_str(base) {
        if repo.graph_descendant_of(tip, id).unwrap_or(false) {
            walk.hide(id)?;
            if incremental {
                let base_tree = repo.find_commit(id)?.tree()?;
                known.insert(base_tree.id());
                base_tree.walk(git2::TreeWalkMode::PreOrder, |_, entry| {
                    known.insert(entry.id());
                    git2::TreeWalkResult::Ok
                })?;
            }
        }
    }
    let mut builder = repo.packbuilder()?;
    let mut seen = HashSet::new();
    for commit in walk {
        let commit = repo.find_commit(commit?)?;
        builder.insert_object(commit.id(), None)?;
        let mut trees = vec![(commit.tree_id(), false)];
        while let Some((id, config)) = trees.pop() {
            if !seen.insert((id, config)) {
                continue;
            }
            if !known.contains(&id) {
                builder.insert_object(id, None)?;
            }
            for entry in &repo.find_tree(id)? {
                let name = entry.name().context("Git 历史含非 UTF-8 路径")?;
                ensure!(
                    !crate::sensitive::sensitive_name(Path::new(name))
                        && !(config && name.eq_ignore_ascii_case("gcloud")),
                    "Git 历史包含敏感路径，已停止导出"
                );
                if incremental {
                    ensure!(
                        !name.contains(['\\', ':'])
                            && !name.chars().any(char::is_control)
                            && !name.eq_ignore_ascii_case(".git")
                            && matches!(entry.filemode(), 0o040000 | 0o100644 | 0o100755),
                        "宿主机历史包含不安全路径、链接或子模块，无法导入"
                    );
                }
                match entry.kind() {
                    Some(git2::ObjectType::Tree) => {
                        trees.push((entry.id(), name.eq_ignore_ascii_case(".config")))
                    }
                    Some(git2::ObjectType::Blob) => {
                        if !known.contains(&entry.id()) {
                            builder.insert_object(entry.id(), Some(name))?
                        }
                    }
                    Some(git2::ObjectType::Commit) => (), // gitlink
                    _ => anyhow::bail!("无法导出此 Git 对象"),
                }
            }
        }
    }
    let mut file = tempfile::tempfile()?;
    let mut len = 0;
    let mut written = true;
    let result = builder.foreach(|chunk| {
        len += chunk.len();
        written = len <= limit && file.write_all(chunk).is_ok();
        written
    });
    ensure!(
        written,
        "Git 历史包超过 {} MiB 或临时磁盘不足",
        limit / 1024 / 1024
    );
    result?;
    file.rewind()?;
    Ok(file)
}

async fn invoke(
    cwd: &Path,
    inst: &VmInstance,
    script: &str,
    payload: Value,
    pack: Option<File>,
) -> Result<Value> {
    let root = workspace::workspace_root(cwd);
    let script = script.replace('\'', "'\\''");
    let mut child = Command::new("ssh")
        .args(["-F", "/dev/null", "-o", "ForwardAgent=no"])
        .args(ssh::network_args(
            cwd,
            inst,
            &format!(
                "cd '{root}' && test \"$(pwd -P)\" = '{root}' && exec python3 -I -c '{script}'"
            ),
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let line = format!("{payload}\n");
    ensure!(line.len() < 8192, "Git 请求过长");
    input.write_all(line.as_bytes()).await?;
    if let Some(pack) = pack {
        tokio::io::copy(&mut tokio::fs::File::from_std(pack), &mut input).await?;
    }
    drop(input);
    let mut data = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(65537)
        .read_to_end(&mut data)
        .await?;
    ensure!(
        data.len() <= 65536 && child.wait().await?.success(),
        "VM 对齐连接中断"
    );
    let result: Value = serde_json::from_slice(&data).context("VM 对齐响应异常")?;
    ensure!(
        result["ok"] != false,
        "{}",
        result["message"].as_str().unwrap_or("VM 对齐失败")
    );
    Ok(result)
}

// .nonoclaw is deliberately outside sync. A metadata-only import otherwise
// looks like a mass deletion of committed project documentation.
fn clean_documents(cwd: &Path, head: &str) -> Result<Vec<String>> {
    let repo = Repository::open_bare(cwd.join(".git"))?;
    let tree = repo.find_commit(Oid::from_str(head)?)?.tree()?;
    if tree.get_name(".nonoclaw").is_none()
        || !cwd
            .join(".git/index")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return Ok(vec![]);
    }
    let allowed = regex::Regex::new(
        r"\A(?:NONOCLAW\.md|artifacts/[A-Za-z0-9][A-Za-z0-9_-]*/(?:intent|plan|spec)\.md)\z",
    )?;
    let mut docs = vec![];
    let mut size = 0;
    let odb = repo.odb()?;
    for entry in repo.index()?.iter() {
        let Ok(path) = std::str::from_utf8(&entry.path) else {
            continue;
        };
        let Some(relative) = path.strip_prefix(".nonoclaw/") else {
            continue;
        };
        if entry.mode != 0o100644 || entry.flags & 0x3000 != 0 || !allowed.is_match(relative) {
            continue;
        }
        let Ok(committed) = tree.get_path(Path::new(path)) else {
            continue;
        };
        if committed.id() != entry.id || committed.filemode() != 0o100644 {
            continue;
        }
        size += odb.read_header(entry.id)?.0;
        if size > 16 * 1024 * 1024 || docs.len() >= 512 {
            return Ok(vec![]);
        }
        let blob = repo.find_blob(entry.id)?;
        if sync_host::matches_document(cwd, relative, blob.content()).unwrap_or(false) {
            docs.push(relative.to_owned());
        }
    }
    Ok(docs)
}

async fn git(cwd: &Path, inst: &VmInstance, target: &Host, manual: bool) -> Result<String> {
    const SCRIPT: &str = include_str!("align_git.py");
    let mut request = json!(target);
    request["probe"] = json!(true);
    let guest: Guest =
        serde_json::from_value(invoke(cwd, inst, SCRIPT, request.clone(), None).await?)?;
    let file = if guest.present {
        None
    } else {
        let dir = cwd.to_owned();
        let snapshot = target.clone();
        let base = guest.head.clone();
        Some(tokio::task::spawn_blocking(move || pack(&dir, &snapshot, &base)).await??)
    };
    request["probe"] = json!(false);
    request["expected_branch"] = json!(guest.branch);
    request["expected_head"] = json!(guest.head);
    if guest.branch.is_empty()
        || (manual && guest.head == target.head && guest.branch == target.branch)
    {
        let dir = cwd.to_owned();
        let head = target.head.clone();
        let docs = tokio::task::spawn_blocking(move || clean_documents(&dir, &head)).await??;
        if !docs.is_empty() && serde_json::to_vec(&docs)?.len() + request.to_string().len() < 8100 {
            request["documents"] = json!(docs);
        }
    }
    request["bytes"] = json!(file
        .as_ref()
        .map(File::metadata)
        .transpose()?
        .map_or(0, |m| m.len()));
    ensure!(
        host(cwd)?.as_ref() == Some(target),
        "宿主机版本已变化，请重试"
    );
    let result = invoke(cwd, inst, SCRIPT, request, file).await?;
    Ok(result["message"]
        .as_str()
        .context("Git 对齐响应异常")?
        .into())
}

async fn perform(cwd: &Path, inst: &VmInstance, status: &mut Status, manual: bool) -> Result<()> {
    let _life = migration::lock(cwd, &inst.name)?;
    let target = host(cwd)?;
    if let Some(t) = &target {
        status.branch.clone_from(&t.branch);
        status.head.clone_from(&t.head);
    }
    sync::reconcile(cwd, inst)
        .await
        .context("项目文件同步失败")?;
    let _files = sync::lock_files(cwd, inst, false)
        .await?
        .context("工作区正忙")?;
    status.message = match &target {
        Some(t) => git(cwd, inst, t, manual).await?,
        None => "宿主机无 Git 仓库，保留 VM 历史".into(),
    };
    let deps = invoke(cwd, inst, include_str!("align_deps.py"), json!({}), None).await?;
    status.message.push('；');
    status
        .message
        .push_str(deps["message"].as_str().context("依赖检查响应异常")?);
    ensure!(host(cwd)? == target, "宿主机版本已变化，请重新对齐");
    if manual && super::workspace_migration::restored(cwd) {
        super::workspace_migration::resume_alignment(cwd)?;
    }
    Ok(())
}

// Callers hold TRANSFER and VM_LIFECYCLE_LOCK, in that order.
pub(super) async fn run(cwd: &Path, inst: &VmInstance, manual: bool) -> Status {
    let mut status = Status {
        branch: String::new(),
        head: String::new(),
        ok: false,
        message: String::new(),
    };
    if backend::is_native(cwd) {
        status.message = "VM 原生工作区不与宿主机对齐".into();
        return status;
    }
    let result = tokio::time::timeout(
        Duration::from_secs(540),
        perform(cwd, inst, &mut status, manual),
    )
    .await
    .context("对齐超时，请检查 VM 后重试")
    .and_then(|r| r);
    if let Err(error) = result {
        if !status.message.is_empty() {
            status.message.push('；');
        }
        status.message.push_str(&format!("{error:#}"));
        tracing::warn!(%error,"VM alignment incomplete");
    } else {
        status.ok = true;
    }
    let dir = backend::instance_dir(cwd, &inst.name);
    let save = || -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut file, &status)?;
        file.persist(dir.join("host-alignment.json"))?;
        Ok(())
    };
    if let Err(error) = save() {
        tracing::warn!(%error,"Cannot save alignment status");
    }
    status
}

pub(super) fn last(cwd: &Path) -> Option<Status> {
    let bytes = fs::read(backend::instance_dir(cwd, "default").join("host-alignment.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::{RepositoryInitOptions, Signature};

    fn project() -> (tempfile::TempDir, Repository) {
        let temp = tempfile::tempdir().unwrap();
        let repo = Repository::init_opts(
            temp.path(),
            RepositoryInitOptions::new()
                .initial_head("main")
                .external_template(false),
        )
        .unwrap();
        (temp, repo)
    }

    fn commit(repo: &Repository, name: &str, data: &[u8]) -> Oid {
        let author = Signature::now("Test", "unit@example.invalid").unwrap();
        let mut tree = repo.treebuilder(None).unwrap();
        tree.insert(name, repo.blob(data).unwrap(), 0o100644)
            .unwrap();
        let parent = repo.head().ok().map(|r| r.peel_to_commit().unwrap());
        repo.commit(
            Some("HEAD"),
            &author,
            &author,
            "snapshot",
            &repo.find_tree(tree.write().unwrap()).unwrap(),
            &parent.iter().collect::<Vec<_>>(),
        )
        .unwrap()
    }

    #[test]
    fn exports_current_history_without_unrelated_objects_or_credentials() {
        let (dir, repo) = project();
        let first = commit(&repo, "first", b"one");
        let last = commit(&repo, "second", b"two");
        let private = repo.blob(b"uncommitted").unwrap();
        repo.remote("origin", "https://github.com/org/repo.git")
            .unwrap();
        let target = host(dir.path()).unwrap().unwrap();
        assert_eq!(target.branch, "main");
        assert_eq!(target.head, last.to_string());
        assert_eq!(
            target.origin.as_deref(),
            Some("https://github.com/org/repo.git")
        );
        let mut data = pack(dir.path(), &target, "").unwrap();
        let (_dest, guest) = project();
        let db = guest.odb().unwrap();
        let mut writer = db.packwriter().unwrap();
        std::io::copy(&mut data, &mut writer).unwrap();
        writer.commit().unwrap();
        assert!(db.exists(first) && db.exists(last) && !db.exists(private));
        assert_eq!(
            guest.find_commit(last).unwrap().parent_id(0).unwrap(),
            first
        );
        commit(&repo, "third", b"three");
        assert!(pack(dir.path(), &target, "").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn published_vm_origin_survives_alignment_without_editing_host_config() {
        let (dir, repo) = project();
        let cwd = dir.path();
        commit(&repo, "one", b"1");
        let instance = backend::instance_dir(cwd, "default");
        fs::create_dir_all(&instance).unwrap();
        let config = cwd.join(".git/config");
        let original = fs::read(&config).unwrap();
        let url = "https://github.com/dev/Example.git";
        github::save_publication(cwd, url).unwrap();
        github::save_publication(cwd, url).unwrap();
        assert_eq!(fs::read(&config).unwrap(), original);
        assert_eq!(host(cwd).unwrap().unwrap().origin.as_deref(), Some(url));
        assert_eq!(github::bound(cwd).as_deref(), Some("dev/example"));
        let other = "git@github.com:dev/Other.git";
        assert!(github::save_publication(cwd, other).is_err());
        repo.remote("origin", other).unwrap();
        assert_eq!(host(cwd).unwrap().unwrap().origin.as_deref(), Some(other));
        assert_eq!(github::bound(cwd).as_deref(), Some("dev/other"));
        for item in fs::read_dir(instance).unwrap() {
            let item = item.unwrap();
            if item.file_name().to_string_lossy().contains(".published-") {
                fs::remove_file(item.path()).unwrap();
            }
        }
    }

    #[test]
    fn cursor_alignment_is_distinct_from_github_auth() {
        let (dir, repo) = project();
        commit(&repo, "one", b"1");
        let url = "https://origin.cursor.com/hongxin-bao/todolist.git";
        repo.remote("origin", url).unwrap();
        assert!(github::repo(url).is_none());
        assert_eq!(
            host(dir.path()).unwrap().unwrap().origin.as_deref(),
            Some(url)
        );
        for push in [
            "https://github.com/hongxin-bao/todolist.git",
            "https://origin.cursor.com/hongxin-bao/ToDoList.git",
            "https://user@origin.cursor.com/hongxin-bao/todolist.git",
            "https://origin.cursor.com.invalid/hongxin-bao/todolist.git",
            "https://origin.cursor.com/hongxin-bao/..",
        ] {
            repo.remote_set_pushurl("origin", Some(push)).unwrap();
            assert!(host(dir.path()).is_err());
        }
        repo.remote_set_pushurl("origin", Some(url.trim_end_matches(".git")))
            .unwrap();
        assert!(host(dir.path()).is_ok());
    }

    #[test]
    fn only_allowlisted_documents_matching_both_index_and_head() {
        let (dir, repo) = project();
        let mut index = repo.index().unwrap();
        let folder = dir.path().join(".nonoclaw/artifacts/f1-task");
        fs::create_dir_all(&folder).unwrap();
        for name in [
            "NONOCLAW.md",
            "private.md",
            "artifacts/f1-task/spec.md",
            "artifacts/f1-task/intent.md",
            "artifacts/f1-task/plan.md",
        ] {
            let path = Path::new(".nonoclaw").join(name);
            fs::write(dir.path().join(&path), "doc").unwrap();
            index.add_path(&path).unwrap();
        }
        index.write().unwrap();
        let author = Signature::now("Test", "test@example.invalid").unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let head = repo
            .commit(Some("HEAD"), &author, &author, "docs", &tree, &[])
            .unwrap()
            .to_string();
        fs::write(folder.join("intent.md"), "edit").unwrap();
        fs::remove_file(folder.join("spec.md")).unwrap();
        index
            .remove_path(Path::new(".nonoclaw/NONOCLAW.md"))
            .unwrap();
        index.write().unwrap();
        assert_eq!(
            clean_documents(dir.path(), &head).unwrap(),
            ["artifacts/f1-task/plan.md"]
        );
        #[cfg(unix)]
        {
            fs::rename(&folder, dir.path().join("moved")).unwrap();
            std::os::unix::fs::symlink(dir.path().join("moved"), &folder).unwrap();
            assert!(clean_documents(dir.path(), &head).unwrap().is_empty());
        }
    }

    #[test]
    fn rejects_unsupported_duplicate_and_mismatched_origins() {
        let (dir, repo) = project();
        commit(&repo, "one", b"1");
        assert!(host(dir.path()).unwrap().unwrap().origin.is_none());
        for url in [
            "https://user:secret@github.com/org/repo.git",
            "https://user:secret@gitlab.com/org/repo.git",
        ] {
            repo.remote("origin", url).unwrap();
            assert!(host(dir.path()).is_err());
            repo.remote_delete("origin").unwrap();
        }
        repo.remote("origin", "git@github.com:org/repo.git")
            .unwrap();
        repo.remote_set_pushurl("origin", Some("https://github.com/org/other.git"))
            .unwrap();
        assert!(host(dir.path()).is_err());
        repo.remote_set_pushurl("origin", Some("https://github.com/org/repo.git"))
            .unwrap();
        assert!(host(dir.path()).is_ok());
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(repo.path().join("config"))
                .unwrap(),
            "[remote \"origin\"]\nurl = https://github.com/org/repo.git"
        )
        .unwrap();
        assert!(host(dir.path()).is_err());
    }

    #[test]
    fn rejects_sensitive_history_and_unsafe_host_states() {
        let (dir, repo) = project();
        commit(&repo, ".env.local", b"private");
        let tip = commit(&repo, "safe", b"ok");
        let target = host(dir.path()).unwrap().unwrap();
        assert!(pack(dir.path(), &target, "")
            .unwrap_err()
            .to_string()
            .contains("敏感"));
        fs::write(repo.path().join("index.lock"), "").unwrap();
        assert!(host(dir.path()).is_err());
        fs::remove_file(repo.path().join("index.lock")).unwrap();
        repo.set_head_detached(tip).unwrap();
        assert!(host(dir.path()).is_err());
        assert!(host(tempfile::tempdir().unwrap().path()).unwrap().is_none());
    }
}
