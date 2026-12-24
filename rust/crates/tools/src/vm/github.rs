//! Private SSH reverse forwards for persistent guest grants and single panel actions.
//! Git runs in the guest. Only this process authenticates upstream requests.
use super::{
    backend::{self, VmInstance},
    git_action::Action,
    github_api,
    github_wire::{self, Grant},
    ssh,
};
use anyhow::{anyhow, ensure, Result};
use regex::Regex;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn slug(url: &str) -> Option<&str> {
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    if !Regex::new(r"\A[A-Za-z0-9][A-Za-z0-9-]{0,38}\z")
        .unwrap()
        .is_match(owner)
        || !Regex::new(r"\A[A-Za-z0-9_.-]{1,100}\z")
            .unwrap()
            .is_match(name)
        || matches!(name, "." | "..")
    {
        return None;
    }
    Some(path)
}

pub(super) fn repo(url: &str) -> Option<String> {
    slug(url).map(str::to_ascii_lowercase)
}

// Only read literal values. Do not run host Git, expand includes or follow
// symlinks supplied by a workspace.
pub(super) fn config(path: &Path, section: &str, key: &str) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let mut active = false;
    let mut value = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            active = line.eq_ignore_ascii_case(section);
            continue;
        }
        if !active {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case(key) {
                if value.is_some() {
                    return None;
                }
                value = Some(v.trim().trim_matches('"').to_owned());
            }
        }
    }
    value
}

pub(super) fn local(cwd: &Path, section: &str, key: &str) -> Option<String> {
    if backend::is_native(cwd) {
        return None;
    }
    let dir = cwd.join(".git");
    if !dir.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    config(&dir.join("config"), section, key)
}

#[cfg(unix)]
pub(super) fn binding_path(cwd: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let meta = cwd.metadata().ok()?;
    let birth = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default();
    Some(backend::vm_root(cwd).join("default").join(format!(
        "github-{}-{}-{}",
        meta.dev(),
        meta.ino(),
        birth.as_nanos()
    )))
}

#[cfg(unix)]
fn published_path(cwd: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let git = cwd.join(".git").symlink_metadata().ok()?;
    git.is_dir().then_some(())?;
    Some(binding_path(cwd)?.with_extension(format!("published-{}-{}", git.dev(), git.ino())))
}

#[cfg(unix)]
fn saved_url(path: &Path) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 256 {
        return None;
    }
    let url = std::fs::read_to_string(path).ok()?;
    slug(&url)?;
    Some(url)
}

// A host repository without origin stays local. Only an explicit publication
// may associate that specific .git directory with a VM-only remote.
#[cfg(unix)]
pub(super) fn published_without_origin(cwd: &Path) -> Option<String> {
    saved_url(&published_path(cwd)?)
}

#[cfg(unix)]
pub(super) fn publication_origin(cwd: &Path) -> Result<Option<String>> {
    let dir = cwd.join(".git");
    if backend::is_native(cwd) || (!dir.try_exists()? && !dir.is_symlink()) {
        return Ok(binding_path(cwd).and_then(|path| saved_url(&path)));
    }
    ensure!(
        dir.symlink_metadata()?.is_dir() && dir.join("config").symlink_metadata()?.is_file(),
        "请先核对宿主机 Git 仓库配置"
    );
    let repository = git2::Repository::open_bare(dir)?;
    Ok(super::align::host_origin(&repository, cwd)?.or_else(|| published_without_origin(cwd)))
}

