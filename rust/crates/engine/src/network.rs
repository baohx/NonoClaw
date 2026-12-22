//! One network policy per process. Only trusted settings can change the
//! egress of other projects, including when a project writes its own config.
use crate::settings::nonoclaw_config_dir;
use nonoclaw_api::network::{set_route, Route};
use reqwest::Url;
use serde::Serialize;
use std::{path::PathBuf, sync::LazyLock, time::Duration};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProxyStatus {
    pub mode: String,
    pub active: bool,
    pub probe: String,
    pub endpoint: Option<String>,
    pub message: String,
}

impl ProxyStatus {
    pub fn pending() -> Self {
        Self {
            mode: "auto".into(),
            active: false,
            probe: "none".into(),
            endpoint: None,
            message: "等待网络检测".into(),
        }
    }
}

static STATUS: LazyLock<tokio::sync::watch::Sender<ProxyStatus>> =
    LazyLock::new(|| tokio::sync::watch::channel(ProxyStatus::pending()).0);

pub fn current_proxy_status() -> ProxyStatus {
    STATUS.borrow().clone()
}

pub fn proxy_updates() -> tokio::sync::watch::Receiver<ProxyStatus> {
    STATUS.subscribe()
}

#[derive(Clone, PartialEq)]
struct Policy {
    mode: String,
    address: Option<String>,
    target: Url,
}

fn clean_target(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || url.host_str()? == "localhost"
        || url
            .host_str()?
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
    {
        return None;
    }
    Url::parse(&url.origin().ascii_serialization()).ok()
}

impl Policy {
    fn read(files: &[PathBuf], inherited: Option<&str>) -> Option<Self> {
        let mut settings = serde_json::Map::new();
        for path in files {
            let raw = match std::fs::read(path) {
                Ok(raw) => raw,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            let mut layer: serde_json::Map<String, serde_json::Value> =
                serde_json::from_slice(&raw).ok()?;
            for key in ["proxy", "proxyMode", "models"] {
                if let Some(value) = layer.remove(key) {
                    settings.insert(key.to_owned(), value);
                }
            }
        }
        let models = settings
            .get("models")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let target = models
            .iter()
            .filter(|m| m["default"] == true)
            .chain(models)
            .find_map(|m| clean_target(m["baseUrl"].as_str()?))
            .unwrap_or_else(|| Url::parse(nonoclaw_api::DEFAULT_BASE_URL).unwrap());
        let mode = settings
            .get("proxyMode")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .trim()
            .to_ascii_lowercase();
        let address = settings
            .get("proxy")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| inherited.map(str::to_owned));
        Some(Self {
            mode,
            address,
            target,
        })
    }

    async fn decide(&self) -> (Route, ProxyStatus) {
        let mut info = ProxyStatus::pending();
        let forced = self.mode == "on";
        if self.mode == "off" {
            info.mode = "off".into();
            info.probe = "skipped".into();
            info.message = "已关闭显式代理，使用直连".into();
            return (Route::Direct, info);
        }
        if forced {
            info.mode = "on".into();
        }
        let Some(raw) = &self.address else {
            if !forced {
                info.message = "未配置代理，使用直连".into();
                return (Route::Direct, info);
            }
            return invalid(info, forced);
        };
        let Ok(url) = Url::parse(raw) else {
            return invalid(info, forced);
        };
        if !matches!(
            url.scheme(),
            "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
        ) || url.host_str().is_none()
            || url.port_or_known_default().unwrap_or(0) == 0
            || reqwest::Proxy::all(url.clone()).is_err()
        {
            return invalid(info, forced);
        }
        info.endpoint = Some(format!(
            "{}:{}",
            url.host_str().unwrap(),
            url.port_or_known_default().unwrap()
        ));
        let healthy = check(&url, &self.target).await;
        info.probe = if healthy { "ok" } else { "failed" }.into();
        info.active = forced || healthy;
        info.message = match (forced, healthy) {
            (_, true) => "代理可用，新请求通过代理",
            (true, false) => "代理探测失败，强制代理模式禁止直连",
            (false, false) => "代理探测失败，已切换直连，恢复后自动使用代理",
        }
        .into();
        (
            if info.active {
                Route::Proxy(url)
            } else {
                Route::Direct
            },
            info,
        )
    }
}

fn invalid(mut status: ProxyStatus, forced: bool) -> (Route, ProxyStatus) {
    status.probe = "invalid".into();
    status.message = if forced {
        "代理地址缺失或无效，强制模式禁止直连"
    } else {
        "代理地址无效，已使用直连"
    }
    .into();
    (
        if forced {
            Route::Blocked
        } else {
            Route::Direct
        },
        status,
    )
}

