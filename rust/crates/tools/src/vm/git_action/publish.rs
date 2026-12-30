//! First publication runs under the same project and VM locks as panel pushes.
//! Only the authenticated host can create a repository. The guest sees Git URLs.
use super::{run, Action, Outcome, Publication, PublishMode, View};
use crate::vm::{
    backend::VmInstance,
    github,
    github_publish::{self, Repo, State},
    migration,
};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scan {
    commits: u64,
    files: Vec<String>,
    file_count: u64,
    origin: String,
}

struct Target {
    owner: String,
    name: String,
    editable: bool,
    remote: String,
}

fn target(cwd: &Path, origin: &str, login: &str, requested: &str) -> Result<Target> {
    let binding = github::publication_origin(cwd)?;
    let fixed = if origin.is_empty() {
        binding.as_deref()
    } else {
        Some(origin)
    };
    let (owner, name, remote) = if let Some(remote) = fixed {
        let slug = github::slug(remote).context("首次发布只支持 GitHub 仓库")?;
        ensure!(
            binding
                .as_deref()
                .is_none_or(|url| github::slug(url).is_some_and(|s| s.eq_ignore_ascii_case(slug))),
            "VM origin 与项目绑定不一致，请先核对远端地址"
        );
        let (owner, name) = slug.split_once('/').unwrap();
        ensure!(
            requested.is_empty() || name.eq_ignore_ascii_case(requested),
            "不能修改已有 origin 的仓库名"
        );
        (owner, name, remote.to_owned())
    } else {
        let name = if requested.is_empty() {
            cwd.file_name().and_then(|s| s.to_str()).unwrap_or_default()
        } else {
            requested
        };
        (
            login,
            name,
            format!("https://github.com/{login}/{name}.git"),
        )
    };
    github_publish::validate_name(name)?;
    Ok(Target {
        owner: owner.into(),
        name: name.into(),
        editable: fixed.is_none(),
        remote,
    })
}

fn confirm(p: &Publication, target: &Target, view: &View, state: State) -> Result<()> {
    ensure!(
        p.owner.eq_ignore_ascii_case(&target.owner)
            && p.name == target.name
            && p.branch == view.branch
            && p.sha == view.head
            && p.version == view.version,
        "账号、远端或 VM 提交已变化，请重新检查"
    );
    match (p.mode, state) {
        (PublishMode::Create, State::Missing) if p.repo_id.is_none() => Ok(()),
        (PublishMode::Empty, State::Empty(repo))
        | (PublishMode::Existing, State::Existing(repo))
            if Some(repo.id) == p.repo_id && repo.private == p.private =>
        {
            Ok(())
        }
        _ => bail!("GitHub 仓库、可见性或历史发生变化，请重新检查后确认"),
    }
}

pub(super) async fn execute(
    cwd: &Path,
    inst: &VmInstance,
    action: &Action,
    request_id: Option<String>,
) -> Result<Outcome> {
    let (version, name, confirmation) = match action {
        Action::PublishPreview { version, name } => (version, name, None),
        Action::Publish(p) => (&p.version, &p.name, Some(p)),
        _ => unreachable!(),
    };
    let _lock = migration::lock(cwd, &inst.name)?;
    let client = github::publish_client(cwd).await?;
    let login = client.login().await?;
    let scan = Action::PublishPreview {
        version: version.clone(),
        name: String::new(),
    };
    let mut result = run(cwd, inst, &scan, None).await?;
    ensure!(result.ok, "{}", result.message);
    let view = result.view.as_mut().context("无法读取 VM 仓库")?;
    let scan: Scan =
        serde_json::from_value(view.extra["publishScan"].take()).context("缺少 VM 历史检查结果")?;
    ensure!(
        view.version == *version
            && view.remote == scan.origin
            && !view.head.is_empty()
            && !view.branch.is_empty()
            && scan.commits > 0
            && scan.files.len() <= 100,
        "请重新检查 VM 提交"
    );
    let target = target(cwd, &scan.origin, &login, name)?;
    let (owner, name) = (&target.owner, &target.name);
    let state = client.probe(owner, name).await?;
    let Some(p) = confirmation else {
        let (state, repo, message) = match state {
            State::Missing => (
                "create",
                None,
                "已检查 GitHub 账号和提交历史，请确认新建仓库",
            ),
            State::Empty(repo) => ("empty", Some(repo), "远端仓库为空，请确认首次推送"),
            State::Existing(repo) => ("existing", Some(repo), "远端已有历史，不会创建或覆盖仓库"),
        };
        view.extra["publish"] = json!({
            "state":state, "owner":owner, "name":name, "editable":target.editable,
            "visibility":repo.map(|r| if r.private {"private"} else {"public"}),
            "repoId":repo.map(|r| r.id), "commits":scan.commits,
            "files":scan.files, "fileCount":scan.file_count,
        });
        result.message = message.into();
        return Ok(result);
    };
    confirm(p, &target, view, state)?;
    let repo = match state {
        State::Missing => {
            client
                .create(owner, name, &p.description, p.private)
                .await?
        }
        State::Empty(repo) => repo,
        State::Existing(repo) => {
            ensure!(!view.remote.is_empty(), "请先绑定已有仓库的 origin");
            repo
        }
    };
    finish(cwd, inst, p, view, &client, repo, request_id)
        .await
        .with_context(|| {
            let status = if matches!(state, State::Missing) {
                "已创建"
            } else {
                "已存在"
            };
            format!("GitHub 仓库 {owner}/{name} {status}，请重新检查后继续")
        })
}

