//! `GET /api/vm/screen` + `GET /api/vm/screen/ws?name=…` — in-app VM screen
//! viewer. The listing endpoint reports every VM instance of the active
//! project with the same dual-backend VNC address the `Vm tool` "viewer"
//! action computes. The WS endpoint upgrades after dialing the instance's
//! RFB (VNC) socket and then pumps bytes both directions verbatim: the
//! browser-side noVNC client speaks RFB, this proxy never parses it.
//!
//! Auth matches the main `/ws` route: a valid QR/remote token or the local
//! HttpOnly bootstrap ticket. The VNC servers themselves run without a
//! password (x11vnc `-nopw`), reachable only from the host network, so this
//! proxy is the only remote path in and it is gated like every other
//! control surface.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::{SinkExt, StreamExt};
use nonoclaw_tools::vm::{guest_ip_for, scan_instances, VmBackend, VmState};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::connection::AppState;

/// RFB connect timeout. A running VM answers on :5900 immediately; a stale
/// tap/hostfwd address fails here instead of pinning an upgrade request.
const RFB_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Serialize)]
pub struct VmScreenList {
    pub instances: Vec<VmScreenInstance>,
    pub conflicts: Option<serde_json::Value>,
}

#[derive(Serialize)]
pub struct VmScreenInstance {
    pub name: String,
    pub backend: String,
    pub state: String,
    /// RFB host:port exactly as the `Vm` tool's "viewer" action reports it.
    pub vnc: String,
    /// True only when the proxy can currently reach this instance.
    pub reachable: bool,
}

#[derive(Deserialize)]
pub struct ScreenListQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
pub struct ScreenWsQuery {
    name: String,
    token: Option<String>,
}

/// `GET /api/vm/screen` — list VM instances with their viewer addresses.
pub async fn list_vm_screens(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ScreenListQuery>,
) -> Response {
    if !state.authorized_with_headers(&headers, query.token.as_deref()) {
        return unauthorized();
    }
    let cwd = state.cwd();
    let instances = scan_instances(&cwd)
        .into_iter()
        .map(|inst| VmScreenInstance {
            name: inst.name.clone(),
            backend: backend_label(&inst),
            state: state_label(&inst),
            vnc: vnc_address(&inst),
            reachable: screen_ready(&cwd, &inst),
        })
        .collect();
    let conflicts = if nonoclaw_tools::vm::backend::settings_for(&cwd)
        .workspace_mode
        .as_deref()
        == Some("isolated")
    {
        nonoclaw_tools::vm::sync_conflicts(&cwd)
    } else {
        None
    };
    sensitive_json(VmScreenList {
        instances,
        conflicts,
    })
}

fn screen_ready(cwd: &std::path::Path, inst: &nonoclaw_tools::vm::VmInstance) -> bool {
    inst.state == VmState::Running
        && (!nonoclaw_tools::vm::backend::is_native(cwd)
            || nonoclaw_tools::vm::backend::guest_ready_for_project(cwd, inst))
}

/// `GET /api/vm/screen/ws?name=…` — upgrade to a byte-level RFB tunnel.
///
/// The TCP dial happens BEFORE the WS upgrade so an unreachable instance
/// answers with a normal HTTP status instead of a socket that closes right
/// after handshake.
pub async fn vm_screen_ws(
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    Query(query): Query<ScreenWsQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let auth = state.websocket_authorization(query.token.as_deref(), peer.ip(), &headers);
    if auth.is_none() {
        return unauthorized();
    }
    let name = query.name.trim().to_string();
    if name.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, "missing vm name");
    }
    let cwd = state.cwd();
    let Some(inst) = scan_instances(&cwd).into_iter().find(|i| i.name == name) else {
        return err_response(StatusCode::NOT_FOUND, "no vm instance with that name");
    };
    if !screen_ready(&cwd, &inst) {
        return err_response(StatusCode::CONFLICT, "vm instance is not running");
    }
    let addr = vnc_address(&inst);
    let Ok(tcp) = tokio::time::timeout(RFB_CONNECT_TIMEOUT, TcpStream::connect(&addr)).await else {
        return err_response(
            StatusCode::GATEWAY_TIMEOUT,
            "timed out connecting to vm screen",
        );
    };
    let tcp = match tcp {
        Ok(stream) => stream,
        Err(_) => return err_response(StatusCode::BAD_GATEWAY, "vm screen is not reachable"),
    };
    ws.protocols(["binary"])
        .on_upgrade(move |socket| pump_rfb(socket, tcp))
}

/// Bidirectional byte pump. WS Binary frames carry raw RFB bytes both ways;
/// Ping frames are answered locally; anything else closes both sides.
async fn pump_rfb(socket: WebSocket, mut tcp: TcpStream) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut tcp_buf = vec![0u8; 64 * 1024];

    loop {
        tokio::select! {
            biased;

            ws_frame = ws_rx.next() => {
                match ws_frame {
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        if tcp.write_all(&bytes).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        let _ = ws_tx.send(WsMessage::Pong(payload)).await;
                    }
                    Some(Ok(WsMessage::Pong(_))) => {}
                    Some(Ok(_)) | None => break,
                    Some(Err(_)) => break,
                }
            }

            n = tcp.read(&mut tcp_buf) => {
                match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if ws_tx.send(WsMessage::Binary(tcp_buf[..n].to_vec())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
    let _ = ws_tx.close().await;
    let _ = tcp.shutdown().await;
}

fn vnc_address(inst: &nonoclaw_tools::vm::VmInstance) -> String {
    match inst.backend {
        VmBackend::Firecracker => format!("{}:5900", guest_ip_for(inst.slot)),
        VmBackend::Qemu => format!("127.0.0.1:{}", inst.vnc_port),
    }
}

fn backend_label(inst: &nonoclaw_tools::vm::VmInstance) -> String {
    match inst.backend {
        VmBackend::Firecracker => "firecracker".into(),
        VmBackend::Qemu => "qemu".into(),
    }
}

fn state_label(inst: &nonoclaw_tools::vm::VmInstance) -> String {
    match inst.state {
        VmState::Stopped => "stopped".into(),
        VmState::Starting => "starting".into(),
        VmState::Running => "running".into(),
        VmState::Stopping => "stopping".into(),
    }
}

fn unauthorized() -> Response {
    err_response(StatusCode::UNAUTHORIZED, "invalid or missing auth token")
}

fn err_response(status: StatusCode, message: &'static str) -> Response {
    no_store((status, Json(serde_json::json!({ "error": message }))).into_response())
}

fn sensitive_json(value: impl Serialize) -> Response {
    no_store(Json(value).into_response())
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}
