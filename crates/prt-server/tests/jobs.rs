use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use axum::Router;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use prt_print::{CancelFlag, PrintBackend, PrintError, PrintOptions, Printer, Submitted};
use prt_server::{
    router, router_with_state, serve, Allowlist, AppState, Authorizer, HtmlRenderer, ServerDeps,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:17521";
const ORIGIN_A: &str = "https://a.example";
const ORIGIN_B: &str = "https://b.example";

struct AllowAll;

#[async_trait]
impl Authorizer for AllowAll {
    async fn ask(&self, _origin: &str) -> bool {
        true
    }
}

/// 计数闸门：`print_pdf` 每次要取走一个许可，没有许可时阻塞。
#[derive(Default)]
struct Gate {
    permits: Mutex<Option<usize>>,
    cv: Condvar,
}

impl Gate {
    /// 关闭的闸门：没有许可。
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            permits: Mutex::new(Some(0)),
            cv: Condvar::new(),
        })
    }

    fn release(&self, n: usize) {
        let mut p = self.permits.lock().unwrap();
        if let Some(count) = p.as_mut() {
            *count += n;
        }
        self.cv.notify_all();
    }

    /// 永久打开。
    fn open(&self) {
        *self.permits.lock().unwrap() = None;
        self.cv.notify_all();
    }

    fn pass(&self) {
        let mut p = self.permits.lock().unwrap();
        loop {
            match p.as_mut() {
                None => return,
                Some(count) if *count > 0 => {
                    *count -= 1;
                    return;
                }
                Some(_) => p = self.cv.wait(p).unwrap(),
            }
        }
    }
}

/// 离开作用域（包括断言失败展开）时打开闸门，免得被阻塞的打印线程让测试挂住。
struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

#[derive(Clone, Copy)]
enum Behavior {
    Succeed,
    Fail,
    Panic,
}

struct FakeBackend {
    behavior: Behavior,
    gate: Option<Arc<Gate>>,
    calls: Mutex<Vec<(Vec<u8>, PrintOptions)>>,
}

impl FakeBackend {
    fn new(behavior: Behavior) -> Arc<Self> {
        Arc::new(Self {
            behavior,
            gate: None,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn gated(gate: Arc<Gate>) -> Arc<Self> {
        Arc::new(Self {
            behavior: Behavior::Succeed,
            gate: Some(gate),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<(Vec<u8>, PrintOptions)> {
        self.calls.lock().unwrap().clone()
    }
}

impl PrintBackend for FakeBackend {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        Ok(vec![])
    }

    fn print_pdf(&self, pdf: &[u8], opts: &PrintOptions) -> Result<String, PrintError> {
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        self.calls
            .lock()
            .unwrap()
            .push((pdf.to_vec(), opts.clone()));
        match self.behavior {
            Behavior::Succeed => Ok("job-1".into()),
            Behavior::Fail => Err(PrintError::PrinterNotFound("X".into())),
            Behavior::Panic => panic!("后端崩溃"),
        }
    }
}

/// 让假渲染器永不返回的 HTML。
const HANG: &str = "hang";
/// 让假渲染器 panic 的 HTML。
const PANIC: &str = "panic";

struct FakeHtml {
    fail: bool,
    delay: Duration,
    active: AtomicUsize,
    max_active: AtomicUsize,
}

impl FakeHtml {
    fn new(fail: bool, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            fail,
            delay,
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl HtmlRenderer for FakeHtml {
    async fn html_to_pdf(&self, html: &str, _page: &prt_core::HtmlPage) -> Result<Vec<u8>, String> {
        match html {
            HANG => std::future::pending::<()>().await,
            PANIC => panic!("渲染器崩溃"),
            _ => {}
        }
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        if self.fail {
            Err("浏览器不可用".into())
        } else {
            Ok(b"%PDF-fake".to_vec())
        }
    }
}

struct Fixture {
    _dir: TempDir,
    allowlist: Arc<Allowlist>,
    backend: Arc<FakeBackend>,
    html: Arc<FakeHtml>,
    deps: ServerDeps,
}

fn fixture_with(backend: Arc<FakeBackend>, html: Arc<FakeHtml>) -> Fixture {
    let dir = TempDir::new().unwrap();
    let allowlist = Arc::new(Allowlist::load(dir.path().join("allowlist.json")));
    allowlist.insert(ORIGIN_A);
    allowlist.insert(ORIGIN_B);
    let deps = ServerDeps {
        backend: backend.clone(),
        authorizer: Arc::new(AllowAll),
        html: html.clone(),
        allowlist: allowlist.clone(),
    };
    Fixture {
        _dir: dir,
        allowlist,
        backend,
        html,
        deps,
    }
}

fn fixture(behavior: Behavior) -> Fixture {
    fixture_with(
        FakeBackend::new(behavior),
        FakeHtml::new(false, Duration::ZERO),
    )
}

fn template(width: f32, height: f32, orientation: &str) -> Value {
    json!({
        "kind": "template",
        "template": {
            "version": 1,
            "page": { "width": width, "height": height, "orientation": orientation },
            "items": [
                { "type": "rect", "x": 5, "y": 5, "width": 20, "height": 10 }
            ]
        }
    })
}

fn html_with(source: &str) -> Value {
    json!({
        "kind": "html",
        "html": source,
        "page": { "width": 100, "height": 150 }
    })
}

/// 在作用域内静音 panic 输出，离开时（包括断言失败展开）恢复原来的 hook。
/// 假后端、假渲染器故意 panic 时的消息。
const FAKE_PANICS: [&str; 2] = ["后端崩溃", "渲染器崩溃"];

/// 只吞掉假实现故意触发的 panic 输出，其他 panic 照常交给原来的 hook。
/// 全进程只装一次，不需要恢复（`set_hook` 不能在正在 panic 的线程里调用，
/// 所以在 Drop 里恢复 hook 会在断言失败时让测试进程直接中止）。
fn silence_fake_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info.payload();
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
            if !message.is_some_and(|m| FAKE_PANICS.contains(&m)) {
                previous(info);
            }
        }));
    });
}

fn html_content() -> Value {
    json!({
        "kind": "html",
        "html": "<p>你好</p>",
        "page": { "width": 100, "height": 150 }
    })
}

fn request(
    method: Method,
    path: &str,
    origin: &str,
    token: Option<&str>,
    body: Body,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("origin", origin)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder.body(body).unwrap()
}

async fn send(app: &Router, req: Request<Body>) -> Response<Body> {
    app.clone().oneshot(req).await.unwrap()
}

async fn bytes(resp: Response<Body>) -> Vec<u8> {
    resp.into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

async fn json_body(resp: Response<Body>) -> Value {
    let b = bytes(resp).await;
    serde_json::from_slice(&b).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&b)))
}