async fn finish(
    cwd: &Path,
    inst: &VmInstance,
    p: &Publication,
    view: &View,
    client: &github_publish::Client,
    repo: Repo,
    request_id: Option<String>,
) -> Result<Outcome> {
    let target = target(cwd, &view.remote, &p.owner, &p.name)?;
    ensure!(
        target.owner.eq_ignore_ascii_case(&p.owner),
        "GitHub 仓库绑定已变化"
    );
    let remote = &target.remote;
    let mut version = view.version.clone();
    if view.remote.is_empty() {
        let connect = Action::Connect {
            version,
            remote: remote.clone(),
            name: "origin".into(),
            provider: "github".into(),
        };
        let connected = run(cwd, inst, &connect, None).await?;
        ensure!(connected.ok, "{}", connected.message);
        let now = connected.view.context("请检查 VM origin")?;
        ensure!(
            now.remote == *remote && now.head == p.sha && now.branch == p.branch,
            "VM 仓库已变化"
        );
        version = now.version;
    }
    let first = p.mode != PublishMode::Existing;
    let expected = if first {
        State::Empty(repo)
    } else {
        State::Existing(repo)
    };
    ensure!(
        client.probe(&p.owner, &p.name).await? == expected,
        "远端状态、仓库 ID 或可见性已变化，已停止推送"
    );
    // Keep the confirmed origin across restarts even if the transfer fails.
    github::save_publication(cwd, remote)?;
    let push = Action::Push {
        first,
        version,
        remote: remote.clone(),
        remote_name: "origin".into(),
        branch: p.branch.clone(),
        sha: p.sha.clone(),
    };
    let mut result = run(cwd, inst, &push, request_id).await?;
    ensure!(result.ok, "{}", result.message);
    let now = result.view.as_ref().context("请刷新检查远端提交")?;
    ensure!(
        now.remote == *remote
            && now.refs.get(&format!("refs/remotes/origin/{}", p.branch)) == Some(&p.sha),
        "远端跟踪分支未确认，请重新获取"
    );
    if github::ensure(cwd, inst).await {
        result.view = run(cwd, inst, &Action::Inspect, None).await?.view;
    }
    result.message = format!(
        "已发布到 GitHub {}/{} · {} · {}",
        p.owner, p.name, p.branch, p.sha
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::{git_action::apply, ssh, tools};
    use serde_json::Value;

    #[test]
    fn publish_requires_explicit_visibility_and_no_external_first_flag() {
        let mut action = json!({"kind":"publish", "version":"v", "owner":"dev","name":"test",
            "branch":"main","sha":"sha","mode":"create","repoId":null});
        assert!(serde_json::from_value::<Action>(action.clone()).is_err());
        action["private"] = json!(true);
        assert!(serde_json::from_value::<Action>(action).is_ok());
        assert!(serde_json::from_value::<Action>(
            json!({"kind":"push","version":"v","first":true})
        )
        .is_err());
    }

    #[tokio::test]
    #[ignore = "Run scripts/vm/test-github-publish.py with KVM"]
    async fn first_publish_qemu() -> Result<()> {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        let project = home.join("Example");
        let mock = std::env::var("NONOCLAW_TEST_GITHUB_URL")?;
        ensure!(
            mock.starts_with("http://127.0.0.1:")
                && std::env::var("NONOCLAW_TEST_GITHUB_API_URL")? == mock
                && std::env::var_os("NONOCLAW_HOME").as_deref()
                    == Some(home.join(".nonoclaw").as_os_str())
                && home
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("nc-publish-")
        );
        let result = exercise(&project).await;
        tools::release_project_vms(&project, true).await?;
        result
    }

    async fn call(cwd: &Path, input: Value, ok: bool) -> Result<View> {
        let result = apply(cwd, serde_json::from_value(input)?, None).await;
        println!("{}", result.message);
        ensure!(result.ok == ok, "unexpected panel outcome");
        result.view.context("panel lost its view")
    }

    async fn exercise(cwd: &Path) -> Result<()> {
        std::fs::write(cwd.join("file"), "seed\n")?;
        std::fs::write(cwd.join("unsaved"), "local\n")?;
        let inst = tools::ready_instance(cwd, "default")
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        let cmd = r#"set -eu
test -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}${SSH_AUTH_SOCK:-}"
mkdir -p /workspace/Example
cd /workspace/Example
git init -q -b main
git config user.name Tester
git config user.email test@example.invalid
echo seed > file
git add file
git commit -qm seed
echo local > unsaved
git remote add origin git@github.com:Org/Example.git"#;
        let (code, output) = ssh::exec(cwd, &inst, cmd, 30)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        ensure!(code == 0, "VM setup failed {output}");
        let v = call(cwd, json!({"kind":"inspect"}), true).await?;
        ensure!(v.extra["canPublish"] == true);
        let preview = |v: &View| json!({"kind":"publish_preview","version":v.version,"name":""});
        let fixed = call(cwd, preview(&v), true).await?;
        ensure!(
            fixed.extra["publish"]["state"] == "create"
                && fixed.extra["publish"]["editable"] == false
                && fixed.remote == "git@github.com:Org/Example.git"
        );
        let (code, _) = ssh::exec(
            cwd,
            &inst,
            "git -C /workspace/Example remote remove origin",
            20,
        )
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        ensure!(code == 0);
        let v = call(cwd, json!({"kind":"inspect"}), true).await?;
        ensure!(v.remote.is_empty());
        let mut v = call(cwd, preview(&v), true).await?;
        let plan = &v.extra["publish"];
        ensure!(
            plan["state"] == "create" && plan["commits"] == 1 && plan["files"] == json!(["file"])
        );
        let mut action = json!({"kind":"publish","version":v.version,"name":"Example","owner":"Org",
            "branch":"main","sha":v.head,"private":true,"description":"test","mode":"create","repoId":null});
        let mut changed = action.clone();
        changed["sha"] = json!("0".repeat(40));
        call(cwd, changed, false).await?;
        v = call(cwd, action.clone(), false).await?;
        ensure!(v.remote == "https://github.com/Org/Example.git" && v.distance.is_none());
        ensure!(github::bound(cwd).as_deref() == Some("org/example"));
        tools::release_project_vms(cwd, true).await?;
        let inst = tools::ready_instance(cwd, "default")
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        v = call(cwd, json!({"kind":"inspect"}), true).await?;
        v = call(cwd, preview(&v), true).await?;
        ensure!(
            v.extra["publish"]["state"] == "empty" && v.extra["publish"]["visibility"] == "private"
        );
        action["version"] = json!(v.version);
        action["mode"] = json!("empty");
        action["repoId"] = v.extra["publish"]["repoId"].clone();
        let mut wrong = action.clone();
        wrong["private"] = json!(false);
        call(cwd, wrong, false).await?;
        let end = call(cwd, action.clone(), true).await?;
        ensure!(end.distance == Some([0, 0]) && end.head == v.head && end.files.len() == 1);
        ensure!(github::bound(cwd).as_deref() == Some("org/example"));
        let seen = call(cwd, preview(&end), true).await?;
        ensure!(seen.extra["publish"]["state"] == "existing");
        call(cwd, action.clone(), false).await?;
        action["mode"] = json!("existing");
        action["version"] = json!(seen.version);
        action["private"] = json!(false);
        call(cwd, action.clone(), false).await?;
        action["private"] = json!(true);
        action["repoId"] = json!(99);
        call(cwd, action.clone(), false).await?;
        action["repoId"] = seen.extra["publish"]["repoId"].clone();
        let confirmed = call(cwd, action, true).await?;
        ensure!(confirmed.distance == Some([0, 0]));
        let (code, out) = ssh::exec(
            cwd,
            &inst,
            r#"set -eu
cd /workspace/Example
git branch -vv
test "$(git rev-parse --abbrev-ref '@{u}')" = origin/main || exit 11
test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"
test "$(cat unsaved)" = local || exit 12
test ! -f /root/.git-credentials || exit 13
git rev-parse HEAD"#,
            20,
        )
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
        ensure!(
            code == 0 && out.lines().any(|line| line == end.head),
            "upstream mismatch {code} {out}"
        );
        println!("verified main {}", end.head);
        Ok(())
    }
}