#[cfg(unix)]
pub(super) fn save_publication(cwd: &Path, remote: &str) -> Result<()> {
    use std::io::Write;
    ensure!(repo(remote).is_some(), "无效的 GitHub 仓库");
    if let Some(current) = publication_origin(cwd)? {
        ensure!(repo(&current) == repo(remote), "项目绑定已变化，请重新检查");
        return Ok(());
    }
    let path = if !backend::is_native(cwd) && cwd.join(".git").try_exists()? {
        published_path(cwd)
    } else {
        binding_path(cwd)
    }
    .ok_or_else(|| anyhow!("无法识别项目目录"))?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(remote.as_bytes())?;
    file.persist_noclobber(path)?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn bound(cwd: &Path) -> Option<String> {
    if !backend::is_native(cwd) && cwd.join(".git").symlink_metadata().is_ok() {
        if let Some(url) = local(cwd, "[remote \"origin\"]", "url") {
            return repo(&url);
        }
        published_without_origin(cwd)?;
        return repo(&publication_origin(cwd).ok()??);
    }
    repo(&saved_url(&binding_path(cwd)?)?)
}

#[cfg(unix)]
mod unix {
    use super::super::{
        github_app::Scope,
        github_cloud::{verify_push, Cloud},
    };
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, Response, StatusCode},
    };
    use hyper::body::Incoming;
    use hyper_util::rt::TokioIo;
    use std::{
        collections::HashMap,
        convert::Infallible,
        process::Stdio,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, LazyLock,
        },
    };
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        net::UnixListener,
        process::{Child, Command},
        sync::Mutex,
        task::JoinSet,
        time::timeout,
    };

    const READ_PORT: u16 = 39471;
    const PANEL_PORT: u16 = 39472;
    const LOGIN: &str = "请在宿主机使用 gh auth login 登录 github.com，再重试";
    static ACTIVE: LazyLock<Mutex<HashMap<PathBuf, Bridge>>> = LazyLock::new(Default::default);

    #[derive(Clone)]
    enum Access {
        Git(Grant),
        Api(Action),
    }

    static CLOUD: LazyLock<Result<Cloud>> = LazyLock::new(Cloud::load);

    pub(crate) fn enabled() -> bool {
        std::env::var("NONOCLAW_VM_GITHUB_AUTH").as_deref() != Ok("off")
    }

    fn cloud(cwd: &Path) -> Result<Option<&'static Cloud>> {
        match std::env::var("NONOCLAW_VM_GITHUB_AUTH").as_deref() {
            Ok("app") => {
                let config = CLOUD.as_ref().map_err(|e| anyhow!("{e}"))?;
                ensure!(
                    config.matches(cwd, &config.repository.to_ascii_lowercase()),
                    "项目路径或 origin 与 GitHub App 绑定不符"
                );
                Ok(Some(config))
            }
            Ok("gh" | "off") | Err(std::env::VarError::NotPresent) => Ok(None),
            _ => anyhow::bail!("无效的 NONOCLAW_VM_GITHUB_AUTH"),
        }
    }

    pub(crate) fn validate(cwd: &Path) -> Result<()> {
        if cloud(cwd)?.is_some() {
            let settings = backend::settings_for(cwd);
            ensure!(
                settings.vm_mode() && settings.workspace_mode.as_deref() == Some("isolated"),
                "GitHub App 需要隔离 VM 执行模式"
            );
        }
        Ok(())
    }

    pub(crate) fn panel_policy(cwd: &Path) -> Result<serde_json::Value> {
        Ok(match cloud(cwd)? {
            Some(c) => serde_json::json!({"repository":c.repository,"pushBranch":c.branch}),
            None => serde_json::Value::Null,
        })
    }

    fn scope(access: &Access) -> Scope {
        match access {
            Access::Git(Grant::Read) => Scope::Read,
            Access::Git(Grant::Push { .. }) => Scope::Push,
            Access::Api(_) => Scope::PullRead,
        }
    }

    enum Credentials {
        Gh,
        App(&'static Cloud),
    }
    impl Credentials {
        fn new(cwd: &Path, name: &str) -> Result<Self> {
            if let Some(c) = cloud(cwd)? {
                ensure!(
                    c.repository.eq_ignore_ascii_case(name),
                    "请求超出 GitHub App 仓库授权"
                );
                return Ok(Self::App(c));
            }
            Ok(Self::Gh)
        }
        async fn token(&self, scope: Scope) -> Result<String> {
            match self {
                Self::Gh => host_token().await,
                Self::App(c) => c.app.token(scope).await,
            }
        }
    }
    async fn gh(args: &[&str]) -> Result<String> {
        let output = timeout(
            Duration::from_secs(12),
            Command::new("gh")
                .args(args)
                .current_dir("/")
                .env("GH_PROMPT_DISABLED", "1")
                .env_remove("GH_DEBUG")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| anyhow!(LOGIN))?;
        ensure!(output.status.success(), LOGIN);
        Ok(String::from_utf8(output.stdout)
            .map_err(|_| anyhow!(LOGIN))?
            .trim()
            .into())
    }
    pub(crate) async fn publish_client(cwd: &Path) -> Result<super::super::github_publish::Client> {
        ensure!(
            enabled() && cloud(cwd)?.is_none(),
            "首次发布需要宿主机 GitHub CLI 授权，GitHub App 仅支持已绑定的仓库"
        );
        super::super::github_publish::Client::new(host_token().await?)
    }

    async fn host_token() -> Result<String> {
        let token = gh(&["auth", "token", "--hostname", "github.com"]).await?;
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            LOGIN
        );
        Ok(token)
    }

    struct Broker {
        project: Option<PathBuf>,
        instance: VmInstance,
        name: String,
        access: Access,
        provider: Credentials,
        client: nonoclaw_api::network::RoutedClient,
        verified: AtomicBool,
        used: AtomicBool,
        ancestor: std::sync::OnceLock<String>,
        // Only keep the status of GitHub's response. Git stderr and upstream
        // response bodies can contain credentials or untrusted server text.
        remote_failure: std::sync::OnceLock<StatusCode>,
    }
    impl Broker {
        async fn forward(&self, request: Request<Incoming>) -> Result<Response<Body>, StatusCode> {
            use StatusCode as S;
            let unattended = match &self.provider {
                Credentials::App(c) => {
                    if !c.matches(&c.project, &self.name) {
                        return Err(S::FORBIDDEN);
                    }
                    self.project.as_ref().and(c.branch.as_deref())
                }
                Credentials::Gh => {
                    if self
                        .project
                        .as_ref()
                        .is_some_and(|p| bound(p).as_deref() != Some(&self.name))
                    {
                        return Err(S::FORBIDDEN);
                    }
                    None
                }
            };
            let (parts, stream) = request.into_parts();
            let method = parts.method.as_str();
            let path = parts.uri.path_and_query().ok_or(S::BAD_REQUEST)?.as_str();
            let is_api = matches!(self.access, Access::Api(_));
            let limit = if is_api {
                128 * 1024
            } else if method == "GET" {
                0
            } else {
                128 * 1024 * 1024
            };
            let bytes = to_bytes(Body::new(stream), limit)
                .await
                .map_err(|_| S::PAYLOAD_TOO_LARGE)?;
            let mut write = false;
            let (url, kind) = match &self.access {
                Access::Git(grant) => {
                    let suffix = path
                        .strip_prefix(&format!("/{}", self.name))
                        .map(|s| s.strip_prefix(".git").unwrap_or(s))
                        .ok_or(S::FORBIDDEN)?;
                    if method == "POST"
                        && suffix == "/git-receive-pack"
                        && (matches!(grant, Grant::Push { .. }) || unattended.is_some())
                        && bytes == b"0000"[..]
                    {
                        return Ok(Response::builder()
                            .header("content-type", "application/x-git-receive-pack-result")
                            .body(Body::empty())
                            .unwrap());
                    }
                    let mut grant = grant.clone();
                    if let Grant::Push {
                        sha,
                        ancestor,
                        first,
                        ..
                    } = &mut grant
                    {
                        if let ("POST", Some(old)) =
                            (method, suffix.strip_prefix("/nonoclaw-ancestor/"))
                        {
                            if *first
                                || bytes.len() > 16 * 1024 * 1024
                                || !github_wire::proves_ancestry(&bytes, sha, old)
                            {
                                return Err(S::FORBIDDEN);
                            }
                            self.ancestor.set(old.to_owned()).map_err(|_| S::CONFLICT)?;
                            return Ok(Response::new(Body::empty()));
                        }
                        *ancestor = self.ancestor.get().cloned();
                    }
                    let service = match (unattended, method, suffix) {
                        (Some(_), "GET", "/info/refs?service=git-receive-pack")
                            if bytes.is_empty() =>
                        {
                            "git-receive-pack"
                        }
                        (Some(branch), "POST", "/git-receive-pack") => {
                            verify_push(
                                self.project.as_ref().unwrap(),
                                &self.instance,
                                branch,
                                &bytes,
                            )
                            .await
                            .map_err(|_| S::FORBIDDEN)?;
                            "git-receive-pack"
                        }
                        _ => github_wire::authorize(&grant, method, suffix, &bytes)
                            .ok_or(S::FORBIDDEN)?,
                    };
                    write =
                        unattended.is_none() && method == "POST" && service == "git-receive-pack";
                    let base = "https://github.com".to_owned();
                    #[cfg(test)]
                    let base = std::env::var("NONOCLAW_TEST_GITHUB_URL").unwrap_or(base);
                    (format!("{base}/{}.git{suffix}", self.name), service)
                }
                Access::Api(action) => {
                    let prefix = format!("/repos/{}", self.name);
                    let suffix = path
                        .get(prefix.len()..)
                        .filter(|_| path[..prefix.len()].eq_ignore_ascii_case(&prefix))
                        .ok_or(S::FORBIDDEN)?;
                    if !github_api::authorize(action, method, suffix, &bytes) {
                        return Err(S::FORBIDDEN);
                    }
                    if method != "GET" {
                        if !self.verified.load(Ordering::Acquire) {
                            return Err(S::FORBIDDEN);
                        }
                        write = true;
                    }
                    (format!("https://api.github.com{prefix}{suffix}"), "api")
                }
            };
            if write && self.used.swap(true, Ordering::AcqRel) {
                return Err(S::FORBIDDEN);
            }
            let scope = match kind {
                "git-receive-pack" => Scope::Push,
                "git-upload-pack" => Scope::Read,
                _ => scope(&self.access),
            };
            let token = self.provider.token(scope).await.map_err(|err| {
                tracing::warn!("GitHub authorization failed: {err}");
                S::UNAUTHORIZED
            })?;
            let mut upstream = self.client.current().request(parts.method.clone(), url);
            if is_api {
                upstream = upstream
                    .header("Accept", "application/vnd.github+json")
                    .header("Content-Type", "application/json");
            } else {
                if parts
                    .headers
                    .get("git-protocol")
                    .is_some_and(|v| v == "version=2")
                {
                    upstream = upstream.header("Git-Protocol", "version=2");
                }
                if method == "POST" {
                    upstream =
                        upstream.header("Content-Type", format!("application/x-{kind}-request"));
                }
            }
            if let Some(enc) = parts.headers.get("content-encoding") {
                if kind != "git-upload-pack" || enc != "gzip" {
                    return Err(S::BAD_REQUEST);
                }
                upstream = upstream.header("Content-Encoding", "gzip");
            }
            if method != "GET" {
                upstream = upstream.body(bytes);
            }
            let authorize = |req: reqwest::RequestBuilder, token: String| {
                if is_api {
                    req.bearer_auth(token)
                } else {
                    req.basic_auth("x-access-token", Some(token))
                }
            };
            let retry = if method == "GET" || kind == "git-upload-pack" {
                upstream.try_clone()
            } else {
                None
            };
            let mut res = authorize(upstream, token.clone())
                .send()
                .await
                .map_err(|_| S::BAD_GATEWAY)?;
            if res.status() == S::UNAUTHORIZED {
                if let Credentials::App(c) = &self.provider {
                    c.app.invalidate(scope, &token).await;
                    if let Some(req) = retry {
                        let renewed = c.app.token(scope).await.map_err(|_| S::UNAUTHORIZED)?;
                        res = authorize(req, renewed)
                            .send()
                            .await
                            .map_err(|_| S::BAD_GATEWAY)?;
                    }
                }
            }
            if !res.status().is_success() {
                if !is_api {
                    let _ = self.remote_failure.set(res.status());
                }
                return Err(if res.status().is_redirection() {
                    S::BAD_GATEWAY
                } else {
                    res.status()
                });
            }
            let mut response = Response::builder().status(res.status());
            if is_api {
                let mut data = Vec::new();
                while let Some(chunk) = res.chunk().await.map_err(|_| S::BAD_GATEWAY)? {
                    if data.len() + chunk.len() > 4 * 1024 * 1024 {
                        return Err(S::BAD_GATEWAY);
                    }
                    data.extend_from_slice(&chunk);
                }
                if let Access::Api(action) = &self.access {
                    if method == "GET" {
                        self.verified.store(
                            github_api::preflight_matches(action, &data),
                            Ordering::Release,
                        );
                    }
                }
                return Ok(response
                    .header("Content-Type", "application/json")
                    .body(Body::from(data))
                    .unwrap());
            }
            let mime = format!(
                "application/x-{kind}-{}",
                if method == "GET" {
                    "advertisement"
                } else {
                    "result"
                }
            );
            if !res
                .headers()
                .get("content-type")
                .is_some_and(|v| v == mime.as_str())
            {
                return Err(S::BAD_GATEWAY);
            }
            response = response.header("Content-Type", mime);
            Ok(response
                .body(Body::from_stream(res.bytes_stream()))
                .unwrap())
        }
    }
    async fn serve(listener: UnixListener, broker: Arc<Broker>, mut child: Child) {
        let _keep_alive = child.stdin.take();
        let mut jobs = JoinSet::new();
        loop {
            tokio::select! {
                _=child.wait()=>break,
                Some(_)=jobs.join_next()=>{},
                stream=listener.accept(),if jobs.len()<4=>{
                    let Ok((stream,_))=stream else {break};
                    let b=broker.clone();
                    jobs.spawn(async move{
                        let svc=hyper::service::service_fn(move|req|{
                            let b=b.clone();
                            async move{Ok::<_,Infallible>(b.forward(req).await.unwrap_or_else(|s|Response::builder().status(s).body(Body::empty()).unwrap()))}
                        });
                        let _=timeout(Duration::from_secs(180),hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream),svc)).await;
                    });
                }
            }
        }
    }

    pub(crate) struct Bridge {
        pub(crate) port: u16,
        task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
        broker: Arc<Broker>,
    }
    impl Bridge {
        pub(crate) fn missing(&self) -> bool {
            self.broker.remote_failure.get() == Some(&StatusCode::NOT_FOUND)
        }
        pub(crate) fn remote_error(&self) -> Option<String> {
            remote_error(&self.broker.name, *self.broker.remote_failure.get()?)
        }
    }
    pub(super) fn remote_error(name: &str, status: StatusCode) -> Option<String> {
        let reason = match status {
            StatusCode::NOT_FOUND => {
                "仓库不存在或当前账号无权访问。请核对 origin，或选择「发布到 GitHub」检查能否创建空仓库"
            }
            StatusCode::UNAUTHORIZED => "GitHub 认证未通过，请检查宿主机登录或 GitHub App 授权",
            StatusCode::FORBIDDEN => "GitHub 拒绝访问，请检查仓库权限、组织策略或请求限制",
            _ => return None,
        };
        Some(format!("GitHub {name}（HTTP {}）{reason}", status.as_u16()))
    }
    impl Drop for Bridge {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn open(
        cwd: &Path,
        inst: &VmInstance,
        name: String,
        access: Access,
        setup: Option<String>,
        provider: Credentials,
    ) -> Result<Bridge> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("nc-gh-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let path = dir.path().join("git");
        let listener = UnixListener::bind(&path)?;
        let port = if setup.is_some() {
            READ_PORT
        } else {
            PANEL_PORT
        };
        let mut child = Command::new("ssh")
            .args([
                "-F",
                "/dev/null",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "-o",
                "ForwardAgent=no",
                "-R",
            ])
            .arg(format!("127.0.0.1:{port}:{}", path.display()))
            .args(ssh::base_ssh_args(cwd, inst))
            .arg(format!(
                "set -e; {} echo ready; exec cat >/dev/null",
                setup.as_deref().unwrap_or_default()
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        timeout(Duration::from_secs(15), reader.read_line(&mut ready)).await??;
        ensure!(
            ready.trim() == "ready",
            "VM GitHub 通道未就绪，请检查 SSH 转发或重新启动 VM"
        );
        let broker = Arc::new(Broker {
            name,
            access,
            instance: inst.clone(),
            project: setup.as_ref().map(|_| cwd.to_owned()),
            provider,
            client: nonoclaw_api::network::RoutedClient::new(|b| {
                b.redirect(reqwest::redirect::Policy::none())
                    .user_agent("NonoClaw-VM")
                    .timeout(Duration::from_secs(130))
            }),
            verified: false.into(),
            used: false.into(),
            ancestor: Default::default(),
            remote_failure: Default::default(),
        });
        Ok(Bridge {
            port,
            task: tokio::spawn(serve(listener, broker.clone(), child)),
            _dir: dir,
            broker,
        })
    }

    async fn setup(cwd: &Path, name: &str, provider: &Credentials) -> String {
        let get = |key: &str| {
            local(cwd, "[user]", key)
                .or_else(|| {
                    config(
                        &nonoclaw_core::home_dir()?.join(".gitconfig"),
                        "[user]",
                        key,
                    )
                })
                .filter(|v| {
                    v.len() <= 256
                        && !v.is_empty()
                        && !v.contains(['<', '>'])
                        && !v.chars().any(char::is_control)
                })
        };
        let mut names = vec![name.to_owned()];
        if let Some(raw) = local(cwd, "[remote \"origin\"]", "url")
            .filter(|raw| repo(raw).as_deref() == Some(name))
        {
            let path = &raw.split_once("github.com").unwrap().1[1..];
            names.push(path.strip_suffix(".git").unwrap_or(path).to_string());
        }
        let mut author = get("name");
        let mut email = get("email");
        let mut push_branch = None;
        if let Credentials::App(c) = provider {
            push_branch = c.branch.as_deref();
            names.push(c.repository.clone());
            author.get_or_insert_with(|| "NonoClaw".into());
            email.get_or_insert_with(|| "nonoclaw@localhost.invalid".into());
        } else if author.is_none() || email.is_none() {
            if let Some(login) = gh(&["api", "--hostname", "github.com", "user", "--jq", ".login"])
                .await
                .ok()
                .filter(|v| Regex::new("^[a-zA-Z0-9-]{1,39}$").unwrap().is_match(v))
            {
                email.get_or_insert_with(|| format!("{login}@users.noreply.github.com"));
                author.get_or_insert(login);
            }
        }
        let settings = serde_json::json!({
            "name":author,"githubAuth":if matches!(provider, Credentials::App(_)) { "app" } else { "gh" },
            "pushBranch":push_branch,
            "email":email,
            "repo":name,"names":names,"root":super::super::workspace::workspace_root(cwd),
            "base":format!("http://127.0.0.1:{READ_PORT}/{name}")
        });
        let quote = |s: &str| s.replace('\'', "'\\''");
        format!(
            "python3 -I -c '{}' '{}'; ",
            quote(include_str!("github_setup.py")),
            quote(&settings.to_string())
        )
    }

    fn key(cwd: &Path, inst: &VmInstance) -> PathBuf {
        backend::instance_dir(cwd, &inst.name)
    }

    pub(crate) async fn ensure(cwd: &Path, inst: &VmInstance) -> bool {
        let settings = backend::settings_for(cwd);
        if !enabled()
            || !settings.vm_mode()
            || settings.workspace_mode.as_deref() != Some("isolated")
        {
            stop(cwd, inst).await;
            return false;
        }
        let binding = match cloud(cwd) {
            Ok(Some(c)) if inst.name == "default" => Some(c.repository.to_ascii_lowercase()),
            Ok(Some(_)) => None,
            Ok(None) => bound(cwd),
            Err(err) => {
                tracing::warn!("VM GitHub 配置不可用: {err}");
                None
            }
        };
        let Some(name) = binding else {
            stop(cwd, inst).await;
            return false;
        };
        let mut active = ACTIVE.lock().await;
        let key = key(cwd, inst);
        if active
            .get(&key)
            .is_some_and(|b| b.broker.name == name && !b.task.is_finished())
        {
            return false;
        }
        active.remove(&key);
        let Ok(provider) = Credentials::new(cwd, &name) else {
            return false;
        };
        if matches!(provider, Credentials::Gh) && provider.token(Scope::Read).await.is_err() {
            return false;
        }
        match open(
            cwd,
            inst,
            name.clone(),
            Access::Git(Grant::Read),
            Some(setup(cwd, &name, &provider).await),
            provider,
        )
        .await
        {
            Ok(bridge) => {
                active.insert(key, bridge);
                true
            }
            Err(_) => {
                tracing::warn!("VM GitHub read bridge unavailable");
                false
            }
        }
    }
    pub(crate) async fn stop(cwd: &Path, inst: &VmInstance) {
        ACTIVE.lock().await.remove(&key(cwd, inst));
    }

    pub(crate) async fn for_action(
        cwd: &Path,
        inst: &VmInstance,
        action: &Action,
    ) -> Result<Option<Bridge>> {
        if !enabled() {
            return Ok(None);
        }
        let app = cloud(cwd)?;
        let binding = || {
            app.map(|c| c.repository.to_ascii_lowercase())
                .or_else(|| bound(cwd))
        };
        if let Some(c) = app {
            c.check_action(action)?;
        }
        let (remote, grant) = match action {
            Action::Connect { remote, .. } | Action::Init { remote, .. } => {
                if let (Some(current), Some(name)) = (binding(), repo(remote)) {
                    ensure!(
                        current == name,
                        "GitHub 仓库与本机项目绑定不一致，已拒绝授权"
                    );
                }
                return Ok(None);
            }
            Action::Import { source, .. } => (source.as_str(), Access::Git(Grant::Read)),
            Action::Fetch { remote, .. } => (remote.as_str(), Access::Git(Grant::Read)),
            Action::Push {
                remote,
                branch,
                sha,
                first,
                ..
            } => (
                remote.as_str(),
                Access::Git(Grant::Push {
                    first: *first,
                    branch: branch.clone(),
                    sha: sha.clone(),
                    ancestor: None,
                }),
            ),
            Action::Advanced { op, args, .. } if op.starts_with("github_") => (
                args["remote"].as_str().unwrap_or(""),
                Access::Api(action.clone()),
            ),
            _ => return Ok(None),
        };
        let Some(name) = repo(remote) else {
            ensure!(
                app.is_none() || remote.starts_with('/') || remote == ".nonoclaw/import.bundle",
                "请刷新并核对 GitHub App 仓库地址"
            );
            return Ok(None);
        };
        if let Some(current) = binding() {
            ensure!(
                current == name,
                "GitHub 仓库与本机项目绑定不一致，已拒绝授权"
            )
        }
        let provider = Credentials::new(cwd, &name)?;
        if let Err(err) = provider.token(scope(&grant)).await {
            if app.is_none()
                && matches!(grant, Access::Git(Grant::Read))
                && remote.starts_with("https://github.com/")
            {
                return Ok(None);
            }
            return Err(err);
        }
        open(cwd, inst, name, grant, None, provider).await.map(Some)
    }

    pub(crate) async fn remember(
        cwd: &Path,
        inst: &VmInstance,
        action: &Action,
        remote: &str,
    ) -> bool {
        if !enabled() {
            return false;
        }
        let selected = match action {
            Action::Init { remote, .. }
            | Action::Connect { remote, .. }
            | Action::Fetch { remote, .. }
            | Action::Push { remote, .. } => remote,
            Action::Import { source, remote, .. } => {
                if remote.is_empty() {
                    source
                } else {
                    remote
                }
            }
            Action::Advanced { op, args, .. } if op.starts_with("github_") => {
                args["remote"].as_str().unwrap_or("")
            }
            _ => return false,
        };
        let Some(name) = repo(selected) else {
            return false;
        };
        if repo(remote).as_ref() != Some(&name) {
            return false;
        }
        if matches!(cloud(cwd), Ok(None))
            && bound(cwd).is_none()
            && (backend::is_native(cwd) || !cwd.join(".git").exists())
            && save_publication(cwd, selected).is_err()
        {
            return false;
        }
        if ensure(cwd, inst).await {
            return true;
        }
        if matches!(
            action,
            Action::Import { .. } | Action::Connect { .. } | Action::Init { .. }
        ) && ACTIVE
            .lock()
            .await
            .get(&key(cwd, inst))
            .is_some_and(|b| b.broker.name == name && !b.task.is_finished())
        {
            let Ok(provider) = Credentials::new(cwd, &name) else {
                return false;
            };
            let command = setup(cwd, &name, &provider).await;
            return matches!(ssh::exec(cwd, inst, &command, 15).await, Ok((0, _)));
        }
        false
    }
}
#[cfg(unix)]
pub(super) use unix::*;
#[cfg(not(unix))]
pub(super) struct Bridge {
    pub port: u16,
}
#[cfg(not(unix))]
pub(super) async fn ensure(_: &Path, _: &VmInstance) {}
#[cfg(not(unix))]
pub(super) async fn stop(_: &Path, _: &VmInstance) {}
#[cfg(not(unix))]
pub(super) async fn for_action(_: &Path, _: &VmInstance, _: &Action) -> Result<Option<Bridge>> {
    Ok(None)
}
#[cfg(not(unix))]
pub(super) async fn remember(_: &Path, _: &VmInstance, _: &Action, _: &str) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn remote_errors_distinguish_missing_repository_from_bad_credentials() {
        use axum::http::StatusCode;
        let message = |code| unix::remote_error("org/project", code).unwrap();
        let missing = message(StatusCode::NOT_FOUND);
        assert!(missing.contains("org/project") && missing.contains("404"));
        assert!(missing.contains("无权访问") && missing.contains("创建空仓库"));
        assert!(message(StatusCode::UNAUTHORIZED).contains("认证"));
        assert!(message(StatusCode::FORBIDDEN).contains("权限"));
        assert!(unix::remote_error("org/project", StatusCode::BAD_GATEWAY).is_none());
    }

    #[test]
    fn only_clean_github_urls_are_accepted() {
        for url in ["git@github.com:Org/Repo.git", "https://github.com/org/repo"] {
            assert_eq!(repo(url).as_deref(), Some("org/repo"));
        }
        for url in [
            "https://token@github.com/org/repo",
            "https://github.com/org/..",
            "https://github.com/a/b?x",
            "git@github.com.evil:a/b",
            "https://github.com/org/repo/other",
            "https://github.com/org/%2f",
        ] {
            assert!(repo(url).is_none());
        }
    }

    #[test]
    fn binding_follows_project_identity_and_origin_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        let old = binding_path(&root).unwrap();
        fs::rename(&root, dir.path().join("old")).unwrap();
        fs::create_dir(&root).unwrap();
        assert_ne!(old, binding_path(&root).unwrap());
        let git = root.join(".git");
        let config = git.join("config");
        fs::create_dir(&git).unwrap();
        let origin = "[remote \"origin\"]\n url = git@github.com:Org/Repo.git\n";
        fs::write(&config, origin).unwrap();
        assert_eq!(bound(&root).as_deref(), Some("org/repo"));
        fs::write(&config, format!("{origin}{origin}")).unwrap();
        assert!(bound(&root).is_none());
        fs::rename(&config, dir.path().join("other")).unwrap();
        assert!(bound(&root).is_none());
        fs::write(dir.path().join("other"), origin).unwrap();
        symlink(dir.path().join("other"), config).unwrap();
        assert!(bound(&root).is_none());
    }
}
