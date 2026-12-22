//! Static frontend, PWA, and tunnel service.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' https://cdn.jsdelivr.net; script-src-attr 'none'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com https://cdn.jsdelivr.net; font-src 'self' data: https://fonts.gstatic.com; img-src 'self' data: blob: https:; connect-src 'self' ws: wss:; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-src 'none'; frame-ancestors 'none'";

// The selected project can itself contain a web app. Never serve that app
// (or a sibling project's bundle) on the backend's authenticated origin.
fn bundled_frontend(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let parent = dir.parent()?;
    if dir.ends_with("bin") && parent.ends_with("nonoclaw") {
        return Some(parent.join("frontend/dist"));
    }
    if parent.ends_with("rust/target") {
        return Some(parent.parent()?.parent()?.join("frontend/dist"));
    }
    Some(dir.join("frontend/dist"))
}

pub(super) fn frontend_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(data) = std::env::var_os("NONOCLAW_DATA_DIR") {
        candidates.push(PathBuf::from(data).join("frontend/dist"));
    }
    if let Some(path) = std::env::current_exe()
        .ok()
        .and_then(|exe| bundled_frontend(&exe))
    {
        candidates.push(path);
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        candidates.push(PathBuf::from(data).join("nonoclaw/frontend/dist"));
    }
    if let Some(home) = nonoclaw_core::home_dir() {
        candidates.push(home.join(".local/share/nonoclaw/frontend/dist"));
        candidates.push(home.join(".nonoclaw/frontend/dist"));
    }
    candidates.into_iter().find(|path| {
        let found = path.join("index.html").is_file();
        if found {
            tracing::info!(path = %path.display(), "serving frontend");
        }
        found
    })
}

pub(super) async fn index(index_path: PathBuf) -> Response {
    match tokio::fs::read(index_path).await {
        Ok(content) => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/html; charset=utf-8")
            .header("content-security-policy", CONTENT_SECURITY_POLICY)
            .header("x-content-type-options", "nosniff")
            .header("x-frame-options", "DENY")
            .header("referrer-policy", "no-referrer")
            // index.html references hashed assets; serving a stale copy keeps
            // the whole old bundle alive. Always revalidate.
            .header("cache-control", "no-cache")
            .body(Body::from(content))
            .expect("static response is valid"),
        Err(_) => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("index.html not found"))
            .expect("static response is valid"),
    }
}

pub(super) async fn serve_manifest() -> impl IntoResponse {
    let icon = "data:image/svg+xml;charset=utf-8,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 192 192'%3E%3Crect width='192' height='192' rx='38' fill='%23070a0f'/%3E%3Ctext x='96' y='124' font-family='serif' font-size='88' font-style='italic' fill='%235eead4' text-anchor='middle'%3ENC%3C/text%3E%3C/svg%3E";
    let body = serde_json::json!({
        "name": "NonoClaw",
        "short_name": "NonoClaw",
        "start_url": "/",
        "display": "standalone",
        "background_color": "#070a0f",
        "theme_color": "#5eead4",
        "icons": [
            { "src": icon, "sizes": "192x192", "type": "image/svg+xml" },
            { "src": icon, "sizes": "512x512", "type": "image/svg+xml" }
        ]
    })
    .to_string();
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/manifest+json")
        .body(Body::from(body))
        .expect("static response is valid")
}

pub(super) async fn serve_sw() -> impl IntoResponse {
    let body = r#"const C="nc-v3";self.addEventListener("install",e=>{e.waitUntil(self.skipWaiting())});self.addEventListener("activate",e=>{e.waitUntil((async()=>{await self.clients.claim();const keys=await caches.keys();for(const k of keys){if(k!==C)await caches.delete(k)}})())});self.addEventListener("fetch",e=>{const u=new URL(e.request.url);if(u.pathname.startsWith("/assets/")){e.respondWith(caches.open(C).then(c=>c.match(e.request).then(r=>r||fetch(e.request).then(res=>{c.put(e.request,res.clone());return res}))))}});
// Only /assets/ is intercepted (its sole responsibility: hashed-bundle
// caching). Everything else — especially API POSTs with large multipart
// bodies — must bypass respondWith: routing a request body through the SW
// process is a known Chromium failure source (TypeError: Failed to fetch)."#;
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/javascript")
        // Service workers must be revalidated every load, otherwise the
        // browser keeps serving a stale SW (and its cached assets) forever.
        .header("cache-control", "no-cache")
        .body(Body::from(body))
        .expect("static response is valid")
}

