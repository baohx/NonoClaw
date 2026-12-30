//! Shared validation and provider classification for Git remotes.
//!
//! URLs are treated as data. Credentials, query strings, fragments, and
//! ambiguous path components are rejected before Git or a transport bridge
//! sees them.
use anyhow::{ensure, Result};
use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Github,
    Gitlab,
    Cursor,
    Generic,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteInfo {
    pub name: String,
    pub url: String,
    pub push_url: String,
    pub provider: String,
    #[serde(default)]
    pub auth: String,
    pub valid: bool,
}

fn host_ok(host: &str) -> bool {
    Regex::new(r"\A[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?\z")
        .unwrap()
        .is_match(host)
        && !host.contains("..")
}

fn path_ok(path: &str) -> bool {
    let path = path.strip_suffix(".git").unwrap_or(path);
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    !parts.is_empty()
        && parts.len() <= 64
        && parts.iter().all(|part| {
            !part.is_empty()
                && *part != "."
                && *part != ".."
                && Regex::new(r"\A[A-Za-z0-9_.~@+-]{1,200}\z")
                    .unwrap()
                    .is_match(part)
        })
}

pub fn validate(url: &str) -> Result<Provider> {
    ensure!(!url.is_empty() && url.len() <= 4096, "远端地址为空或过长");
    ensure!(
        !url.chars().any(|c| c.is_control() || c.is_whitespace()),
        "远端地址不能包含空白或控制字符"
    );
    if let Some(path) = url.strip_prefix("/root/") {
        ensure!(
            path_ok(path) && url.ends_with(".git"),
            "VM 本地远端必须是 /root 下的裸仓库"
        );
        return Ok(Provider::Generic);
    }
    let (host, path) = if let Some(rest) = url.strip_prefix("https://") {
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        ensure!(
            !host.contains('@') && !host.contains(':') && host_ok(host),
            "远端主机名无效"
        );
        ensure!(path_ok(path), "远端仓库路径无效");
        (host, path)
    } else if let Some(rest) = url.strip_prefix("ssh://git@") {
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        ensure!(
            !host.contains('@') && !host.contains(':') && host_ok(host),
            "远端主机名无效"
        );
        ensure!(path_ok(path), "远端仓库路径无效");
        (host, path)
    } else if let Some(rest) = url.strip_prefix("git@") {
        let (host, path) = rest.split_once(':').unwrap_or((rest, ""));
        ensure!(host_ok(host), "远端主机名无效");
        ensure!(path_ok(path), "远端仓库路径无效");
        (host, path)
    } else {
        anyhow::bail!("请使用不含凭据的 HTTPS 或 SSH Git 远端地址")
    };
    let host = host.to_ascii_lowercase();
    ensure!(
        !((host.starts_with("github.com.") || host.ends_with(".github.com"))
            && host != "github.com")
            && !((host.starts_with("gitlab.com.") || host.ends_with(".gitlab.com"))
                && host != "gitlab.com"),
        "远端主机名疑似仿冒官方域名"
    );
    let provider = if host == "github.com" {
        Provider::Github
    } else if host == "gitlab.com" || host.starts_with("gitlab.") {
        Provider::Gitlab
    } else if host == "origin.cursor.com" {
        Provider::Cursor
    } else {
        Provider::Generic
    };
    ensure!(
        !matches!(
            provider,
            Provider::Github | Provider::Gitlab | Provider::Cursor
        ) || path.split('/').count() >= 2,
        "远端仓库路径需要包含命名空间和仓库名"
    );
    Ok(provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_supported_and_self_hosted_remotes() {
        assert_eq!(
            validate("https://github.com/a/repo.git").unwrap(),
            Provider::Github
        );
        assert_eq!(
            validate("git@gitlab.com:team/sub/repo.git").unwrap(),
            Provider::Gitlab
        );
        assert_eq!(
            validate("https://gitlab.example.com/team/repo").unwrap(),
            Provider::Gitlab
        );
        assert_eq!(
            validate("https://origin.cursor.com/user/repo.git").unwrap(),
            Provider::Cursor
        );
        assert_eq!(
            validate("ssh://git@git.example.com/team/repo.git").unwrap(),
            Provider::Generic
        );
    }

    #[test]
    fn rejects_credentials_and_ambiguous_paths() {
        for value in [
            "https://user:secret@github.com/a/repo.git",
            "https://github.com/a/repo?token=x",
            "https://github.com/a/../repo.git",
        ] {
            assert!(validate(value).is_err(), "{value}");
        }
    }
}
