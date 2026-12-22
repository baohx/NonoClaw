//! Host-only personal GitHub publishing. The guest never sees this client.
use anyhow::{anyhow, bail, ensure, Result};
use reqwest::{header, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use std::time::Duration;
use tokio::sync::OnceCell;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(super) struct Repo {
    pub id: u64,
    pub private: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Missing,
    Empty(Repo),
    Existing(Repo),
}

#[derive(Deserialize)]
struct User {
    login: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct ListedRepo {
    full_name: String,
}

#[derive(Deserialize)]
struct Permissions {
    push: bool,
}

#[derive(Deserialize)]
struct Metadata {
    full_name: String,
    #[serde(flatten)]
    repo: Repo,
    archived: bool,
    #[serde(default)]
    disabled: bool,
    visibility: Option<String>,
    permissions: Option<Permissions>,
}

impl Metadata {
    fn verify(&self, full_name: &str) -> Result<()> {
        ensure!(
            self.repo.id > 0 && self.full_name.eq_ignore_ascii_case(full_name),
            "GitHub 返回的仓库与发布目标不符，请重新检查"
        );
        ensure!(!self.archived && !self.disabled, "GitHub 仓库已归档或停用");
        if let Some(visibility) = &self.visibility {
            ensure!(
                visibility
                    == if self.repo.private {
                        "private"
                    } else {
                        "public"
                    },
                "仓库可见性不属于支持的公开或私有类型"
            );
        }
        Ok(())
    }
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.to_ascii_lowercase().ends_with(".git")
            && super::github::repo(&format!("https://github.com/a/{name}")).is_some(),
        "仓库名限 1 至 100 个英文字母、数字、点、下划线或连字符，不能是 .、.. 或以 .git 结尾"
    );
    Ok(())
}

fn validate_owner(owner: &str) -> Result<()> {
    ensure!(
        super::github::repo(&format!("https://github.com/{owner}/a")).is_some(),
        "GitHub 账号无效"
    );
    Ok(())
}

pub(super) struct Client {
    http: reqwest::Client,
    base: String,
    login: OnceCell<String>,
}

impl Client {
    pub(super) fn new(token: String) -> Result<Self> {
        let base = "https://api.github.com".to_string();
        #[cfg(test)]
        let base = std::env::var("NONOCLAW_TEST_GITHUB_API_URL").unwrap_or(base);
        Self::build(token, base)
    }

    fn build(token: String, base: String) -> Result<Self> {
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow!("GitHub 登录凭据无效"))?;
        auth.set_sensitive(true);
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, auth);
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/vnd.github+json"),
        );
        let builder = nonoclaw_api::network::builder()
            .user_agent("NonoClaw-VM")
            .default_headers(headers)
            .timeout(Duration::from_secs(20))
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none());
        #[cfg(test)]
        let builder = if base != "https://api.github.com" {
            ensure!(
                base.strip_prefix("http://127.0.0.1:")
                    .and_then(|port| port.parse::<u16>().ok())
                    .is_some(),
                "expected local test server"
            );
            builder.no_proxy()
        } else {
            builder
        };
        Ok(Self {
            http: builder.build()?,
            base,
            login: OnceCell::new(),
        })
    }

    async fn get(&self, path: &str) -> Result<Response> {
        self.http
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .map_err(|_| anyhow!("无法连接 GitHub API，请检查宿主机网络后重试"))
    }

    pub(super) async fn login(&self) -> Result<String> {
        let value = self
            .login
            .get_or_try_init(|| async {
                let user: User = decode(self.get("/user").await?, StatusCode::OK).await?;
                ensure!(user.kind == "User", "首次发布需要 GitHub 个人账号");
                validate_owner(&user.login)?;
                Ok::<_, anyhow::Error>(user.login)
            })
            .await?;
        Ok(value.clone())
    }

    // GitHub also sends 404 when the token cannot read a private repo.
    async fn verify_absence(&self, owner: &str, full_name: &str) -> Result<()> {
        ensure!(
            self.login().await?.eq_ignore_ascii_case(owner),
            "仓库不存在或无权访问。只能在当前 GitHub 个人账号下新建仓库"
        );
        for page in 1..=100 {
            let response = self
                .get(&format!(
                    "/user/repos?affiliation=owner&per_page=100&page={page}"
                ))
                .await?;
            let scope = response
                .headers()
                .get("x-oauth-scopes")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let can_list_private = scope.split(',').any(|s| s.trim() == "repo");
            let more = response
                .headers()
                .get(header::LINK)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.contains("rel=\"next\""));
            let repos: Vec<ListedRepo> = decode(response, StatusCode::OK).await?;
            ensure!(
                can_list_private,
                "无法确认私有仓库是否存在，请使用具备 repo 权限的 GitHub CLI 登录"
            );
            ensure!(
                !repos
                    .iter()
                    .any(|r| r.full_name.eq_ignore_ascii_case(full_name)),
                "GitHub 账号已有同名仓库，请核对仓库访问权限并重新检查"
            );
            if !more && repos.len() < 100 {
                return Ok(());
            }
        }
        bail!("无法完整检查 GitHub 仓库列表，请手动核对仓库")
    }

    pub(super) async fn probe(&self, owner: &str, name: &str) -> Result<State> {
        validate_owner(owner)?;
        validate_name(name)?;
        let full_name = format!("{owner}/{name}");
        let path = format!("/repos/{full_name}");
        let response = self.get(&path).await?;
        if response.status() == StatusCode::NOT_FOUND {
            self.verify_absence(owner, &full_name).await?;
            return Ok(State::Missing);
        }
        let meta: Metadata = decode(response, StatusCode::OK).await?;
        meta.verify(&full_name)?;
        ensure!(
            meta.permissions.is_some_and(|p| p.push),
            "当前 GitHub 账号没有该仓库的推送权限"
        );
        for refs in ["branches", "tags"] {
            let response = self.get(&format!("{path}/{refs}?per_page=1")).await?;
            let items: Vec<serde::de::IgnoredAny> = decode(response, StatusCode::OK).await?;
            if !items.is_empty() {
                return Ok(State::Existing(meta.repo));
            }
        }
        Ok(State::Empty(meta.repo))
    }

    pub(super) async fn create(
        &self,
        owner: &str,
        name: &str,
        description: &str,
        private: bool,
    ) -> Result<Repo> {
        validate_name(name)?;
        ensure!(
            self.login().await?.eq_ignore_ascii_case(owner),
            "GitHub 登录账号与确认的仓库所有者不一致，请重新检查"
        );
        ensure!(
            description.chars().count() <= 350 && !description.chars().any(char::is_control),
            "仓库描述不能包含控制字符，长度最多 350 个字符"
        );
        let response = self
            .http
            .post(format!("{}/user/repos", self.base))
            .json(&json!({
                "name": name, "description": description, "private": private, "auto_init": false
            }))
            .send()
            .await
            .map_err(|_| anyhow!("无法确认 GitHub 仓库创建结果，请重新检查远端"))?;
        let meta: Metadata = decode(response, StatusCode::CREATED).await?;
        meta.verify(&format!("{owner}/{name}"))?;
        ensure!(
            meta.repo.private == private,
            "GitHub 仓库可见性与确认值不符，已停止推送"
        );
        Ok(meta.repo)
    }
}

