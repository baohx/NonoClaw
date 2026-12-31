//! GitHub App credentials for one installation and repository on the backend.
use anyhow::{anyhow, ensure, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use chrono::{DateTime, Utc};
use nonoclaw_api::network::RoutedClient;
use reqwest::StatusCode;
use ring::{
    rand::SystemRandom,
    signature::{RsaKeyPair, RSA_PKCS1_SHA256},
};
use rustix::fs::OFlags;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};
use tokio::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Scope {
    Read,
    Push,
    PullRead,
}

impl Scope {
    fn permissions(self) -> Value {
        match self {
            Self::Read => json!({"contents":"read"}),
            Self::Push => json!({"contents":"write"}),
            Self::PullRead => json!({"pull_requests":"read"}),
        }
    }
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}

#[derive(Deserialize)]
struct InstallationToken {
    token: String,
    expires_at: DateTime<Utc>,
    permissions: Value,
    repository_selection: Option<String>,
    repositories: Vec<Repository>,
}

impl InstallationToken {
    fn validate(&self, repo: &str, scope: Scope) -> Result<()> {
        ensure!(
            matches!(
                self.repository_selection.as_deref(),
                None | Some("selected")
            ) && self.repositories.len() == 1
                && self.repositories[0].full_name.eq_ignore_ascii_case(repo),
            "GitHub App 授权仓库与项目不一致"
        );
        let mut expected = scope.permissions();
        if self.permissions["metadata"] == "read" {
            expected["metadata"] = json!("read");
        }
        ensure!(self.permissions == expected, "GitHub App 授权权限不匹配");
        ensure!(
            self.expires_at > Utc::now()
                && !self.token.is_empty()
                && self.token.bytes().all(|b| b.is_ascii_graphic()),
            "GitHub App 授权已过期或无效"
        );
        Ok(())
    }
}

pub(super) struct App {
    app_id: u64,
    endpoint: String,
    repository: String,
    signer: RsaKeyPair,
    http: RoutedClient,
    tokens: Mutex<HashMap<Scope, InstallationToken>>,
}

fn read_key(path: &Path) -> Result<RsaKeyPair> {
    let file = File::options()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .map_err(|_| anyhow!("无法打开 GitHub App 私钥，请检查路径和权限"))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && matches!(meta.mode() & 0o7777, 0o400 | 0o600),
        "GitHub App 私钥必须是权限为 0400 或 0600 的普通文件"
    );
    let mut pem = String::new();
    file.take(32769).read_to_string(&mut pem)?;
    let invalid = || anyhow!("GitHub App 需要未加密的 RSA PEM 私钥");
    ensure!(pem.len() <= 32768, "GitHub App 私钥文件过大");
    let mut lines = pem.trim().lines();
    let pkcs8 = match (lines.next(), lines.next_back()) {
        (Some("-----BEGIN PRIVATE KEY-----"), Some("-----END PRIVATE KEY-----")) => true,
        (Some("-----BEGIN RSA PRIVATE KEY-----"), Some("-----END RSA PRIVATE KEY-----")) => false,
        _ => return Err(invalid()),
    };
    let der = STANDARD
        .decode(lines.collect::<String>())
        .map_err(|_| invalid())?;
    if pkcs8 {
        RsaKeyPair::from_pkcs8(&der)
    } else {
        RsaKeyPair::from_der(&der)
    }
    .map_err(|_| invalid())
}

