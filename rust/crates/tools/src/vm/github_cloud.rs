//! One trusted cloud service owns one project and one GitHub App installation.
use super::{
    backend::VmInstance, github::repo, github_api, github_app::App, github_wire, ssh, workspace,
};
use anyhow::{anyhow, ensure, Result};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

pub(super) struct Cloud {
    pub project: PathBuf,
    pub repository: String,
    pub branch: Option<String>,
    pub app: App,
}

fn setting(name: &str) -> Result<String> {
    let name = format!("NONOCLAW_GITHUB_APP_{name}");
    std::env::var(&name)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("缺少 {name}"))
}

fn branch(value: Option<String>) -> Result<Option<String>> {
    if let Some(b) = &value {
        ensure!(
            github_api::valid_branch(b)
                && !b.starts_with('-')
                && !b.ends_with('.')
                && !matches!(b.as_str(), "main" | "master" | "HEAD" | "@"),
            "云端推送需要指定一个非主线分支"
        );
    }
    Ok(value)
}

impl Cloud {
    pub fn load() -> Result<Self> {
        let project = PathBuf::from(setting("PROJECT")?);
        let key = PathBuf::from(setting("PRIVATE_KEY")?);
        ensure!(
            project.is_absolute() && project.is_dir() && key.is_absolute(),
            "GitHub App 需要项目目录和私钥的绝对路径"
        );
        let project = project.canonicalize()?;
        ensure!(
            !key.canonicalize()?.starts_with(&project),
            "GitHub App 私钥必须存放在项目目录外"
        );
        let repository = setting("REPOSITORY")?;
        ensure!(
            repo(&format!("https://github.com/{repository}")).as_deref()
                == Some(&repository.to_ascii_lowercase()),
            "GitHub App 仓库应为 owner/repo，不含 .git"
        );
        let app_id = setting("ID")?.parse()?;
        let installation = setting("INSTALLATION_ID")?.parse()?;
        let branch = branch(
            std::env::var_os("NONOCLAW_GITHUB_APP_PUSH_BRANCH")
                .map(|b| b.into_string().map_err(|_| anyhow!("无效分支名")))
                .transpose()?,
        )?;
        let name = repository.to_ascii_lowercase();
        #[cfg(test)]
        if let Ok(url) = std::env::var("NONOCLAW_TEST_GITHUB_URL") {
            return Ok(Self {
                app: App::for_test(app_id, installation, &key, &name, &url)?,
                project,
                repository,
                branch,
            });
        }
        Ok(Self {
            app: App::new(app_id, installation, &key, &name)?,
            project,
            repository,
            branch,
        })
    }

    pub fn check_action(&self, action: &super::git_action::Action) -> Result<()> {
        use super::git_action::Action;
        match action {
            Action::Push { branch, remote, .. }
                if !remote.starts_with('/') && super::github::repo(remote).is_some() =>
            {
                ensure!(
                    self.branch.as_ref() == Some(branch),
                    "GitHub App 未授权向此分支推送"
                );
            }
            Action::Advanced { op, .. } if op.starts_with("github_") => {
                ensure!(
                    matches!(op.as_str(), "github_detail" | "github_list"),
                    "GitHub App 模式仅支持读取 PR，请在 GitHub 上完成写操作"
                );
            }
            Action::Import { remote, .. }
            | Action::Init { remote, .. }
            | Action::Connect { remote, .. }
                if !remote.is_empty() && !remote.starts_with('/') =>
            {
                ensure!(
                    repo(remote).is_some_and(|name| self.repository.eq_ignore_ascii_case(&name)),
                    "远端与 GitHub App 仓库绑定不符"
                );
            }
            _ => {}
        }
        Ok(())
    }

    pub fn matches(&self, cwd: &Path, name: &str) -> bool {
        cwd.canonicalize().is_ok_and(|p| p == self.project)
            && self.repository.eq_ignore_ascii_case(name)
            && if super::backend::is_native(cwd) {
                super::github::bound(cwd).is_none_or(|repo| repo == name)
            } else {
                cwd.join(".git").symlink_metadata().is_err()
                    || super::github::bound(cwd).as_deref() == Some(name)
            }
    }
}

pub(super) async fn verify_push(
    project: &Path,
    inst: &VmInstance,
    branch: &str,
    body: &[u8],
) -> Result<()> {
    let (old, new) =
        github_wire::update(body, branch).ok_or_else(|| anyhow!("不允许此推送目标"))?;
    if old.bytes().all(|b| b == b'0') {
        return Ok(());
    }
    let root = workspace::workspace_root(project);
    let script = include_str!("git_proof.py").replace('\'', "'\\''");
    let command = format!(
        "cd '{root}' && exec env GIT_NO_REPLACE_OBJECTS=1 python3 -I -c '{script}\nimport sys\nsys.stdout.buffer.write(ancestry_proof(*sys.argv[1:]))' {old} {new}"
    );
    let mut child = Command::new("ssh")
        .args(["-F", "/dev/null", "-o", "ForwardAgent=no"])
        .args(ssh::base_ssh_args(project, inst))
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut data = Vec::new();
    let mut output = child.stdout.take().unwrap().take(16 * 1024 * 1024 + 1);
    timeout(Duration::from_secs(45), async {
        output.read_to_end(&mut data).await?;
        ensure!(
            data.len() <= 16 * 1024 * 1024
                && child.wait().await?.success()
                && github_wire::proves_ancestry(&data, new, old),
            "云端推送必须是快进更新"
        );
        Ok(())
    })
    .await?
}