async fn decode<T: DeserializeOwned>(mut response: Response, expected: StatusCode) -> Result<T> {
    let status = response.status();
    if status != expected {
        let reason = match status {
            StatusCode::UNAUTHORIZED => "登录已失效，请在宿主机重新登录 GitHub",
            StatusCode::FORBIDDEN => "访问被拒绝，请检查账号权限和请求限制",
            StatusCode::UNPROCESSABLE_ENTITY => "仓库名可能已被占用或参数无效，请重新检查",
            code if code.is_redirection() => "仓库地址已更改，请重新核对 origin",
            _ => "无法确认仓库状态，请重新检查",
        };
        bail!("GitHub API（HTTP {}）{reason}", status.as_u16());
    }
    let mut data = Vec::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("读取 GitHub 响应失败，请重试"))?
    {
        ensure!(
            data.len() + bytes.len() <= 4 * 1024 * 1024,
            "GitHub 响应过大"
        );
        data.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&data).map_err(|_| anyhow!("GitHub 响应异常，无法确认仓库状态"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::{HeaderMap, Uri},
        routing::get,
        Json, Router,
    };
    use serde_json::Value;
    use tokio::net::TcpListener;

    #[tokio::test]
    #[ignore = "Requires gh login and NONOCLAW_TEST_OWNED_REPO naming one existing nonempty personal repo"]
    async fn probe_live_github_read_only() -> Result<()> {
        let name = std::env::var("NONOCLAW_TEST_OWNED_REPO")?;
        ensure!(std::env::var_os("NONOCLAW_TEST_GITHUB_API_URL").is_none());
        let output = tokio::process::Command::new("gh")
            .args(["auth", "token", "--hostname", "github.com"])
            .output()
            .await?;
        ensure!(output.status.success(), "gh login unavailable");
        let token = std::str::from_utf8(&output.stdout)?.trim().to_owned();
        let client = Client::new(token)?;
        let owner = client.login().await?;
        ensure!(matches!(
            client.probe(&owner, &name).await?,
            State::Existing(_)
        ));
        let absent = format!("nc-probe-{}", uuid::Uuid::new_v4());
        ensure!(client.probe(&owner, &absent).await? == State::Missing);
        Ok(())
    }

    async fn mock(router: Router) -> Client {
        let app = router.route(
            "/user",
            get(|| async { Json(json!({"login":"me", "type":"User"})) }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Client::build("test-token".into(), base).unwrap()
    }

    fn metadata() -> Value {
        json!({"id":14, "full_name":"Me/Test", "private":true, "archived":false, "permissions":{"push":true}})
    }

    #[tokio::test]
    async fn missing_requires_account_scope_and_all_pages() {
        let client = mock(Router::new().route(
            "/user/repos",
            get(|uri: Uri| async move {
                let last = uri.query().unwrap().contains("page=2");
                let page = if last {
                    vec![json!({"full_name":"Me/Hidden"})]
                } else {
                    vec![json!({"full_name":"Me/First"}); 100]
                };
                ([("X-OAuth-Scopes", "read:org, repo")], Json(page))
            }),
        ))
        .await;
        assert_eq!(client.probe("Me", "new").await.unwrap(), State::Missing);
        assert!(client.probe("Me", "hidden").await.is_err());
        assert!(client.probe("other", "new").await.is_err());

        let no_scope = mock(Router::new().route(
            "/user/repos",
            get(|| async { ([("X-OAuth-Scopes", "public_repo")], Json(json!([]))) }),
        ))
        .await;
        assert!(no_scope.probe("me", "new").await.is_err());
    }

    #[tokio::test]
    async fn both_branch_and_tag_lists_must_be_empty() {
        let expected = Repo {
            id: 14,
            private: true,
        };
        for (branches, tags, state) in [
            (json!([]), json!([]), State::Empty(expected)),
            (
                json!([{"name":"main"}]),
                json!([]),
                State::Existing(expected),
            ),
            (json!([]), json!([{"name":"v1"}]), State::Existing(expected)),
        ] {
            let client = mock(
                Router::new()
                    .route("/repos/me/Test", get(|| async { Json(metadata()) }))
                    .route(
                        "/repos/me/Test/branches",
                        get(move || async move { Json(branches) }),
                    )
                    .route(
                        "/repos/me/Test/tags",
                        get(move || async move { Json(tags) }),
                    ),
            )
            .await;
            assert_eq!(client.probe("me", "Test").await.unwrap(), state);
        }
    }

    #[tokio::test]
    async fn never_infer_absence_from_errors_or_bad_metadata() {
        for (code, body) in [
            (StatusCode::UNAUTHORIZED, json!({"error":"test-token"})),
            (StatusCode::FORBIDDEN, json!({"error":"test-token"})),
            (StatusCode::BAD_GATEWAY, json!({"error":"test-token"})),
            (StatusCode::TEMPORARY_REDIRECT, json!({})),
            (StatusCode::OK, json!({"error":"test-token"})),
        ] {
            let client = mock(Router::new().route(
                "/repos/me/Test",
                get(move || async move { (code, [("location", "/user")], Json(body)) }),
            ))
            .await;
            let error = client.probe("me", "Test").await.unwrap_err().to_string();
            assert!(!error.contains("test-token"));
        }
        for (field, value) in [
            ("archived", json!(true)),
            ("disabled", json!(true)),
            ("visibility", json!("public")),
            ("permissions", json!({"push":false})),
            ("full_name", json!("Other/Test")),
        ] {
            let mut info = metadata();
            info[field] = value;
            let client = mock(
                Router::new()
                    .route("/repos/me/Test", get(move || async move { Json(info) }))
                    .route(
                        "/repos/me/Test/branches",
                        get(|| async { Json(json!([{}])) }),
                    ),
            )
            .await;
            assert!(client.probe("me", "Test").await.is_err());
        }
    }

    #[tokio::test]
    async fn creates_only_an_empty_personal_repo_with_confirmed_visibility() {
        use axum::routing::post;
        let create = post(
            |headers: HeaderMap, Json(request): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer test-token");
                assert_eq!(
                    request,
                    json!({"name":"Test","description":"sample","private":true,"auto_init":false})
                );
                let mut info = metadata();
                info.as_object_mut().unwrap().remove("permissions");
                (StatusCode::CREATED, Json(info))
            },
        );
        let client = mock(Router::new().route("/user/repos", create)).await;
        let created = client.create("me", "Test", "sample", true).await.unwrap();
        assert_eq!(
            created,
            Repo {
                id: 14,
                private: true
            }
        );
        assert!(client
            .create("other", "Test", "sample", true)
            .await
            .is_err());
        for name in [
            "",
            "..",
            "a/b",
            "x?y",
            "a.git",
            "a\n",
            "a#b",
            &"x".repeat(101),
        ] {
            assert!(validate_name(name).is_err());
        }
        let mismatch = mock(Router::new().route(
            "/user/repos",
            post(|| async { (StatusCode::CREATED, Json(metadata())) }),
        ))
        .await;
        assert!(mismatch
            .create("me", "Test", "sample", false)
            .await
            .is_err());
        assert!(mismatch.create("me", "Other", "", true).await.is_err());
    }
}