impl App {
    pub(super) fn new(
        app_id: u64,
        installation_id: u64,
        key: &Path,
        repository: &str,
    ) -> Result<Self> {
        ensure!(
            app_id > 0 && installation_id > 0,
            "无效的 GitHub App ID 或安装 ID"
        );
        ensure!(
            repository
                .split_once('/')
                .is_some_and(|(owner, name)| !owner.is_empty()
                    && !name.is_empty()
                    && !name.contains('/')),
            "GitHub App 仓库应为 owner/repo"
        );
        let http = RoutedClient::new(|b| {
            b.redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(15))
                .user_agent("NonoClaw-VM")
        });
        Ok(Self {
            app_id,
            endpoint: format!(
                "https://api.github.com/app/installations/{installation_id}/access_tokens"
            ),
            repository: repository.to_owned(),
            signer: read_key(key)?,
            http,
            tokens: Mutex::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn for_test(
        app_id: u64,
        installation_id: u64,
        key: &Path,
        repository: &str,
        api_base: &str,
    ) -> Result<Self> {
        let mut app = Self::new(app_id, installation_id, key, repository)?;
        let url = reqwest::Url::parse(api_base)?;
        ensure!(url.host_str() == Some("127.0.0.1"), "expected loopback API");
        app.endpoint =
            app.endpoint
                .replacen("https://api.github.com", api_base.trim_end_matches('/'), 1);
        app.http = RoutedClient::new(|b| {
            b.redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(Duration::from_secs(15))
        });
        Ok(app)
    }

    fn jwt(&self) -> Result<String> {
        let now = Utc::now().timestamp();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = json!({"iat":now-60,"exp":now+480,"iss": self.app_id});
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        let message = format!("{header}.{payload}");
        let mut signature = vec![0; self.signer.public().modulus_len()];
        self.signer
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                message.as_bytes(),
                &mut signature,
            )
            .map_err(|_| anyhow!("GitHub App 签名失败"))?;
        Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }

    async fn mint(&self, scope: Scope) -> Result<InstallationToken> {
        let name = self.repository.split_once('/').unwrap().1;
        let response = self
            .http
            .current()
            .post(&self.endpoint)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10")
            .bearer_auth(self.jwt()?)
            .json(&json!({"repositories":[name],"permissions":scope.permissions()}))
            .send()
            .await
            .map_err(|_| anyhow!("无法连接 GitHub App 授权服务"))?;
        ensure!(
            response.status() == StatusCode::CREATED,
            "GitHub App 授权失败（HTTP {}），请检查安装 ID、仓库和权限",
            response.status().as_u16()
        );
        let result = response
            .json::<InstallationToken>()
            .await
            .map_err(|_| anyhow!("GitHub App 授权响应格式异常"))?;
        result.validate(&self.repository, scope)?;
        Ok(result)
    }

    pub(super) async fn token(&self, scope: Scope) -> Result<String> {
        let mut cache = self.tokens.lock().await;
        if let Some(entry) = cache.get(&scope) {
            if entry.expires_at.timestamp() > Utc::now().timestamp() + 300 {
                return Ok(entry.token.clone());
            }
        }
        let entry = self.mint(scope).await?;
        let token = entry.token.clone();
        cache.insert(scope, entry);
        Ok(token)
    }

    pub(super) async fn invalidate(&self, scope: Scope, token: &str) {
        let mut cache = self.tokens.lock().await;
        if cache.get(&scope).is_some_and(|entry| entry.token == token) {
            cache.remove(&scope);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::post, Json, Router};
    use ring::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
        process::Command,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };

    fn fixture() -> Value {
        json!({
            "token":"test-installation-token",
            "expires_at":Utc::now() + chrono::Duration::hours(1),
            "repository_selection":"selected",
            "repositories":[{"full_name":"Owner/Project"}],
            "permissions":{"contents":"read", "metadata":"read"}
        })
    }

    #[test]
    fn optional_selection_still_requires_one_exact_repository() {
        let mut response = fixture();
        response
            .as_object_mut()
            .unwrap()
            .remove("repository_selection");
        let validate = |response: Value| {
            serde_json::from_value::<InstallationToken>(response)
                .unwrap()
                .validate("owner/project", Scope::Read)
        };
        validate(response.clone()).unwrap();
        response["repositories"] = json!([]);
        assert!(validate(response).is_err());
    }

    #[test]
    fn pull_operations_have_separate_permissions() {
        assert_eq!(
            Scope::PullRead.permissions(),
            json!({"pull_requests":"read"})
        );
    }

    #[test]
    fn refuses_broader_grants_wrong_owner_or_expiry() {
        for (key, value) in [
            ("repository_selection", json!("all")),
            ("permissions", json!({"contents":"write"})),
            ("permissions", json!({"contents":"read","issues":"read"})),
            ("repositories", json!([{"full_name":"Else/Project"}])),
            (
                "repositories",
                json!([{"full_name":"Owner/Project"},{"full_name":"Owner/Extra"}]),
            ),
            (
                "expires_at",
                json!(Utc::now() - chrono::Duration::seconds(1)),
            ),
            ("token", json!("")),
        ] {
            let mut response = fixture();
            response[key] = value;
            let token = serde_json::from_value::<InstallationToken>(response).unwrap();
            assert!(
                token.validate("owner/project", Scope::Read).is_err(),
                "{key}"
            );
        }
    }

    #[tokio::test]
    async fn signed_exchange_separates_permissions_and_renews_once() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.pem");
        let key = Command::new("openssl")
            .args(["genrsa", "2048"])
            .output()
            .unwrap();
        assert!(key.status.success());
        fs::write(&path, key.stdout).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_key(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        let link = tmp.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(read_key(&link).is_err());
        let public = read_key(&path).unwrap().public().as_ref().to_owned();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = App::for_test(42, 17, &path, "owner/project", &endpoint).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let router = Router::new().route(
            "/app/installations/17/access_tokens",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let public = public.clone();
                let calls = calls.clone();
                async move {
                    let auth = headers["authorization"]
                        .to_str()
                        .unwrap()
                        .strip_prefix("Bearer ")
                        .unwrap();
                    let (message, sig) = auth.rsplit_once('.').unwrap();
                    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public)
                        .verify(message.as_bytes(), &URL_SAFE_NO_PAD.decode(sig).unwrap())
                        .unwrap();
                    let decode = |part: &str| {
                        serde_json::from_slice::<Value>(&URL_SAFE_NO_PAD.decode(part).unwrap())
                            .unwrap()
                    };
                    let (header, payload) = message.split_once('.').unwrap();
                    assert_eq!(decode(header)["alg"], "RS256");
                    let claims = decode(payload);
                    assert_eq!(claims["iss"], 42);
                    let now = Utc::now().timestamp();
                    assert!(claims["iat"].as_i64().unwrap() <= now - 60);
                    assert!((now..=now + 600).contains(&claims["exp"].as_i64().unwrap()));
                    assert_eq!(body["repositories"], json!(["project"]));
                    let index = calls.fetch_add(1, Ordering::SeqCst);
                    let mut response = fixture();
                    let permission = if index == 1 { "write" } else { "read" };
                    assert_eq!(body["permissions"], json!({"contents":permission}));
                    response["permissions"]["contents"] = json!(permission);
                    response["token"] = json!(format!("token-{index}"));
                    (StatusCode::CREATED, Json(response))
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (a, b) = tokio::join!(app.token(Scope::Read), app.token(Scope::Read));
        assert_eq!(a.unwrap(), "token-0");
        assert_eq!(b.unwrap(), "token-0");
        assert_eq!(app.token(Scope::Push).await.unwrap(), "token-1");
        app.tokens
            .lock()
            .await
            .get_mut(&Scope::Read)
            .unwrap()
            .expires_at = Utc::now() + chrono::Duration::seconds(120);
        assert_eq!(app.token(Scope::Read).await.unwrap(), "token-2");
        app.invalidate(Scope::Read, "token-0").await;
        assert_eq!(app.token(Scope::Read).await.unwrap(), "token-2");
        app.invalidate(Scope::Read, "token-2").await;
        assert_eq!(app.token(Scope::Read).await.unwrap(), "token-3");
        assert_eq!(app.token(Scope::Push).await.unwrap(), "token-1");
        assert_eq!(count.load(Ordering::SeqCst), 4);
        task.abort();
    }
}
