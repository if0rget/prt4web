//! 本地 HTTP 服务：网页通过它驱动本机打印机。
//!
//! 安全层：只接受发往本机地址的请求（Host 校验），按网页来源（Origin）向用户申请授权，
//! 授权后签发只存在内存中的令牌，受保护的接口凭令牌访问。
//!
//! 业务接口：预览（`/v1/preview`）、打印任务（`/v1/jobs`）和任务状态推送（`/v1/ws`）。
//!
//! 导入了证书时，另外用同一份状态提供 HTTPS / WSS（见 [`tls`]）。

pub mod allowlist;
pub mod auth;
pub mod jobs;
pub mod routes;
pub mod security;
pub mod tls;
pub mod ws;

pub use allowlist::Allowlist;
pub use auth::Authorizer;
pub use security::{AuthorizedOrigin, HostPolicy};
pub use tls::{
    inspect_identity, serve_tls, CertInfo, ServeTlsError, TlsError, TlsHandle, TlsIdentity,
    TLS_PORTS,
};

use async_trait::async_trait;
use auth::{PendingAuths, TokenStore};
use jobs::JobStore;
use prt_print::PrintBackend;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// 依次尝试的 HTTP 端口。
pub const PORTS: [u16; 3] = [17521, 17522, 17523];

/// 等待用户答复授权询问的默认时长。
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(60);

/// 用户拒绝某个来源后，该来源不再弹出询问的默认时长。
pub const DENY_COOLDOWN: Duration = Duration::from_secs(30);

/// 生成 PDF（模板或 HTML）的默认时限。
pub const RENDER_TIMEOUT: Duration = Duration::from_secs(60);

/// 调用打印后端（列打印机、把 PDF 交给打印队列）的默认时限。
pub const PRINT_TIMEOUT: Duration = Duration::from_secs(120);

/// 同时生成预览的数量上限，更多的预览请求排队等待。
pub const MAX_PREVIEWS: usize = 2;

/// 把 HTML 渲染成 PDF（桌面端用内置浏览器实现）。
#[async_trait]
pub trait HtmlRenderer: Send + Sync {
    async fn html_to_pdf(&self, html: &str, page: &prt_core::HtmlPage) -> Result<Vec<u8>, String>;
}

/// 服务依赖的外部能力。
#[derive(Clone)]
pub struct ServerDeps {
    pub backend: Arc<dyn PrintBackend>,
    pub authorizer: Arc<dyn Authorizer>,
    pub html: Arc<dyn HtmlRenderer>,
    pub allowlist: Arc<Allowlist>,
}

/// 服务的共享状态。克隆共享同一份令牌表、进行中的授权询问、任务表和状态广播，
/// 因此用同一个 `AppState` 构建的多个路由（多个监听端口）彼此认可令牌、看到同样的任务。
#[derive(Clone)]
pub struct AppState {
    pub deps: ServerDeps,
    pub(crate) tokens: Arc<TokenStore>,
    pub(crate) pending: Arc<PendingAuths>,
    pub(crate) auth_timeout: Duration,
    pub(crate) deny_cooldown: Duration,
    pub(crate) jobs: Arc<JobStore>,
    pub(crate) previews: Arc<Semaphore>,
    pub(crate) render_timeout: Duration,
    /// 调用打印后端（列打印机、交给打印队列）的时限。
    pub(crate) print_timeout: Duration,
}

impl AppState {
    pub fn new(deps: ServerDeps) -> Self {
        let jobs = Arc::new(JobStore::new(
            deps.backend.clone(),
            deps.html.clone(),
            RENDER_TIMEOUT,
            PRINT_TIMEOUT,
        ));
        Self {
            render_timeout: RENDER_TIMEOUT,
            print_timeout: PRINT_TIMEOUT,
            deps,
            jobs,
            previews: Arc::new(Semaphore::new(MAX_PREVIEWS)),
            tokens: Arc::default(),
            pending: Arc::default(),
            auth_timeout: AUTH_TIMEOUT,
            deny_cooldown: DENY_COOLDOWN,
        }
    }

    /// 修改等待用户答复的时长（默认 60 秒）。
    pub fn with_auth_timeout(mut self, timeout: Duration) -> Self {
        self.auth_timeout = timeout;
        self
    }

    /// 修改生成 PDF 的时限（默认 60 秒），对预览和打印任务都生效。须在构建路由之前调用。
    pub fn with_render_timeout(mut self, timeout: Duration) -> Self {
        self.render_timeout = timeout;
        self.jobs = Arc::new(self.jobs.with_render_timeout(timeout));
        self
    }

    /// 修改调用打印后端的时限（默认 120 秒）。超时的任务记为失败并立即归还执行名额，
    /// 列打印机超时返回 504。须在构建路由之前调用。
    pub fn with_print_timeout(mut self, timeout: Duration) -> Self {
        self.print_timeout = timeout;
        self.jobs = Arc::new(self.jobs.with_print_timeout(timeout));
        self
    }

    /// 修改用户拒绝后的冷却时长（默认 30 秒）。冷却期内该来源的申请直接返回拒绝，不再询问。
    pub fn with_deny_cooldown(mut self, cooldown: Duration) -> Self {
        self.deny_cooldown = cooldown;
        self
    }
}

/// 用新的状态构建路由，Host 只接受 `127.0.0.1` / `localhost`（任意端口）。
pub fn router(deps: ServerDeps) -> axum::Router {
    router_with_state(AppState::new(deps))
}

/// 用给定状态构建路由，Host 只接受 `127.0.0.1` / `localhost`（任意端口）。
pub fn router_with_state(state: AppState) -> axum::Router {
    router_with_hosts(state, HostPolicy::loopback(None))
}

/// 用给定状态和 Host 规则构建路由。
pub fn router_with_hosts(state: AppState, hosts: HostPolicy) -> axum::Router {
    routes::build(state, hosts)
}

/// 用新的状态依次尝试 ports，绑定到 127.0.0.1，返回实际端口。
pub async fn serve(
    deps: ServerDeps,
    ports: &[u16],
) -> std::io::Result<(u16, tokio::task::JoinHandle<()>)> {
    serve_with_state(AppState::new(deps), ports).await
}

/// 用给定状态依次尝试 ports，绑定到 127.0.0.1，返回实际端口（端口 0 时为系统分配的端口）。
/// Host 只接受 `127.0.0.1` / `localhost` 加实际端口。
pub async fn serve_with_state(
    state: AppState,
    ports: &[u16],
) -> std::io::Result<(u16, tokio::task::JoinHandle<()>)> {
    let mut last_err = None;
    for &port in ports {
        match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => {
                let port = listener.local_addr()?.port();
                let app = router_with_hosts(state, HostPolicy::loopback(Some(port)));
                let handle = tokio::spawn(async move {
                    if let Err(e) = axum::serve(listener, app).await {
                        eprintln!("本地服务异常退出：{e}");
                    }
                });
                return Ok((port, handle));
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "没有可尝试的端口")
    }))
}
