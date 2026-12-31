//! One process-wide route. A change replaces connection pools for future
//! requests, leaving clients owned by in-flight requests alone.
use reqwest::{Client, ClientBuilder, NoProxy, Proxy, Url};
use std::sync::{Arc, Mutex, RwLock};

#[derive(Clone, PartialEq, Eq)]
pub enum Route {
    Environment,
    Direct,
    Blocked,
    Proxy(Url),
}

static ROUTE: RwLock<Route> = RwLock::new(Route::Environment);

type ClientPool = Arc<Mutex<Option<(Route, Arc<Client>)>>>;
pub fn set_route(next: Route) {
    // Snapshot before project settings can populate process environment.
    let _ = bypass();
    *ROUTE.write().unwrap() = next;
}

pub fn route() -> Route {
    ROUTE.read().unwrap().clone()
}

const BYPASS: &str = "localhost,127.0.0.0/8,::1";
fn bypass() -> &'static str {
    static BYPASS_LIST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BYPASS_LIST.get_or_init(|| {
        let extra = std::env::var("NO_PROXY")
            .or_else(|_| std::env::var("no_proxy"))
            .unwrap_or_default();
        format!("{BYPASS},{extra}")
    })
}

impl Route {
    fn builder(&self) -> ClientBuilder {
        let builder = Client::builder();
        match self {
            Self::Environment => builder,
            Self::Direct => builder.no_proxy(),
            Self::Blocked => builder.no_proxy().proxy(
                Proxy::all("http://127.0.0.1:0")
                    .unwrap()
                    .no_proxy(NoProxy::from_string(BYPASS)),
            ),
            Self::Proxy(url) => builder.no_proxy().proxy(
                Proxy::all(url.clone())
                    .expect("validated proxy")
                    .no_proxy(NoProxy::from_string(bypass())),
            ),
        }
    }
}

pub fn builder() -> ClientBuilder {
    route().builder()
}

/// Subprocesses get a snapshot. Never mutate the environment of running threads.
pub fn configure_command(cmd: &mut tokio::process::Command) {
    let current = route();
    if current == Route::Environment {
        return;
    }
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        if let Route::Proxy(url) = &current {
            cmd.env(key, url.as_str());
        } else if current == Route::Blocked {
            cmd.env(key, "http://127.0.0.1:0");
        } else {
            cmd.env_remove(key);
        }
    }
    if current != Route::Direct {
        let list = if current == Route::Blocked {
            BYPASS
        } else {
            bypass()
        };
        cmd.env("NO_PROXY", list).env("no_proxy", list);
    }
}

#[derive(Clone)]
pub struct RoutedClient {
    configure: fn(ClientBuilder) -> ClientBuilder,
    pool: ClientPool,
}

impl RoutedClient {
    pub fn new(configure: fn(ClientBuilder) -> ClientBuilder) -> Self {
        Self {
            configure,
            pool: Default::default(),
        }
    }

    pub fn current(&self) -> Arc<Client> {
        let mut pool = self.pool.lock().unwrap();
        let current = route();
        if let Some((cached, client)) = pool.as_ref() {
            if *cached == current {
                return client.clone();
            }
        }
        let client = Arc::new(
            (self.configure)(current.builder())
                .build()
                .expect("build HTTP client"),
        );
        *pool = Some((current, client.clone()));
        client
    }
}