// Only a credential-free HEAD to the origin. Never send a prompt or follow
// redirects. A provider may require a key (401) or reject HEAD (405).
async fn check(proxy: &Url, target: &Url) -> bool {
    let Ok(proxy) = reqwest::Proxy::all(proxy.clone()) else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .proxy(proxy)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(4))
        .build()
    else {
        return false;
    };
    client
        .head(target.clone())
        .send()
        .await
        .is_ok_and(|r| !r.status().is_server_error() && r.status().as_u16() != 407)
}

fn publish(route: Route, status: ProxyStatus) {
    set_route(route);
    if *STATUS.borrow() != status {
        tracing::info!(mode=%status.mode,active=status.active,probe=%status.probe,"{}",status.message);
        STATUS.send_replace(status);
    }
}

pub async fn start_proxy_monitor(explicit: Option<PathBuf>) {
    let files: Vec<_> = nonoclaw_config_dir()
        .map(|d| d.join("settings.json"))
        .into_iter()
        .chain(explicit)
        .collect();
    // Freeze inherited settings before any project can populate process env.
    let inherited = [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .into_iter()
    .find_map(|key| std::env::var(key).ok().filter(|s| !s.trim().is_empty()));
    let mut policy = Policy::read(&files, inherited.as_deref());
    let mut next = tokio::time::Instant::now();
    if let Some(p) = &policy {
        let (route, status) = p.decide().await;
        publish(route, status);
        next = tokio::time::Instant::now()
            + Duration::from_secs(if current_proxy_status().probe == "failed" {
                4
            } else {
                15
            });
    } else {
        publish(
            Route::Blocked,
            ProxyStatus {
                probe: "invalid".into(),
                message: "无法读取代理配置，等待有效设置".into(),
                ..ProxyStatus::pending()
            },
        );
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(p) = Policy::read(&files, inherited.as_deref()) else {
                continue;
            };
            let changed = policy.as_ref() != Some(&p);
            let status = current_proxy_status();
            if !changed && (p.mode == "off" || p.address.is_none() || status.probe == "invalid") {
                continue;
            }
            if !changed && tokio::time::Instant::now() < next {
                // Detect a stopped local proxy without waiting for another TLS probe.
                if status.probe != "ok"
                    || !status.endpoint.as_ref().is_some_and(|e| {
                        e.starts_with("127.")
                            || e.starts_with("[::1]:")
                            || e.starts_with("localhost:")
                    })
                {
                    continue;
                }
                if matches!(
                    tokio::time::timeout(
                        Duration::from_millis(400),
                        tokio::net::TcpStream::connect(status.endpoint.as_ref().unwrap())
                    )
                    .await,
                    Ok(Ok(_))
                ) {
                    continue;
                }
            }
            let (route, status) = p.decide().await;
            next = tokio::time::Instant::now()
                + Duration::from_secs(if status.probe == "failed" { 4 } else { 15 });
            publish(route, status);
            policy = Some(p);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn probes_strip_secrets_and_skip_local_models() {
        assert_eq!(
            clean_target("https://key:secret@example.com:8443/v1?token=hidden")
                .unwrap()
                .as_str(),
            "https://example.com:8443/"
        );
        for url in [
            "http://example.org",
            "https://127.0.0.1",
            "https://[::1]",
            "https://localhost",
        ] {
            assert!(clean_target(url).is_none());
        }
    }

    #[tokio::test]
    async fn forced_and_disabled_routes() {
        let mut p = Policy {
            mode: "on".into(),
            address: None,
            target: "https://example.org".parse().unwrap(),
        };
        assert!(matches!(p.decide().await.0, Route::Blocked));
        p.address = Some("http://user:secret@127.0.0.1:0".into());
        assert!(matches!(p.decide().await.0, Route::Blocked));
        p.mode = "off".into();
        assert!(matches!(p.decide().await.0, Route::Direct));
    }

    #[tokio::test]
    async fn live_port_must_forward_and_can_recover() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut p = Policy {
            mode: "auto".into(),
            address: Some(format!(
                "http://user:secret@{}",
                listener.local_addr().unwrap()
            )),
            target: "http://provider.invalid/".parse().unwrap(),
        };
        let mock = tokio::spawn(async move {
            for code in [401, 502, 502, 405] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 2048];
                let n = socket.read(&mut buf).await.unwrap();
                assert!(buf[..n].starts_with(b"HEAD "));
                socket.write_all(format!("HTTP/1.1 {code} test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            }
        });
        let (route, status) = p.decide().await;
        assert!(matches!(route, Route::Proxy(_)));
        assert!(!format!("{status:?}").contains("secret"));
        assert!(matches!(p.decide().await.0, Route::Direct));
        p.mode = "on".into();
        let (route, status) = p.decide().await;
        assert!(matches!(route, Route::Proxy(_)) && status.probe == "failed");
        p.mode = "auto".into();
        assert!(matches!(p.decide().await.0, Route::Proxy(_)));
        mock.await.unwrap();
        assert!(matches!(p.decide().await.0, Route::Direct));
    }
}
