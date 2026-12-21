//! Local panel writes. Only JSON and optional bundle bytes go through SSH stdin.
use super::{backend, ssh, sync, sync_host, workspace};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Inspect,
    Init {
        branch: String,
        remote: String,
    },
    Import {
        source: String,
        branch: String,
        remote: String,
    },
    Connect {
        version: String,
        remote: String,
    },
    Stage {
        version: String,
        paths: Vec<String>,
    },
    Unstage {
        version: String,
        paths: Vec<String>,
    },
    Commit {
        version: String,
        message: String,
        name: String,
        email: String,
    },
    Push {
        version: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    version: String,
    branch: String,
    head: String,
    remote: String,
    files: Vec<Change>,
    name: String,
    email: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Change {
    path: String,
    x: String,
    y: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub view: Option<View>,
}

impl Outcome {
    pub fn failed(message: &str) -> Self {
        Self {
            ok: false,
            message: message.into(),
            view: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reply {
    Verify {
        check: BTreeMap<String, Option<String>>,
    },
    Done(Outcome),
}

fn verify(root: &Path, check: BTreeMap<String, Option<String>>) -> Result<()> {
    ensure!(!check.is_empty(), "请选择文件");
    let (files, blocked) = sync_host::scan(root)?;
    for (path, expected) in check {
        let valid = path.split('/').all(|p| {
            !matches!(p, "" | "." | "..")
                && !p.contains(['\\', ':', '\0'])
                && !p.starts_with(".nonoclaw-sync-")
                && !workspace::is_sync_excluded(p.as_ref())
        });
        ensure!(
            valid
                && !crate::sensitive::is_sensitive_path(&root.join(&path))
                && !blocked.iter().any(|b| Path::new(&path).starts_with(b)),
            "所选文件包含敏感、排除或不支持的路径，无法安全同步"
        );
        ensure!(
            files.get(&path) == expected.as_ref(),
            "宿主机文件与 VM 不一致，请重新同步检查"
        );
    }
    Ok(())
}

async fn execute(cwd: &Path, action: Action) -> Result<Outcome> {
    let settings = backend::load_vm_settings();
    ensure!(
        settings.vm_mode() && settings.workspace_mode.as_deref() == Some("isolated"),
        "仅支持隔离 VM 工作区"
    );
    let _transfer = workspace::TRANSFER.lock().await;
    let _life = backend::VM_LIFECYCLE_LOCK.lock().await;
    let inst = backend::load_instance(cwd, "default")
        .filter(|i| backend::guest_ready_for_project(cwd, i))
        .context("当前项目的 VM 尚未就绪")?;
    let mut data = serde_json::to_vec(&action)?;
    ensure!(data.len() <= 128 * 1024, "请求过长，请减少选中文件");
    data.push(b'\n');
    sync::reconcile(cwd, &inst)
        .await
        .context("文件同步失败，已停止 Git 操作，请检查 VM 同步状态")?;
    let bundle = if matches!(action,Action::Import{ref source,..} if source==".nonoclaw/import.bundle")
    {
        Some(tokio::fs::File::from_std(
            sync_host::import_bundle(cwd)
                .context("无法打开项目下的 .nonoclaw/import.bundle，请先导出历史")?,
        ))
    } else {
        None
    };
    let root = workspace::workspace_root(cwd);
    let script = concat!(
        include_str!("git_import.py"),
        "\n",
        include_str!("git_action.py")
    )
    .replace('\'', "'\\''");
    let mut child = Command::new("ssh")
        .args(ssh::base_ssh_args(cwd, &inst))
        .arg(format!(
            "cd '{root}' && test \"$(pwd -P)\" = '{root}' && exec python3 -I -c '{script}'"
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap().take(8 * 1024 * 1024)).lines();
    input.write_all(&data).await?;
    let mut writer = if let Some(mut file) = bundle {
        tokio::io::copy(&mut file, &mut input).await?;
        drop(input);
        None
    } else {
        Some(input)
    };
    let mut checked = false;
    while let Some(line) = output.next_line().await? {
        match serde_json::from_str(&line)? {
            Reply::Verify { check } => {
                ensure!(
                    !checked && matches!(action, Action::Stage { .. } | Action::Commit { .. }),
                    "VM 校验请求异常"
                );
                let dir = cwd.to_owned();
                tokio::task::spawn_blocking(move || verify(&dir, check)).await??;
                writer
                    .as_mut()
                    .context("无效请求")?
                    .write_all(b"ok\n")
                    .await?;
                checked = true;
            }
            Reply::Done(result) => {
                ensure!(
                    child.wait().await?.success(),
                    "VM 连接中断，请重新检查 Git 状态"
                );
                return Ok(result);
            }
        }
    }
    anyhow::bail!("VM 未返回结果，请刷新核对后再操作")
}

pub async fn apply(cwd: &Path, action: Action) -> Outcome {
    match tokio::time::timeout(Duration::from_secs(300), execute(cwd, action)).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Outcome::failed(&error.to_string()),
        Err(_) => Outcome::failed("操作超时，请先核对历史和远端状态，避免重复操作"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn preflight_requires_matching_content_or_confirmed_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let check =
            |p: &str, hash: Option<String>| verify(root, BTreeMap::from([(p.to_string(), hash)]));
        let hash = Some(format!("{:x}", Sha256::digest(b"base")));
        std::fs::write(root.join("file"), "base").unwrap();
        assert!(check("file", hash.clone()).is_ok());
        assert!(check("file", None).is_err());
        std::fs::write(root.join("file"), "editor").unwrap();
        assert!(check("file", hash).is_err());
        assert!(check("deleted", None).is_ok());
        for path in [
            "../unsafe",
            "/root",
            ".env",
            ".git/config",
            "target/build",
            "a/.ssh/key",
        ] {
            assert!(check(path, None).is_err(), "{path}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("file"), root.join("link")).unwrap();
            assert!(check("link/path", None).is_err());
        }
    }
}
