//! Local panel writes. Only JSON and optional bundle bytes go through SSH stdin.
use super::{backend, ssh, sync, sync_host, workspace};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[cfg(unix)]
mod publish;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PublishMode {
    Create,
    Empty,
    Existing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    version: String,
    owner: String,
    name: String,
    #[serde(default)]
    description: String,
    private: bool,
    branch: String,
    sha: String,
    mode: PublishMode,
    #[serde(rename = "repoId")]
    repo_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Inspect,
    Align,
    AlignmentStatus,
    PublishPreview {
        version: String,
        #[serde(default)]
        name: String,
    },
    Publish(Publication),
    Advanced {
        version: String,
        op: String,
        #[serde(default)]
        args: serde_json::Value,
    },
    Fetch {
        version: String,
        #[serde(default)]
        remote: String,
    },
    Create {
        version: String,
        target: String,
    },
    Switch {
        version: String,
        target: String,
    },
    Advance {
        version: String,
        target: String,
    },
    Merge {
        version: String,
        target: String,
        name: String,
        email: String,
    },
    Init {
        branch: String,
        remote: String,
    },
    Import {
        source: String,
        #[serde(default)]
        preview: bool,
        #[serde(default)]
        expected: String,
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
        #[serde(default)]
        partial: bool,
        name: String,
        email: String,
    },
    Push {
        version: String,
        #[serde(skip_deserializing)]
        first: bool,
        #[serde(default)]
        remote: String,
        #[serde(default)]
        branch: String,
        #[serde(default)]
        sha: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    version: String,
    branch: String,
    head: String,
    remote: String,
    extra: serde_json::Value,
    refs: BTreeMap<String, String>,
    distance: Option<[u64; 2]>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(skip)]
    github_missing: bool,
}

