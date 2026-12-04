use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use prt_print::{PrintBackend, PrintError, PrintOptions, Printer};
use prt_server::{
    router, router_with_hosts, router_with_state, serve, Allowlist, AppState, Authorizer,
    HostPolicy, HtmlRenderer, ServerDeps,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:17521";
const ORIGIN_A: &str = "https://a.example";
const ORIGIN_B: &str = "https://b.example";

struct FakeAuthorizer {
    answer: bool,
    delay: Duration,
    calls: AtomicUsize,
    active: AtomicUsize,
    max_active: AtomicUsize,
    asked: Mutex<Vec<String>>,
}

impl FakeAuthorizer {
    fn new(answer: bool) -> Arc<Self> {
        Self::delayed(answer, Duration::ZERO)
    }

    fn delayed(answer: bool, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            answer,
            delay,
            calls: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// 同一时刻最多有几个 `ask` 在进行。
    fn max_active(&self) -> usize {
        self.max_active.load(Ordering::SeqCst)
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl Authorizer for FakeAuthorizer {
    async fn ask(&self, origin: &str) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.asked.lock().unwrap().push(origin.to_string());
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        self.answer
    }
}

struct FakeBackend;

impl PrintBackend for FakeBackend {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        Ok(vec![
            Printer {
                name: "PDF".into(),
                is_default: true,
            },
            Printer {
                name: "Label".into(),
                is_default: false,
            },
        ])
    }

    fn print_pdf(&self, _pdf: &[u8], _opts: &PrintOptions) -> Result<String, PrintError> {
        Err(PrintError::Unsupported)
    }
}

struct FakeHtml;

#[async_trait]
impl HtmlRenderer for FakeHtml {
    async fn html_to_pdf(
        &self,
        _html: &str,
        _page: &prt_core::HtmlPage,
    ) -> Result<Vec<u8>, String> {
        Err("not used".into())
    }
}

struct Fixture {
    _dir: TempDir,
    allowlist_path: PathBuf,
    allowlist: Arc<Allowlist>,
    authorizer: Arc<FakeAuthorizer>,
    deps: ServerDeps,
}

fn fixture(authorizer: Arc<FakeAuthorizer>, known: &[&str]) -> Fixture {
    let dir = TempDir::new().unwrap();
    let allowlist_path = dir.path().join("allowlist.json");
    let allowlist = Arc::new(Allowlist::load(allowlist_path.clone()));
    for origin in known {
        allowlist.insert(origin);
    }
    let deps = ServerDeps {
        backend: Arc::new(FakeBackend),
        authorizer: authorizer.clone(),
        html: Arc::new(FakeHtml),
        allowlist: allowlist.clone(),
    };
    Fixture {
        _dir: dir,
        allowlist_path,
        allowlist,
        authorizer,
        deps,
    }
}

fn request(method: Method, path: &str, host: &str, origin: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", host);
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    builder.body(Body::empty()).unwrap()
}

fn auth_request(origin: Option<&str>) -> Request<Body> {
    request(Method::POST, "/v1/auth/request", HOST, origin)
}

fn printers_request(origin: &str, token: Option<&str>) -> Request<Body> {
    let mut req = request(Method::GET, "/v1/printers", HOST, Some(origin));
    if let Some(token) = token {
        req.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
    }
    req
}

async fn send(app: &Router, req: Request<Body>) -> Response<Body> {
    app.clone().oneshot(req).await.unwrap()
}

async fn json(resp: Response<Body>) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn header<'a>(resp: &'a Response<Body>, name: &str) -> Option<&'a str> {
    resp.headers().get(name).map(|v| v.to_str().unwrap())
}