#[test]
fn cloud_push_requires_exact_branch() {
    assert!(branch(None).unwrap().is_none());
    for bad in [
        "main",
        "master",
        "HEAD",
        "",
        "bot/*",
        "refs/../main",
        "-d",
        "abc.lock",
        "a.",
    ] {
        assert!(branch(Some(bad.into())).is_err());
    }
    assert!(branch(Some("bot/test".into())).is_ok());
}

#[cfg(test)]
#[tokio::test]
#[ignore = "Requires scripts/vm/test-github-app.py and KVM"]
async fn cloud_github_vm() -> Result<()> {
    use super::tools::release_project_vms;
    let mock = std::env::var("NONOCLAW_TEST_GITHUB_URL")?;
    ensure!(mock.starts_with("http://127.0.0.1:"));
    let project = PathBuf::from(setting("PROJECT")?);
    ensure!(project == PathBuf::from(std::env::var_os("HOME").unwrap()).join("project"));
    super::validate_github_auth(&project)?;
    ensure!(super::validate_github_auth(project.parent().unwrap()).is_err());
    use super::git_action::Action;
    let policy = Cloud::load()?;
    ensure!(policy
        .check_action(&Action::Push {
            first: false,
            remote: "https://github.com/Org/Example.git".into(),
            remote_name: "origin".into(),
            branch: "main".into(),
            sha: "1".repeat(40),
            version: String::new()
        })
        .is_err());
    ensure!(policy
        .check_action(&Action::Advanced {
            op: "github_merge".into(),
            version: String::new(),
            args: serde_json::json!({})
        })
        .is_err());
    ensure!(policy
        .check_action(&Action::Import {
            source: ".nonoclaw/import.bundle".into(),
            branch: "main".into(),
            remote: "https://github.com/Other/Repo.git".into(),
            expected: String::new(),
            preview: false
        })
        .is_err());
    let run = exercise_guest(&project).await;
    release_project_vms(&project, true).await?;
    run
}

#[cfg(test)]
async fn exercise_guest(project: &Path) -> Result<()> {
    let inst = super::tools::ready_instance(project, "default")
        .await
        .map_err(|e| anyhow!(e))?;
    let init = r#"set -eu
export GIT_TERMINAL_PROMPT=0
test -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}${SSH_AUTH_SOCK:-}${NONOCLAW_GITHUB_APP_PRIVATE_KEY:-}"
test ! -f /root/.git-credentials
test ! -f /root/.config/gh/hosts.yml
test "$(git ls-remote --get-url https://github.com/Org/Example.git)" = http://127.0.0.1:39471/org/example.git
mkdir -p /workspace/project
cd /workspace/project
git clone -q --single-branch https://github.com/Org/Example.git .
test "$(cat seed)" = seed
test ! -e incoming
test "$(git config --get nonoclaw.githubAuth)" = app
test "$(git config --get nonoclaw.pushBranch)" = bot/test"#;
    let (code, out) = ssh::exec(project, &inst, init, 80)
        .await
        .map_err(|e| anyhow!(e))?;
    ensure!(code == 0, "clone failed: {out}");
    super::github::stop(project, &inst).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    super::sync::desktop_sync(project).await;
    use super::git_action::{apply, Action};
    let result = apply(project, Action::Inspect, None).await;
    ensure!(result.ok, "panel inspection: {}", result.message);
    let view = serde_json::to_value(result.view)?;
    ensure!(view["extra"]["githubApp"]["pushBranch"] == "bot/test");
    ensure!(view["extra"]["canPublish"] == false);
    let action = Action::Fetch {
        background: false,
        remote: view["remote"].as_str().unwrap().into(),
        remote_name: "origin".into(),
        version: view["version"].as_str().unwrap().into(),
    };
    let fetched = apply(project, action, None).await;
    ensure!(fetched.ok, "panel fetch: {}", fetched.message);
    let job = r#"set -eu
sleep 2
export GIT_TERMINAL_PROMPT=0
cd /workspace/project
test ! -e incoming
git pull --ff-only origin upstream
test "$(cat incoming)" = "remote update"
git switch -qc bot/test
git commit --allow-empty -qm first
git push -u origin bot/test
git commit --allow-empty -qm second
git push
test "$(git ls-remote origin refs/heads/bot/test | cut -f1)" = "$(git rev-parse HEAD)"
if git push origin HEAD:main; then exit 1; fi
if git push origin :bot/test; then exit 1; fi
if git push --force origin HEAD~1:bot/test; then exit 1; fi
if git ls-remote http://127.0.0.1:39471/org/other.git; then exit 1; fi
test "$(git ls-remote origin refs/heads/bot/test | cut -f1)" = "$(git rev-parse HEAD)"
echo cloud-verified"#;
    let launch = format!("nohup sh -c '{job}' </dev/null >/tmp/job-log 2>&1 &");
    let (code, _) = ssh::exec(project, &inst, &launch, 10)
        .await
        .map_err(|e| anyhow!(e))?;
    ensure!(code == 0, "failed to launch detached Git job");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let check="for n in $(seq 1 45); do grep -q cloud-verified /tmp/job-log && break; sleep 1; done; cat /tmp/job-log";
    let (code, out) = ssh::exec(project, &inst, check, 55)
        .await
        .map_err(|e| anyhow!(e))?;
    ensure!(
        code == 0 && out.contains("cloud-verified"),
        "guest test: {code} {out}"
    );
    Ok(())
}