pub(super) async fn spawn_tunnel(local_addr: &str) -> Option<String> {
    let port = local_addr.rsplit(':').next()?;
    let target = format!("http://127.0.0.1:{port}");
    tracing::info!(%target, %local_addr, "spawning cloudflared tunnel");
    // --protocol http2: force TCP-only edge registration. Behind transparent
    // proxies that hijack UDP (v2rayA etc.), cloudflared's default QUIC path
    // registers HA connections but the quick-tunnel hostname is never
    // published at the edge — every QR code scans to NXDOMAIN. HTTP/2 keeps
    // registration and hostname publishing on the same TCP connection.
    //
    // --config <empty>: opt out of ~/.cloudflared/config.yml. cloudflared
    // merges the default config on every start; if it declares an `ingress:`
    // table (e.g. a named tunnel for another service), its catch-all rule
    // OVERRIDES --url and serves http_status:404 for every request — the
    // quick-tunnel URL resolves and tunnels fine but every page 404s.
    let mut child = match tokio::process::Command::new("cloudflared")
        .args(&tunnel_args(&target, stage_isolated_config().as_deref()))
        .stderr(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            tracing::warn!(%error, "cloudflared not found in PATH");
            return None;
        }
    };
    let stderr = child.stderr.take()?;
    let mut reader = tokio::io::BufReader::new(stderr);
    use tokio::io::AsyncBufReadExt;
    let mut line = String::new();
    let found = loop {
        line.clear();
        match tokio::time::timeout(
            std::time::Duration::from_secs(12),
            reader.read_line(&mut line),
        )
        .await
        {
            Ok(Ok(0)) | Ok(Err(_)) => break None,
            Err(_) => {
                tracing::warn!("timed out waiting for cloudflared URL");
                break None;
            }
            Ok(Ok(_)) => {
                if let Some(position) = line.find("https://") {
                    let url = line[position..]
                        .split_whitespace()
                        .next()
                        .unwrap_or(&line[position..])
                        .trim_end_matches(['.', '|', ' ']);
                    if url.contains("trycloudflare.com") {
                        break Some(url.to_string());
                    }
                }
            }
        }
    };
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut reader.into_inner(), &mut tokio::io::sink()).await;
        let _ = child.wait().await;
    });
    if found.is_some() {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
    found
}

/// Build cloudflared CLI args, routing through an isolated config when
/// available so the user's ~/.cloudflared/config.yml cannot override --url.
fn tunnel_args(target: &str, isolated_config: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "tunnel".into(),
        "--no-autoupdate".into(),
        "--protocol".into(),
        "http2".into(),
    ];
    if let Some(path) = isolated_config {
        args.push("--config".into());
        args.push(path.into());
    }
    args.push("--url".into());
    args.push(target.into());
    args
}

/// Write a minimal throwaway config for the quick tunnel. Falls back to
/// cloudflared's default config lookup (None) if a temp file is unavailable —
/// same behavior as before this isolation existed.
fn stage_isolated_config() -> Option<String> {
    let mut file = tempfile::NamedTempFile::new().ok()?;
    std::io::Write::write_all(&mut file, b"no-autoupdate: true\n").ok()?;
    file.into_temp_path()
        .keep()
        .ok()
        .map(|p| p.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontend_is_relative_to_the_distribution_not_the_selected_project() {
        for (exe, root) in [
            ("resources/nonoclaw/bin/nonoclaw", "resources/nonoclaw"),
            ("src/rust/target/debug/nonoclaw", "src"),
            ("src/rust/target/release/nonoclaw", "src"),
            ("portable/nonoclaw.exe", "portable"),
        ] {
            assert_eq!(
                bundled_frontend(Path::new(exe)),
                Some(Path::new(root).join("frontend/dist"))
            );
        }
    }

    #[test]
    fn tunnel_args_routes_through_isolated_config_when_available() {
        let with = tunnel_args("http://127.0.0.1:8765", Some("/tmp/nc-isolated.yml"));
        assert_eq!(
            with,
            vec![
                "tunnel",
                "--no-autoupdate",
                "--protocol",
                "http2",
                "--config",
                "/tmp/nc-isolated.yml",
                "--url",
                "http://127.0.0.1:8765",
            ]
        );
        // Without an isolated config the flag set must stay minimal — no
        // dangling --config pointing at nothing.
        let without = tunnel_args("http://127.0.0.1:8765", None);
        assert!(!without.contains(&"--config".to_string()));
        assert_eq!(without.last().unwrap(), "http://127.0.0.1:8765");
    }

    #[test]
    fn stage_isolated_config_writes_usable_file_and_cleans_up() {
        let path = stage_isolated_config().expect("temp config should stage");
        let body = std::fs::read_to_string(&path).expect("staged config readable");
        assert_eq!(body, "no-autoupdate: true\n");
        std::fs::remove_file(&path).ok();
    }
}