async fn get_token(app: &Router, origin: &str) -> String {
    let resp = send(app, auth_request(Some(origin))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    json(resp).await["token"].as_str().unwrap().to_string()
}

fn allowlist_file(path: &PathBuf) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn ping_needs_no_origin() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router(f.deps);
    let resp = send(&app, request(Method::GET, "/v1/ping", HOST, None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json(resp).await;
    assert_eq!(body["name"], "prt4web");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn rejects_non_loopback_host() {
    let f = fixture(FakeAuthorizer::new(true), &[ORIGIN_A]);
    let app = router(f.deps);
    for path in ["/v1/ping", "/v1/auth/request"] {
        let method = if path == "/v1/ping" {
            Method::GET
        } else {
            Method::POST
        };
        for host in [
            "evil.example:17521",
            "127.0.0.1.evil.example:17521",
            "127.0.0.1",
            "",
        ] {
            let resp = send(&app, request(method.clone(), path, host, Some(ORIGIN_A))).await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path} host={host:?}");
            let body = json(resp).await;
            assert_eq!(body["error"], "forbidden_host");
            assert!(body["message"].as_str().is_some());
        }
    }
    // localhost 与大写形式都可以
    for host in ["localhost:17521", "LOCALHOST:17522"] {
        let resp = send(&app, request(Method::GET, "/v1/ping", host, None)).await;
        assert_eq!(resp.status(), StatusCode::OK, "host={host}");
    }
    assert_eq!(f.authorizer.calls(), 0);
}

#[tokio::test]
async fn bound_port_must_match_host_port() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router_with_hosts(AppState::new(f.deps), HostPolicy::loopback(Some(17522)));
    let ok = send(
        &app,
        request(Method::GET, "/v1/ping", "127.0.0.1:17522", None),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);
    let wrong = send(
        &app,
        request(Method::GET, "/v1/ping", "127.0.0.1:17521", None),
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn extra_hostnames_are_accepted() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let hosts = HostPolicy::loopback(Some(17531)).with_hostname("print.example.com");
    let app = router_with_hosts(AppState::new(f.deps), hosts);
    let resp = send(
        &app,
        request(Method::GET, "/v1/ping", "print.example.com:17531", None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = send(
        &app,
        request(Method::GET, "/v1/ping", "other.example.com:17531", None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn rejects_missing_or_null_origin() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router(f.deps);
    let resp = send(&app, auth_request(None)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(json(resp).await["error"], "bad_origin");
    for origin in ["null", "file://", "chrome-extension://abc"] {
        let resp = send(&app, auth_request(Some(origin))).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "origin={origin}");
        assert_eq!(json(resp).await["error"], "bad_origin");
    }
    assert_eq!(f.authorizer.calls(), 0);
}

#[tokio::test]
async fn rejects_malformed_origin() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router(f.deps);
    for origin in [
        "https://a.example/",
        "https://a.example/path",
        "https://a.example?x=1",
        "https://a.example#x",
        "https://user@a.example",
        "https://a.example x",
        "https://",
        "https://a.example:notaport",
        "https://a.example:99999",
    ] {
        let resp = send(&app, auth_request(Some(origin))).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "origin={origin:?}");
    }
    assert_eq!(f.authorizer.calls(), 0);
}

#[tokio::test]
async fn approval_issues_token_and_persists() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router(f.deps);
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(header(&resp, "access-control-allow-origin"), Some(ORIGIN_A));
    let token = json(resp).await["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 64);
    assert!(token
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_eq!(f.authorizer.calls(), 1);
    assert!(f.allowlist.contains(ORIGIN_A));
    assert_eq!(
        allowlist_file(&f.allowlist_path),
        serde_json::json!({ "origins": [ORIGIN_A] })
    );
    // 重新加载文件也能读到
    assert_eq!(
        Allowlist::load(f.allowlist_path.clone()).list(),
        vec![ORIGIN_A]
    );
}

#[tokio::test]
async fn origin_case_is_normalized() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router(f.deps);
    let resp = send(&app, auth_request(Some("HTTPS://A.Example:8443"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(f.allowlist.list(), vec!["https://a.example:8443"]);
}

#[tokio::test]
async fn denial_is_403_and_not_persisted() {
    let f = fixture(FakeAuthorizer::new(false), &[]);
    let app = router(f.deps);
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    // 页面要能读到拒绝原因
    assert_eq!(header(&resp, "access-control-allow-origin"), Some(ORIGIN_A));
    let body = json(resp).await;
    assert_eq!(body["error"], "denied");
    assert!(body["message"].as_str().is_some());
    assert!(f.allowlist.list().is_empty());
    assert!(
        !f.allowlist_path.exists()
            || allowlist_file(&f.allowlist_path)["origins"] == serde_json::json!([])
    );
}

#[tokio::test]
async fn denied_origin_is_asked_again_without_cooldown() {
    let f = fixture(FakeAuthorizer::new(false), &[]);
    let app = router_with_state(AppState::new(f.deps).with_deny_cooldown(Duration::ZERO));
    for expected_calls in 1..=2 {
        let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(f.authorizer.calls(), expected_calls);
    }
}

// 下面几个测试比较询问耗时与时限、排队先后，用暂停的 tokio 时钟：时间只在所有任务都等待时才推进，
// 结果不受机器快慢影响。这些测试只走授权接口，没有真实 I/O 和阻塞线程，暂停时钟是可靠的。

#[tokio::test(start_paused = true)]
async fn authorization_timeout_is_408() {
    let f = fixture(FakeAuthorizer::delayed(true, Duration::from_secs(5)), &[]);
    let state = AppState::new(f.deps).with_auth_timeout(Duration::from_millis(50));
    let app = router_with_state(state);
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::REQUEST_TIMEOUT);
    assert_eq!(json(resp).await["error"], "timeout");
    assert!(f.allowlist.list().is_empty());
    // 超时后再请求会重新询问
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::REQUEST_TIMEOUT);
    assert_eq!(f.authorizer.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn abandoned_request_does_not_block_origin() {
    let f = fixture(
        FakeAuthorizer::delayed(false, Duration::from_millis(50)),
        &[],
    );
    let app = router_with_state(AppState::new(f.deps).with_deny_cooldown(Duration::ZERO));
    // 第一个请求方等不及就断开
    let first = tokio::time::timeout(
        Duration::from_millis(10),
        send(&app, auth_request(Some(ORIGIN_A))),
    )
    .await;
    assert!(first.is_err());
    tokio::time::sleep(Duration::from_millis(150)).await;
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.authorizer.calls(), 2);
}

#[tokio::test]
async fn known_origin_skips_prompt() {
    let f = fixture(FakeAuthorizer::new(false), &[ORIGIN_A]);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    assert_eq!(token.len(), 64);
    assert_eq!(f.authorizer.calls(), 0);
}

#[tokio::test(start_paused = true)]
async fn concurrent_requests_prompt_once() {
    let f = fixture(
        FakeAuthorizer::delayed(true, Duration::from_millis(100)),
        &[],
    );
    let app = router(f.deps);
    let (r1, r2) = tokio::join!(
        send(&app, auth_request(Some(ORIGIN_A))),
        send(&app, auth_request(Some(ORIGIN_A)))
    );
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::OK);
    let t1 = json(r1).await["token"].as_str().unwrap().to_string();
    let t2 = json(r2).await["token"].as_str().unwrap().to_string();
    assert_eq!(t1.len(), 64);
    assert_eq!(t2.len(), 64);
    assert_eq!(f.authorizer.calls(), 1);
}

#[tokio::test]
async fn printers_requires_token() {
    let f = fixture(FakeAuthorizer::new(true), &[ORIGIN_A]);
    let app = router(f.deps);
    let resp = send(&app, printers_request(ORIGIN_A, None)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json(resp).await["error"], "unauthorized");
    let resp = send(&app, printers_request(ORIGIN_A, Some(&"0".repeat(64)))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let token = get_token(&app, ORIGIN_A).await;
    let resp = send(&app, printers_request(ORIGIN_A, Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(header(&resp, "access-control-allow-origin"), Some(ORIGIN_A));
    assert_eq!(
        json(resp).await,
        serde_json::json!([
            { "name": "PDF", "isDefault": true },
            { "name": "Label", "isDefault": false }
        ])
    );
}

#[tokio::test]
async fn token_is_bound_to_origin() {
    let f = fixture(FakeAuthorizer::new(true), &[ORIGIN_A, ORIGIN_B]);
    let app = router(f.deps);
    let token_a = get_token(&app, ORIGIN_A).await;
    let resp = send(&app, printers_request(ORIGIN_B, Some(&token_a))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = send(&app, printers_request(ORIGIN_A, Some(&token_a))).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn revoked_origin_invalidates_token() {
    let f = fixture(FakeAuthorizer::new(true), &[ORIGIN_A]);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let resp = send(&app, printers_request(ORIGIN_A, Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    f.allowlist.remove(ORIGIN_A);
    let resp = send(&app, printers_request(ORIGIN_A, Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(header(&resp, "access-control-allow-origin"), None);
}

#[tokio::test]
async fn state_is_shared_between_routers_of_one_app_state() {
    let f = fixture(FakeAuthorizer::new(true), &[ORIGIN_A]);
    let state = AppState::new(f.deps);
    let app1 = router_with_state(state.clone());
    let app2 = router_with_hosts(state, HostPolicy::loopback(None));
    let token = get_token(&app1, ORIGIN_A).await;
    let resp = send(&app2, printers_request(ORIGIN_A, Some(&token))).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn preflight_allows_private_network() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router(f.deps);
    let mut req = request(Method::OPTIONS, "/v1/auth/request", HOST, Some(ORIGIN_A));
    req.headers_mut()
        .insert("access-control-request-method", "POST".parse().unwrap());
    req.headers_mut().insert(
        "access-control-request-private-network",
        "true".parse().unwrap(),
    );
    let resp = send(&app, req).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(header(&resp, "access-control-allow-origin"), Some(ORIGIN_A));
    assert_eq!(
        header(&resp, "access-control-allow-private-network"),
        Some("true")
    );
    assert_eq!(
        header(&resp, "access-control-allow-headers"),
        Some("authorization, content-type")
    );
    assert_eq!(
        header(&resp, "access-control-allow-methods"),
        Some("GET, POST")
    );
    assert_eq!(header(&resp, "access-control-max-age"), Some("600"));
    assert_eq!(f.authorizer.calls(), 0);
}

#[tokio::test]
async fn preflight_for_protected_route_needs_known_origin() {
    let f = fixture(FakeAuthorizer::new(true), &[ORIGIN_A]);
    let app = router(f.deps);
    let known = send(
        &app,
        request(Method::OPTIONS, "/v1/printers", HOST, Some(ORIGIN_A)),
    )
    .await;
    assert_eq!(known.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        header(&known, "access-control-allow-origin"),
        Some(ORIGIN_A)
    );
    let unknown = send(
        &app,
        request(Method::OPTIONS, "/v1/printers", HOST, Some(ORIGIN_B)),
    )
    .await;
    assert_eq!(header(&unknown, "access-control-allow-origin"), None);
    assert_eq!(
        header(&unknown, "access-control-allow-private-network"),
        None
    );
}

#[tokio::test]
async fn cors_not_echoed_for_unknown_origin() {
    let f = fixture(FakeAuthorizer::new(true), &[]);
    let app = router(f.deps);
    let resp = send(&app, printers_request(ORIGIN_B, None)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(header(&resp, "access-control-allow-origin"), None);
}

#[tokio::test]
async fn corrupt_allowlist_file_is_empty() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("allowlist.json");
    std::fs::write(&path, "not json").unwrap();
    let allowlist = Allowlist::load(path.clone());
    assert!(allowlist.list().is_empty());
    assert!(!allowlist.contains(ORIGIN_A));
    // 缺失文件同样当作空
    let missing = Allowlist::load(dir.path().join("missing.json"));
    assert!(missing.list().is_empty());
}

#[tokio::test]
async fn allowlist_lists_sorted_and_persists_removal() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("sub").join("allowlist.json");
    let allowlist = Allowlist::load(path.clone());
    allowlist.insert(ORIGIN_B);
    allowlist.insert(ORIGIN_A);
    allowlist.insert(ORIGIN_A);
    assert_eq!(allowlist.list(), vec![ORIGIN_A, ORIGIN_B]);
    allowlist.remove(ORIGIN_B);
    assert_eq!(Allowlist::load(path).list(), vec![ORIGIN_A]);
}

#[tokio::test]
async fn serve_falls_back_to_next_port() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = occupied.local_addr().unwrap().port();
    let f = fixture(FakeAuthorizer::new(true), &[]);
    // 第二个候选用 0（系统分配）：先探测一个空闲端口再交给 serve 的话，
    // 中间可能被并行运行的其他测试占走。
    let (port, handle) = serve(f.deps, &[busy, 0]).await.unwrap();
    assert_ne!(port, busy);
    assert_ne!(port, 0);

    // 真实连接一次 ping，Host 必须带实际端口
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    stream
        .write_all(
            format!("GET /v1/ping HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await.unwrap();
    assert!(buf.starts_with("HTTP/1.1 200"), "{buf}");
    assert!(buf.contains("prt4web"));
    handle.abort();
}

#[tokio::test]
async fn serve_fails_when_all_ports_busy() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = occupied.local_addr().unwrap().port();
    let f = fixture(FakeAuthorizer::new(true), &[]);
    assert!(serve(f.deps, &[busy]).await.is_err());
}

fn origin(i: usize) -> String {
    format!("https://o{i}.example")
}

// 冷却按真实时钟（std::time::Instant）计算，不能暂停。冷却期内的断言用远长于测试用时的冷却，
// 冷却结束的断言用很短的冷却并确实等它过去，两边都不依赖机器快慢。

#[tokio::test]
async fn denied_origin_cools_down() {
    let f = fixture(FakeAuthorizer::new(false), &[]);
    let state = AppState::new(f.deps).with_deny_cooldown(Duration::from_secs(3600));
    let app = router_with_state(state);
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.authorizer.calls(), 1);
    // 冷却期内：直接拒绝，不再询问
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(json(resp).await["error"], "denied");
    assert_eq!(f.authorizer.calls(), 1);
    // 其他来源不受影响
    let resp = send(&app, auth_request(Some(ORIGIN_B))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.authorizer.calls(), 2);
}

#[tokio::test]
async fn denied_origin_is_asked_again_after_cooldown() {
    let cooldown = Duration::from_millis(100);
    let f = fixture(FakeAuthorizer::new(false), &[]);
    let app = router_with_state(AppState::new(f.deps).with_deny_cooldown(cooldown));
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    // 冷却在应答之前开始，从这里算起等满冷却时长就一定已经结束。
    let answered = std::time::Instant::now();
    assert_eq!(f.authorizer.calls(), 1);
    while answered.elapsed() <= cooldown {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.authorizer.calls(), 2);
}

#[tokio::test]
async fn default_cooldown_blocks_immediate_reprompt() {
    let f = fixture(FakeAuthorizer::new(false), &[]);
    let app = router(f.deps);
    for _ in 0..3 {
        let resp = send(&app, auth_request(Some(ORIGIN_A))).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(f.authorizer.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn prompts_are_serialized_across_origins() {
    let f = fixture(
        FakeAuthorizer::delayed(true, Duration::from_millis(50)),
        &[],
    );
    let app = router(f.deps);
    let (ra, rb) = tokio::join!(
        send(&app, auth_request(Some(ORIGIN_A))),
        send(&app, auth_request(Some(ORIGIN_B)))
    );
    assert_eq!(ra.status(), StatusCode::OK);
    assert_eq!(rb.status(), StatusCode::OK);
    assert_eq!(f.authorizer.calls(), 2);
    assert_eq!(f.authorizer.max_active(), 1);
}

#[tokio::test(start_paused = true)]
async fn timeout_counts_only_while_prompt_is_shown() {
    // 每次询问 80ms，时限 120ms；第二个来源排队约 80ms，总共超过 120ms 也不应超时
    let f = fixture(
        FakeAuthorizer::delayed(true, Duration::from_millis(80)),
        &[],
    );
    let state = AppState::new(f.deps).with_auth_timeout(Duration::from_millis(120));
    let app = router_with_state(state);
    let (ra, rb) = tokio::join!(
        send(&app, auth_request(Some(ORIGIN_A))),
        send(&app, auth_request(Some(ORIGIN_B)))
    );
    assert_eq!(ra.status(), StatusCode::OK);
    assert_eq!(rb.status(), StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn queue_of_origins_is_bounded() {
    let f = fixture(
        FakeAuthorizer::delayed(true, Duration::from_millis(100)),
        &[],
    );
    let app = router(f.deps);
    // 1 个在询问，5 个在排队
    let mut handles = Vec::new();
    for i in 0..6 {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            send(&app, auth_request(Some(&origin(i)))).await.status()
        }));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(f.authorizer.calls(), 1);

    // 第 7 个不同来源：立即 429，不询问
    let resp = send(&app, auth_request(Some(&origin(6)))).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = json(resp).await;
    assert_eq!(body["error"], "busy");
    assert!(body["message"].as_str().is_some());

    // 已在排队的来源再来一个请求：共用结果，不占新名额
    let joined = send(&app, auth_request(Some(&origin(3)))).await;
    assert_eq!(joined.status(), StatusCode::OK);

    for handle in handles {
        assert_eq!(handle.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(f.authorizer.calls(), 6);
    assert_eq!(f.authorizer.max_active(), 1);
    assert!(!f.authorizer.asked().contains(&origin(6)));
}

#[tokio::test(start_paused = true)]
async fn dropped_queued_request_does_not_block_queue() {
    let f = fixture(
        FakeAuthorizer::delayed(true, Duration::from_millis(100)),
        &[],
    );
    let app = router(f.deps);
    let first = {
        let app = app.clone();
        tokio::spawn(async move { send(&app, auth_request(Some(ORIGIN_A))).await.status() })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    // B 在排队时客户端断开
    let dropped = tokio::time::timeout(
        Duration::from_millis(20),
        send(&app, auth_request(Some(ORIGIN_B))),
    )
    .await;
    assert!(dropped.is_err());
    // 下一个来源照常被询问
    let resp = send(&app, auth_request(Some(&origin(1)))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(first.await.unwrap(), StatusCode::OK);
    // B 已无人等待，不会再弹出询问
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(f.authorizer.asked(), vec![ORIGIN_A.to_string(), origin(1)]);

    // 断开的排队来源不占名额：再塞满 1 + 5 仍然可以
    let mut handles = Vec::new();
    for i in 10..16 {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            send(&app, auth_request(Some(&origin(i)))).await.status()
        }));
    }
    for handle in handles {
        assert_eq!(handle.await.unwrap(), StatusCode::OK);
    }
}