impl Outcome {
    pub fn failed(message: &str) -> Self {
        Self {
            ok: false,
            message: message.into(),
            view: None,
            preview: None,
            github_missing: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reply {
    Verify {
        check: BTreeMap<String, Option<String>>,
    },
    Checkout {
        checkout: sync::Checkout,
    },
    Done(Outcome),
}

fn verify(root: &Path, check: BTreeMap<String, Option<String>>) -> Result<()> {
    ensure!(!check.is_empty(), "请选择文件");
    let sync_host::Scan { files, blocked, .. } = sync_host::scan(root)?;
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

async fn execute(cwd: &Path, action: Action, request_id: Option<String>) -> Result<Outcome> {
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
    if matches!(action, Action::AlignmentStatus) {
        let last = super::align::last(cwd);
        return Ok(Outcome {
            ok: last.as_ref().is_none_or(|s| s.ok),
            message: last
                .map(|s| format!("上次对齐 · {}", s.message))
                .unwrap_or_default(),
            view: None,
            preview: None,
            github_missing: false,
        });
    }
    let mut result = if matches!(action, Action::Align) {
        let status = super::align::run(cwd, &inst, true).await;
        let view = run(cwd, &inst, &Action::Inspect, None)
            .await
            .ok()
            .and_then(|r| r.view);
        Outcome {
            ok: status.ok,
            message: status.message,
            view,
            preview: None,
            github_missing: false,
        }
    } else {
        sync::reconcile(cwd, &inst)
            .await
            .map_err(|err| anyhow::anyhow!("同步尚未完成，已停止 Git 操作。{err}"))?;
        match &action {
            Action::PublishPreview { .. } | Action::Publish(_) => {
                #[cfg(unix)]
                let publish = publish::execute(cwd, &inst, &action, request_id).await;
                #[cfg(not(unix))]
                let publish: Result<Outcome> = Err(anyhow::anyhow!("当前平台不支持从 VM 首次发布"));
                publish.unwrap_or_else(|err| {
                    Outcome::failed(
                        &err.chain()
                            .map(|e| e.to_string())
                            .collect::<Vec<_>>()
                            .join("。"),
                    )
                })
            }
            _ => run(cwd, &inst, &action, request_id).await?,
        }
    };
    // A failed fetch may have updated some refs. Refresh the view instead of
    // blanking the panel or offering operations against a stale version.
    if !result.ok
        && matches!(
            action,
            Action::Fetch { .. }
                | Action::Push { .. }
                | Action::PublishPreview { .. }
                | Action::Publish(_)
        )
    {
        result.view = run(cwd, &inst, &Action::Inspect, None)
            .await
            .ok()
            .and_then(|r| r.view);
    }
    if result.ok && result.preview.is_none() {
        if let Some(view) = &result.view {
            if super::github::remember(cwd, &inst, &action, &view.remote).await {
                // First-time setup can change the author fields in the version stamp.
                let fresh = run(cwd, &inst, &Action::Inspect, None)
                    .await
                    .ok()
                    .and_then(|r| r.view);
                if let Some(mut fresh) = fresh {
                    for key in ["github", "repo", "diff"] {
                        if let Some(value) = view.extra.get(key) {
                            fresh.extra[key] = value.clone();
                        }
                    }
                    result.view = Some(fresh);
                } else {
                    result.view = None;
                    result.message.push_str("，请刷新仓库状态");
                }
            }
        }
    }
    if let Some(view) = result.view.as_mut() {
        if let Some(extra) = view.extra.as_object_mut() {
            if result.github_missing {
                extra.insert("githubMissing".into(), true.into());
            }
            if let Some(status) = super::align::last(cwd) {
                extra.insert("hostAlignment".into(), serde_json::to_value(status)?);
            }
            #[cfg(unix)]
            {
                let app = super::github::panel_policy(cwd)?;
                extra.insert(
                    "canPublish".into(),
                    (super::github::enabled() && app.is_null()).into(),
                );
                extra.insert("githubApp".into(), app);
            }
        }
    }
    Ok(result)
}

async fn run(
    cwd: &Path,
    inst: &backend::VmInstance,
    action: &Action,
    request_id: Option<String>,
) -> Result<Outcome> {
    let mut payload = serde_json::to_value(action)?;
    if let Some(id) = request_id {
        payload["request_id"] = serde_json::Value::String(id);
    }
    let mut data = serde_json::to_vec(&payload)?;
    ensure!(data.len() <= 128 * 1024, "请求过长，请减少选中文件");
    data.push(b'\n');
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
        include_str!("git_flow.py"),
        "\n",
        include_str!("git_diff.py"),
        "\n",
        include_str!("git_repo.py"),
        "\n",
        include_str!("git_github.py"),
        "\n",
        include_str!("git_proof.py"),
        "\n",
        include_str!("git_action.py")
    )
    .replace('\'', "'\\''");
    let proxy = super::github::for_action(cwd, inst, action).await?;
    let env = proxy
        .as_ref()
        .map(|bridge| format!("env NONOCLAW_GITHUB_API={} ", bridge.port))
        .unwrap_or_default();
    let mut child = Command::new("ssh")
        .args(ssh::base_ssh_args(cwd, inst))
        .arg(format!(
            "cd '{root}' && test \"$(pwd -P)\" = '{root}' && exec {env}python3 -I -c '{script}'"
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
    let mut checkout_lock = None;
    while let Some(line) = output.next_line().await? {
        match serde_json::from_str(&line)? {
            Reply::Verify { check } => {
                ensure!(
                    !checked
                        && (matches!(action, Action::Stage { .. } | Action::Commit { .. })
                            || matches!(action, Action::Advanced { op, .. } if matches!(op.as_str(), "diff_preview" | "diff_stage" | "diff_unstage"))),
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
            Reply::Checkout { checkout } => {
                ensure!(
                    checkout_lock.is_none()
                        && (matches!(
                            action,
                            Action::Create { .. }
                                | Action::Switch { .. }
                                | Action::Advance { .. }
                                | Action::Merge { .. }
                        ) || matches!(action, Action::Advanced { op, .. } if matches!(op.as_str(),
                           "flow_apply" | "stash_save" | "stash_apply" | "diff_restore" | "diff_recover"))),
                    "无效的分支请求"
                );
                let lock = sync::lock_files(cwd, inst, false)
                    .await?
                    .context("无法锁定同步目录")?;
                if !checkout.is_empty() {
                    let paths = checkout
                        .iter()
                        .map(|(path, (hash, _, _))| (path.clone(), hash.clone()))
                        .collect();
                    let dir = cwd.to_owned();
                    tokio::task::spawn_blocking(move || verify(&dir, paths)).await??;
                }
                sync::begin_checkout(cwd, inst, checkout)?;
                checkout_lock = Some(lock);
                writer
                    .as_mut()
                    .context("无效的分支确认")?
                    .write_all(b"ok\n")
                    .await?;
            }
            Reply::Done(mut result) => {
                ensure!(
                    child.wait().await?.success(),
                    "VM 连接中断，请重新检查 Git 状态"
                );
                #[cfg(unix)]
                if !result.ok && matches!(action, Action::Fetch { .. } | Action::Push { .. }) {
                    if let Some(bridge) = proxy.as_ref() {
                        result.github_missing = bridge.missing();
                    }
                    if let Some(reason) = proxy.as_ref().and_then(|bridge| bridge.remote_error()) {
                        result.message = if matches!(action, Action::Push { .. }) {
                            format!("推送未确认，请先核对远端提交。{reason}")
                        } else {
                            format!("获取失败。{reason}")
                        };
                    }
                }
                if let Some(lock) = checkout_lock.take() {
                    drop(lock);
                    sync::reconcile(cwd, inst).await.map_err(|err| {
                        anyhow::anyhow!(
                            "VM 分支操作已执行，文件同步尚未完成，请核对后重新同步检查。{err}"
                        )
                    })?;
                    if result.ok {
                        result.message.push_str("，已同步宿主机");
                    }
                }
                if let Some(flow) = result.view.as_mut().and_then(|v| v.extra.get_mut("flow")) {
                    if let Some(path) = flow.get("path").and_then(|p| p.as_str()) {
                        if !path.split('/').all(|p| {
                            !matches!(p, "" | "." | "..")
                                && !workspace::is_sync_excluded(p.as_ref())
                        }) || crate::sensitive::is_sensitive_path(&cwd.join(path))
                        {
                            flow["texts"] = serde_json::Value::Null;
                        }
                    }
                }
                return Ok(result);
            }
        }
    }
    anyhow::bail!("VM 未返回结果，请刷新核对后再操作")
}

pub async fn apply(cwd: &Path, action: Action, request_id: Option<String>) -> Outcome {
    let seconds = if matches!(
        action,
        Action::Align | Action::Inspect | Action::AlignmentStatus
    ) {
        600
    } else {
        300
    };
    match tokio::time::timeout(
        Duration::from_secs(seconds),
        execute(cwd, action, request_id),
    )
    .await
    {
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