async fn get_token(app: &Router, origin: &str) -> String {
    let resp = send(
        app,
        request(
            Method::POST,
            "/v1/auth/request",
            origin,
            None,
            Body::empty(),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    json_body(resp).await["token"].as_str().unwrap().to_string()
}

async fn post(app: &Router, path: &str, origin: &str, token: &str, body: &Value) -> Response<Body> {
    send(
        app,
        request(
            Method::POST,
            path,
            origin,
            Some(token),
            Body::from(body.to_string()),
        ),
    )
    .await
}

async fn submit(app: &Router, token: &str, content: Value, options: Value) -> Response<Body> {
    post(
        app,
        "/v1/jobs",
        ORIGIN_A,
        token,
        &json!({ "content": content, "options": options }),
    )
    .await
}

async fn submit_ok(app: &Router, token: &str, content: Value, options: Value) -> String {
    let resp = submit(app, token, content, options).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let job = json_body(resp).await;
    assert_eq!(job["status"], "queued");
    job["id"].as_str().unwrap().to_string()
}

async fn get_job(app: &Router, origin: &str, token: &str, id: &str) -> Response<Body> {
    send(
        app,
        request(
            Method::GET,
            &format!("/v1/jobs/{id}"),
            origin,
            Some(token),
            Body::empty(),
        ),
    )
    .await
}

async fn job_status(app: &Router, token: &str, id: &str) -> Value {
    let resp = get_job(app, ORIGIN_A, token, id).await;
    assert_eq!(resp.status(), StatusCode::OK);
    json_body(resp).await
}

/// 等待某个状态出现的最长时间。只用来防止测试挂住，状态出现就立即返回，
/// 所以给得很宽：CI 机器繁忙时（例如首次初始化 Skia 字体）几秒的停顿并不罕见。
const WAIT: Duration = Duration::from_secs(30);

/// 轮询直到任务满足条件（最多 [`WAIT`]），返回最后一次的任务。
async fn wait_job(app: &Router, token: &str, id: &str, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let job = job_status(app, token, id).await;
        if pred(&job) {
            return job;
        }
        assert!(Instant::now() < deadline, "等待超时，最后状态：{job}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn finished(job: &Value) -> bool {
    job["status"] == "done" || job["status"] == "failed"
}

async fn wait_finished(app: &Router, token: &str, id: &str) -> Value {
    wait_job(app, token, id, finished).await
}

#[tokio::test]
async fn preview_template_returns_pdf() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let resp = post(
        &app,
        "/v1/preview",
        ORIGIN_A,
        &token,
        &json!({ "content": template(100.0, 150.0, "portrait") }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "application/pdf");
    assert!(bytes(resp).await.starts_with(b"%PDF"));
}

#[tokio::test]
async fn preview_html_uses_html_renderer() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let resp = post(
        &app,
        "/v1/preview",
        ORIGIN_A,
        &token,
        &json!({ "content": html_content() }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "application/pdf");
    assert_eq!(bytes(resp).await, b"%PDF-fake");
}

#[tokio::test]
async fn preview_requires_token() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let body = json!({ "content": html_content() }).to_string();
    let resp = send(
        &app,
        request(
            Method::POST,
            "/v1/preview",
            ORIGIN_A,
            None,
            Body::from(body.clone()),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = send(
        &app,
        request(
            Method::POST,
            "/v1/preview",
            ORIGIN_A,
            Some("bogus"),
            Body::from(body),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

// 只走 HTML 预览（异步的假渲染器，没有阻塞线程和真实 I/O），可以暂停时钟：
// 时间只在所有任务都等待时推进，6 个请求一定都先排上队，同时渲染的个数不受机器快慢影响。
#[tokio::test(start_paused = true)]
async fn previews_render_at_most_two_at_a_time() {
    let f = fixture_with(
        FakeBackend::new(Behavior::Succeed),
        FakeHtml::new(false, Duration::from_millis(50)),
    );
    let html = f.html.clone();
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let body = json!({ "content": html_content() });
    let requests = (0..6).map(|_| post(&app, "/v1/preview", ORIGIN_A, &token, &body));
    for resp in futures_util::future::join_all(requests).await {
        assert_eq!(resp.status(), StatusCode::OK);
    }
    assert_eq!(html.max_active.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn invalid_template_is_422_with_path() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    for path in ["/v1/preview", "/v1/jobs"] {
        let resp = post(
            &app,
            path,
            ORIGIN_A,
            &token,
            &json!({ "content": template(0.0, 150.0, "portrait") }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        let body = json_body(resp).await;
        assert_eq!(body["error"], "invalid");
        assert_eq!(body["path"], "template.page.width");
        assert!(!body["message"].as_str().unwrap().is_empty());
    }
    assert!(f.backend.calls().is_empty());
}

#[tokio::test]
async fn invalid_copies_is_422() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    for copies in [json!(0), json!(1000), json!(-1), json!(1.5), json!("2")] {
        let resp = submit(&app, &token, html_content(), json!({ "copies": copies })).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "copies = {copies}"
        );
        let body = json_body(resp).await;
        assert_eq!(body["error"], "invalid");
        assert_eq!(body["path"], "options.copies");
    }
}

#[tokio::test]
async fn options_default_to_one_copy_and_default_printer() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let a = submit_ok(&app, &token, html_content(), json!({ "printer": "  " })).await;
    wait_finished(&app, &token, &a).await;
    // 不带 options
    let resp = post(
        &app,
        "/v1/jobs",
        ORIGIN_A,
        &token,
        &json!({ "content": html_content() }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let b = json_body(resp).await["id"].as_str().unwrap().to_string();
    wait_finished(&app, &token, &b).await;
    let calls = f.backend.calls();
    assert_eq!(calls.len(), 2);
    for (_, opts) in calls {
        assert_eq!(opts.copies, 1);
        assert_eq!(opts.printer, None);
    }
}

#[tokio::test]
async fn malformed_json_is_400() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    for path in ["/v1/preview", "/v1/jobs"] {
        for body in ["{not json", r#"{"content":{"kind":"nope"}}"#] {
            let resp = send(
                &app,
                request(Method::POST, path, ORIGIN_A, Some(&token), Body::from(body)),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path} {body}");
            assert_eq!(json_body(resp).await["error"], "bad_request");
        }
    }
}

#[tokio::test]
async fn oversized_body_is_413() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let big = vec![b' '; 21 * 1024 * 1024];
    for path in ["/v1/preview", "/v1/jobs"] {
        let resp = send(
            &app,
            request(
                Method::POST,
                path,
                ORIGIN_A,
                Some(&token),
                Body::from(big.clone()),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert_eq!(json_body(resp).await["error"], "too_large");
    }
}

#[tokio::test]
async fn job_reaches_done_and_backend_gets_pdf() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(
        &app,
        &token,
        template(100.0, 150.0, "portrait"),
        json!({ "printer": "PDF", "copies": 2 }),
    )
    .await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "done");
    assert_eq!(job["id"], id.as_str());
    assert!(job.get("error").is_none());
    let calls = f.backend.calls();
    assert_eq!(calls.len(), 1);
    let (pdf, opts) = &calls[0];
    assert!(pdf.starts_with(b"%PDF"));
    assert_eq!(opts.copies, 2);
    assert_eq!(opts.printer.as_deref(), Some("PDF"));
    assert_eq!((opts.page_width_mm, opts.page_height_mm), (100.0, 150.0));
}

#[tokio::test]
async fn landscape_job_swaps_page_size() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(&app, &token, template(100.0, 150.0, "landscape"), json!({})).await;
    assert_eq!(wait_finished(&app, &token, &id).await["status"], "done");
    let mut html = html_content();
    html["page"]["orientation"] = json!("landscape");
    let id = submit_ok(&app, &token, html, json!({})).await;
    assert_eq!(wait_finished(&app, &token, &id).await["status"], "done");
    let calls = f.backend.calls();
    assert_eq!(calls.len(), 2);
    for (_, opts) in &calls {
        assert_eq!((opts.page_width_mm, opts.page_height_mm), (150.0, 100.0));
    }
    assert_eq!(calls[1].0, b"%PDF-fake");
}

#[tokio::test]
async fn backend_failure_marks_job_failed() {
    let f = fixture(Behavior::Fail);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(&app, &token, template(100.0, 150.0, "portrait"), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "failed");
    assert!(job["error"].as_str().unwrap().contains('X'), "{job}");
}

#[tokio::test]
async fn backend_panic_marks_job_failed() {
    let f = fixture(Behavior::Panic);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    silence_fake_panics();
    let id = submit_ok(&app, &token, html_content(), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    // 之后的任务照常执行（并发名额已归还）
    let id2 = submit_ok(&app, &token, html_content(), json!({})).await;
    let job2 = wait_finished(&app, &token, &id2).await;
    assert_eq!(job["status"], "failed");
    let error = job["error"].as_str().unwrap();
    assert!(!error.is_empty());
    assert!(!error.contains("后端崩溃"), "不应泄露 panic 内容：{error}");
    assert_eq!(job2["status"], "failed");
}

#[tokio::test]
async fn html_render_failure_marks_job_failed() {
    let f = fixture_with(
        FakeBackend::new(Behavior::Succeed),
        FakeHtml::new(true, Duration::ZERO),
    );
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(&app, &token, html_content(), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "failed");
    assert!(
        job["error"].as_str().unwrap().contains("浏览器不可用"),
        "{job}"
    );
    assert!(f.backend.calls().is_empty());
}

fn template_with(item: Value) -> Value {
    json!({
        "kind": "template",
        "template": { "version": 1, "page": { "width": 100, "height": 150 }, "items": [item] }
    })
}

fn broken_image() -> Value {
    template_with(json!({
        "type": "image", "x": 0, "y": 0, "width": 10, "height": 10,
        "src": "data:image/png;base64,AAAA"
    }))
}

fn bad_ean13_check_digit() -> Value {
    template_with(json!({
        "type": "barcode", "x": 0, "y": 0, "width": 30, "height": 10,
        "format": "ean13", "value": "6901234567890"
    }))
}

#[tokio::test]
async fn preview_with_undrawable_content_is_422() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    for (content, what) in [(broken_image(), "图片"), (bad_ean13_check_digit(), "条码")] {
        let resp = post(&app, "/v1/preview", ORIGIN_A, &token, &json!({ "content": content })).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{what}");
        let body = json_body(resp).await;
        assert_eq!(body["error"], "invalid");
        assert!(body["message"].as_str().unwrap().contains(what), "{body}");
    }
}

#[tokio::test]
async fn preview_html_renderer_failure_stays_500() {
    let f = fixture_with(
        FakeBackend::new(Behavior::Succeed),
        FakeHtml::new(true, Duration::ZERO),
    );
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let resp = post(&app, "/v1/preview", ORIGIN_A, &token, &json!({ "content": html_content() })).await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(json_body(resp).await["error"], "render_failed");
}

#[tokio::test]
async fn job_with_undrawable_content_fails_with_render_error_text() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(&app, &token, broken_image(), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "failed");
    assert!(
        job["error"].as_str().unwrap().starts_with("生成 PDF 失败：图片错误"),
        "{job}"
    );
    assert!(f.backend.calls().is_empty());
}

#[tokio::test]
async fn unknown_job_is_404() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let resp = get_job(
        &app,
        ORIGIN_A,
        &token,
        "00000000-0000-0000-0000-000000000000",
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(resp).await["error"], "not_found");
}

#[tokio::test]
async fn jobs_require_token() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let body = json!({ "content": html_content() }).to_string();
    let resp = send(
        &app,
        request(Method::POST, "/v1/jobs", ORIGIN_A, None, Body::from(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = send(
        &app,
        request(Method::GET, "/v1/jobs/abc", ORIGIN_A, None, Body::empty()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn other_origin_cannot_see_job() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token_a = get_token(&app, ORIGIN_A).await;
    let token_b = get_token(&app, ORIGIN_B).await;
    let id = submit_ok(&app, &token_a, html_content(), json!({})).await;
    wait_finished(&app, &token_a, &id).await;
    let resp = get_job(&app, ORIGIN_B, &token_b, &id).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(resp).await["error"], "not_found");
}

#[tokio::test]
async fn unknown_route_and_wrong_method_have_json_errors() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let resp = send(
        &app,
        request(Method::GET, "/v1/nope", ORIGIN_A, None, Body::empty()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = json_body(resp).await;
    assert_eq!(body["error"], "not_found");
    assert!(!body["message"].as_str().unwrap().is_empty());

    let resp = send(
        &app,
        request(Method::DELETE, "/v1/ping", ORIGIN_A, None, Body::empty()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    let body = json_body(resp).await;
    assert_eq!(body["error"], "method_not_allowed");
    assert!(!body["message"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn too_many_unfinished_jobs_is_429() {
    let gate = Gate::closed();
    let f = fixture_with(
        FakeBackend::gated(gate.clone()),
        FakeHtml::new(false, Duration::ZERO),
    );
    let _open = OpenOnDrop(gate.clone());
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let mut ids = Vec::new();
    for _ in 0..100 {
        ids.push(submit_ok(&app, &token, html_content(), json!({})).await);
    }
    let resp = submit(&app, &token, html_content(), json!({})).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = json_body(resp).await;
    assert_eq!(body["error"], "busy");
    assert!(!body["message"].as_str().unwrap().is_empty());

    gate.open();
    for id in &ids {
        assert_eq!(wait_finished(&app, &token, id).await["status"], "done");
    }
    // 名额释放后可以再提交
    submit_ok(&app, &token, html_content(), json!({})).await;
}

async fn statuses(app: &Router, token: &str, ids: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for id in ids {
        out.push(
            job_status(app, token, id).await["status"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    out
}

async fn expect_statuses(app: &Router, token: &str, ids: &[String], expected: [&str; 5]) {
    let deadline = Instant::now() + WAIT;
    loop {
        let now = statuses(app, token, ids).await;
        if now == expected {
            return;
        }
        assert!(Instant::now() < deadline, "期望 {expected:?}，实际 {now:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn jobs_run_two_at_a_time_in_fifo_order() {
    let gate = Gate::closed();
    let f = fixture_with(
        FakeBackend::gated(gate.clone()),
        FakeHtml::new(false, Duration::ZERO),
    );
    let _open = OpenOnDrop(gate.clone());
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(submit_ok(&app, &token, html_content(), json!({})).await);
    }
    expect_statuses(
        &app,
        &token,
        &ids,
        ["printing", "printing", "queued", "queued", "queued"],
    )
    .await;
    // 稍等，确认没有第 3 个任务开始
    tokio::time::sleep(Duration::from_millis(50)).await;
    expect_statuses(
        &app,
        &token,
        &ids,
        ["printing", "printing", "queued", "queued", "queued"],
    )
    .await;

    // 放行一个：先进入打印的那个（1 或 2）完成，第 3 个开始
    gate.release(1);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = statuses(&app, &token, &ids).await;
        if now[2] == "printing" {
            assert_eq!(&now[3..], ["queued", "queued"]);
            assert_eq!(
                now[..2].iter().filter(|s| *s == "done").count(),
                1,
                "{now:?}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "{now:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    gate.release(1);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = statuses(&app, &token, &ids).await;
        if now[3] == "printing" {
            assert_eq!(now[4], "queued");
            assert_eq!(
                now.iter().filter(|s| *s == "printing").count(),
                2,
                "{now:?}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "{now:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    gate.open();
    for id in &ids {
        assert_eq!(wait_finished(&app, &token, id).await["status"], "done");
    }
}

#[tokio::test]
async fn old_jobs_are_evicted() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    let mut ids = Vec::new();
    for _ in 0..201 {
        let id = submit_ok(&app, &token, html_content(), json!({})).await;
        wait_finished(&app, &token, &id).await;
        ids.push(id);
    }
    let resp = get_job(&app, ORIGIN_A, &token, &ids[0]).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    for id in &ids[1..] {
        assert_eq!(job_status(&app, &token, id).await["status"], "done");
    }
}

// ---- 真实端口：WebSocket ----

/// 发一个 HTTP/1.1 请求（Connection: close），返回状态码和响应体。
async fn http(
    port: u16,
    method: &str,
    path: &str,
    origin: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\n{auth}\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await.unwrap();
    let status = buf[9..12].parse().unwrap();
    let body = buf
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

async fn http_token(port: u16, origin: &str) -> String {
    let (status, body) = http(port, "POST", "/v1/auth/request", origin, None, "").await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    v["token"].as_str().unwrap().to_string()
}

async fn http_submit(port: u16, origin: &str, token: &str) -> String {
    let body = json!({ "content": html_content() }).to_string();
    let (status, body) = http(port, "POST", "/v1/jobs", origin, Some(token), &body).await;
    assert_eq!(status, 202, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["status"], "queued");
    v["id"].as_str().unwrap().to_string()
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws_connect(
    port: u16,
    origin: &str,
    token: &str,
) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    let mut req = format!("ws://127.0.0.1:{port}/v1/ws?token={token}")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("origin", origin.parse().unwrap());
    tokio_tungstenite::connect_async(req)
        .await
        .map(|(ws, _)| ws)
}

/// 下一条文本消息（最多等 [`WAIT`]）；连接关闭时返回 None。
async fn ws_next(ws: &mut Ws) -> Option<Value> {
    loop {
        let msg = tokio::time::timeout(WAIT, ws.next())
            .await
            .expect("等待 WebSocket 消息超时");
        match msg {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return None,
            Some(Ok(_)) => continue,
        }
    }
}

#[tokio::test]
async fn ws_pushes_status_changes_in_order() {
    let f = fixture(Behavior::Succeed);
    let (port, handle) = serve(f.deps, &[0]).await.unwrap();
    let token_a = http_token(port, ORIGIN_A).await;
    let token_b = http_token(port, ORIGIN_B).await;
    let mut ws_a = ws_connect(port, ORIGIN_A, &token_a).await.unwrap();
    let mut ws_b = ws_connect(port, ORIGIN_B, &token_b).await.unwrap();

    let id = http_submit(port, ORIGIN_A, &token_a).await;
    for expected in ["rendering", "printing", "done"] {
        let msg = ws_next(&mut ws_a).await.expect("连接意外关闭");
        assert_eq!(msg["type"], "job");
        assert_eq!(msg["job"]["id"], id.as_str());
        assert_eq!(msg["job"]["status"], expected);
    }

    // B 收不到 A 的任务：B 收到的第一条就是自己的任务
    let id_b = http_submit(port, ORIGIN_B, &token_b).await;
    let msg = ws_next(&mut ws_b).await.expect("连接意外关闭");
    assert_eq!(msg["job"]["id"], id_b.as_str());
    assert_eq!(msg["job"]["status"], "rendering");

    ws_a.close(None).await.unwrap();
    handle.abort();
}

#[tokio::test]
async fn ws_rejects_bad_token() {
    let f = fixture(Behavior::Succeed);
    let (port, handle) = serve(f.deps, &[0]).await.unwrap();
    let token_a = http_token(port, ORIGIN_A).await;
    for (origin, token) in [
        (ORIGIN_A, "bogus"),
        (ORIGIN_B, token_a.as_str()),
        (ORIGIN_A, ""),
    ] {
        match ws_connect(port, origin, token).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status(), 401, "{origin} {token}")
            }
            Err(e) => panic!("意外的错误：{e}"),
            Ok(_) => panic!("不应握手成功：{origin} {token}"),
        }
    }
    handle.abort();
}

#[tokio::test]
async fn ws_closes_after_origin_revoked() {
    let f = fixture(Behavior::Succeed);
    let allowlist = f.allowlist.clone();
    let (port, handle) = serve(f.deps, &[0]).await.unwrap();
    let token_a = http_token(port, ORIGIN_A).await;
    let token_b = http_token(port, ORIGIN_B).await;
    let mut ws_a = ws_connect(port, ORIGIN_A, &token_a).await.unwrap();

    allowlist.remove(ORIGIN_A);
    // 任意一条状态消息都会让服务端复查 A 的令牌，然后关闭连接
    http_submit(port, ORIGIN_B, &token_b).await;
    assert_eq!(ws_next(&mut ws_a).await, None);
    handle.abort();
}

// ---- 超时与 panic ----

// 用真实时钟的超时测试里，要超时的一方永远不返回（HANG、关闭的闸门），不必等很久；
// 不该超时的一方（同一个任务表里随后的正常任务，要经过阻塞线程）却必须在时限内完成，
// 所以时限要留出足够余量，不能因为 CI 机器一时繁忙就误判为超时。
// 每个测试只缩短自己要测的那一个时限，另一个保持默认值。
const SHORT: Duration = Duration::from_secs(2);

/// 生成 PDF 的时限缩短为 [`SHORT`]，打印时限保持默认。
fn render_timed_router(f: &Fixture) -> Router {
    router_with_state(AppState::new(f.deps.clone()).with_render_timeout(SHORT))
}

/// 打印的时限缩短为 [`SHORT`]，生成 PDF 的时限保持默认。
fn print_timed_router(f: &Fixture) -> Router {
    router_with_state(AppState::new(f.deps.clone()).with_print_timeout(SHORT))
}

#[tokio::test]
async fn hung_html_render_fails_job_and_queue_moves_on() {
    let f = fixture(Behavior::Succeed);
    let app = render_timed_router(&f);
    let token = get_token(&app, ORIGIN_A).await;
    // 两个卡住的任务占满两个执行名额
    let hung1 = submit_ok(&app, &token, html_with(HANG), json!({})).await;
    let hung2 = submit_ok(&app, &token, html_with(HANG), json!({})).await;
    let next = submit_ok(&app, &token, html_content(), json!({})).await;
    for id in [&hung1, &hung2] {
        let job = wait_finished(&app, &token, id).await;
        assert_eq!(job["status"], "failed");
        assert!(job["error"].as_str().unwrap().contains("超时"), "{job}");
    }
    assert_eq!(wait_finished(&app, &token, &next).await["status"], "done");
}

#[tokio::test]
async fn hung_print_fails_job_releases_slot_and_late_result_is_ignored() {
    let gate = Gate::closed();
    let f = fixture_with(
        FakeBackend::gated(gate.clone()),
        FakeHtml::new(false, Duration::ZERO),
    );
    let _open = OpenOnDrop(gate.clone());
    let app = print_timed_router(&f);
    let token = get_token(&app, ORIGIN_A).await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(submit_ok(&app, &token, html_content(), json!({})).await);
    }
    // 第 3 个只有在前两个超时、归还名额后才会开始，然后自己也超时
    for id in &ids {
        let job = wait_finished(&app, &token, id).await;
        assert_eq!(job["status"], "failed");
        assert!(job["error"].as_str().unwrap().contains("超时"), "{job}");
    }
    // 被放弃的打印线程迟迟返回成功，不得改动已结束的任务
    gate.open();
    let deadline = Instant::now() + WAIT;
    while f.backend.calls().len() < 3 {
        assert!(Instant::now() < deadline, "被放弃的打印调用没有返回");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    for id in &ids {
        assert_eq!(job_status(&app, &token, id).await["status"], "failed");
    }
    let id = submit_ok(&app, &token, html_content(), json!({})).await;
    assert_eq!(wait_finished(&app, &token, &id).await["status"], "done");
}

/// 打印一直卡到被撤销为止，记下是否收到了撤销。
struct HangsUntilCancelled {
    saw_cancel: Arc<AtomicBool>,
}

impl PrintBackend for HangsUntilCancelled {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        Ok(vec![])
    }

    fn print_pdf(&self, _pdf: &[u8], _opts: &PrintOptions) -> Result<String, PrintError> {
        Err(PrintError::Spooler("任务表应调用 submit".into()))
    }

    fn submit(
        &self,
        _pdf: &[u8],
        _opts: &PrintOptions,
        cancel: &CancelFlag,
    ) -> Result<Submitted, PrintError> {
        let start = Instant::now();
        while !cancel.is_cancelled() {
            if start.elapsed() > WAIT {
                return Err(PrintError::Spooler("一直没有被撤销".into()));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.saw_cancel.store(true, Ordering::SeqCst);
        Err(PrintError::Cancelled)
    }
}

/// 打印超时与撤销是同一件事：任务表报超时的同时撤销后端的打印，后端在下一个检查点停下。
#[tokio::test]
async fn print_timeout_cancels_the_backend() {
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let f = fixture(Behavior::Succeed);
    let mut deps = f.deps.clone();
    deps.backend = Arc::new(HangsUntilCancelled { saw_cancel: saw_cancel.clone() });
    let app = router_with_state(AppState::new(deps).with_print_timeout(SHORT));
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(&app, &token, html_content(), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "failed", "{job}");
    assert!(job["error"].as_str().unwrap().contains("超时"), "{job}");
    let deadline = Instant::now() + WAIT;
    while !saw_cancel.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "超时后后端没有收到撤销");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 后端随后返回的“已撤销”不改动已结束的任务，错误仍是超时。
    tokio::time::sleep(Duration::from_millis(50)).await;
    let job = job_status(&app, &token, &id).await;
    assert!(job["error"].as_str().unwrap().contains("超时"), "{job}");
}

/// 后端带回的提示（例如打印机没用请求的纸张）出现在完成的任务里。
struct WarnsAboutPaper;

impl PrintBackend for WarnsAboutPaper {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        Ok(vec![])
    }

    fn print_pdf(&self, _pdf: &[u8], _opts: &PrintOptions) -> Result<String, PrintError> {
        Ok("job-1".into())
    }

    fn submit(
        &self,
        _pdf: &[u8],
        _opts: &PrintOptions,
        _cancel: &CancelFlag,
    ) -> Result<Submitted, PrintError> {
        Ok(Submitted { job_id: "job-1".into(), warning: Some("纸张不是请求的尺寸".into()) })
    }
}

#[tokio::test]
async fn backend_warning_is_shown_on_the_done_job() {
    let f = fixture(Behavior::Succeed);
    let mut deps = f.deps.clone();
    deps.backend = Arc::new(WarnsAboutPaper);
    let app = router_with_state(AppState::new(deps));
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(&app, &token, html_content(), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["warning"], "纸张不是请求的尺寸", "{job}");
}

#[tokio::test]
async fn done_job_without_warning_has_no_warning_field() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps.clone());
    let token = get_token(&app, ORIGIN_A).await;
    let id = submit_ok(&app, &token, html_content(), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "done", "{job}");
    assert!(job.get("warning").is_none(), "{job}");
}

/// 列打印机时卡住，直到闸门打开。
struct HangingPrinters(Arc<Gate>);

impl PrintBackend for HangingPrinters {
    fn list_printers(&self) -> Result<Vec<Printer>, PrintError> {
        self.0.pass();
        Ok(vec![])
    }

    fn print_pdf(&self, _pdf: &[u8], _opts: &PrintOptions) -> Result<String, PrintError> {
        Ok("job-1".into())
    }
}

#[tokio::test]
async fn hung_printer_list_is_504() {
    let gate = Gate::closed();
    let _open = OpenOnDrop(gate.clone());
    let f = fixture(Behavior::Succeed);
    let mut deps = f.deps.clone();
    deps.backend = Arc::new(HangingPrinters(gate.clone()));
    let app = router_with_state(AppState::new(deps).with_print_timeout(SHORT));
    let token = get_token(&app, ORIGIN_A).await;
    let started = Instant::now();
    let resp = tokio::time::timeout(
        WAIT,
        send(&app, request(Method::GET, "/v1/printers", ORIGIN_A, Some(&token), Body::empty())),
    )
    .await
    .expect("列打印机没有在时限内返回");
    // 是打印时限到了才返回，而不是别的原因提前返回
    assert!(started.elapsed() >= SHORT, "{:?}", started.elapsed());
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let body = json_body(resp).await;
    assert_eq!(body["error"], "timeout");
    assert!(!body["message"].as_str().unwrap().is_empty());
}

// 只走 HTML 预览（异步的假渲染器，没有阻塞线程和真实 I/O），暂停时钟：
// 卡住的预览在时限处超时，随后的正常预览一定在时限内完成，与机器快慢无关。
#[tokio::test(start_paused = true)]
async fn hung_preview_is_504_and_later_previews_work() {
    let f = fixture(Behavior::Succeed);
    let app = render_timed_router(&f);
    let token = get_token(&app, ORIGIN_A).await;
    let hang = json!({ "content": html_with(HANG) });
    // 两个卡住的预览占满两个名额，超时后都要归还
    let both = async {
        tokio::join!(
            post(&app, "/v1/preview", ORIGIN_A, &token, &hang),
            post(&app, "/v1/preview", ORIGIN_A, &token, &hang),
        )
    };
    let (a, b) = tokio::time::timeout(WAIT, both)
        .await
        .expect("预览没有在时限内返回");
    for resp in [a, b] {
        assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
        let body = json_body(resp).await;
        assert_eq!(body["error"], "timeout");
        assert!(!body["message"].as_str().unwrap().is_empty());
    }
    let resp = post(
        &app,
        "/v1/preview",
        ORIGIN_A,
        &token,
        &json!({ "content": html_content() }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(bytes(resp).await, b"%PDF-fake");
}

#[tokio::test]
async fn preview_renderer_panic_is_500() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    silence_fake_panics();
    let resp = post(
        &app,
        "/v1/preview",
        ORIGIN_A,
        &token,
        &json!({ "content": html_with(PANIC) }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = json_body(resp).await;
    assert_eq!(body["error"], "render_failed");
    let message = body["message"].as_str().unwrap();
    assert!(!message.is_empty());
    assert!(
        !message.contains("渲染器崩溃"),
        "不应泄露 panic 内容：{message}"
    );
    // 名额已归还
    let resp = post(
        &app,
        "/v1/preview",
        ORIGIN_A,
        &token,
        &json!({ "content": html_content() }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn html_renderer_panic_fails_job() {
    let f = fixture(Behavior::Succeed);
    let app = router(f.deps);
    let token = get_token(&app, ORIGIN_A).await;
    silence_fake_panics();
    let id = submit_ok(&app, &token, html_with(PANIC), json!({})).await;
    let job = wait_finished(&app, &token, &id).await;
    assert_eq!(job["status"], "failed");
    assert!(
        !job["error"].as_str().unwrap().contains("渲染器崩溃"),
        "{job}"
    );
}

#[tokio::test]
async fn oversized_ws_message_closes_connection() {
    let f = fixture(Behavior::Succeed);
    let (port, handle) = serve(f.deps, &[0]).await.unwrap();
    let token = http_token(port, ORIGIN_A).await;
    let mut ws = ws_connect(port, ORIGIN_A, &token).await.unwrap();
    use futures_util::SinkExt;
    ws.send(Message::Text("x".repeat(10_000).into()))
        .await
        .unwrap();
    assert_eq!(ws_next(&mut ws).await, None);
    handle.abort();
}
