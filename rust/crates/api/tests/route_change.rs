// Isolated test binary because the active route is process-wide.
use nonoclaw_api::network::{set_route, Route, RoutedClient};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn same_client_switches_without_replaying_posts() {
    // This binary has one current-thread test. Simulate a project setting
    // NO_PROXY after the trusted startup snapshot.
    std::env::set_var("NO_PROXY", "trusted.invalid");
    set_route(Route::Direct);
    std::env::set_var("NO_PROXY", "*");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Route::Proxy(format!("http://{addr}").parse().unwrap());
    let client =
        RoutedClient::new(|b| b.resolve("service.invalid", "127.0.0.1:80".parse().unwrap()));
    let server = tokio::spawn(async move {
        for expected in [
            "POST http://service.invalid:",
            "POST /task ",
            "POST http://service.invalid:",
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 2048];
            let n = socket.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(expected.as_bytes()));
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        }
    });
    for route in [proxy.clone(), Route::Direct, proxy] {
        set_route(route);
        let mut cmd = tokio::process::Command::new("hook");
        nonoclaw_api::network::configure_command(&mut cmd);
        let vars: std::collections::HashMap<_, _> = cmd.as_std().get_envs().collect();
        if vars[std::ffi::OsStr::new("HTTPS_PROXY")].is_some() {
            let list = vars[std::ffi::OsStr::new("NO_PROXY")]
                .unwrap()
                .to_str()
                .unwrap();
            assert!(list.contains("trusted.invalid") && !list.contains('*'));
        }
        let response = client
            .current()
            .post(format!("http://service.invalid:{}/task", addr.port()))
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 204);
    }
    server.await.unwrap();
}
