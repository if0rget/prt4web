//! HTML 渲染里与平台无关的部分：文档登记与分发、清理、纸张换算、并发名额、时限和文档的 CSP。

use prt_core::{HtmlPage, Orientation};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::http;
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};

/// 自定义协议名。协议处理函数收到的文档地址是 `prtdoc://<id>/`（每份文档一个源，彼此读不到对方的存储）；
/// 网页视图里实际使用的地址由各平台的 `document_url` 给出。
pub const SCHEME: &str = "prtdoc";
/// 渲染窗口标签的前缀，完整标签是 `render-<id>`。
pub const WINDOW_PREFIX: &str = "render-";

/// 某个文档对应的渲染窗口标签。
pub fn window_label(id: &str) -> String {
    format!("{WINDOW_PREFIX}{id}")
}

/// 待渲染的 HTML：id → HTML。只把文档交给为它创建的渲染窗口。
#[derive(Default)]
pub struct DocumentStore {
    docs: Mutex<HashMap<String, String>>,
}

impl DocumentStore {
    /// 登记一份文档，返回随机 id（16 字节的小写十六进制）。
    pub fn insert(&self, html: &str) -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("系统随机数源不可用");
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.lock().insert(id.clone(), html.to_string());
        id
    }

    /// `webview_label` 窗口请求 `uri` 时返回的文档。只有渲染窗口请求它自己的文档地址
    /// （协议处理函数看到的 `prtdoc://<id>/`，不带其他路径或参数）时才有结果。
    pub fn serve(&self, webview_label: &str, uri: &http::Uri) -> Option<String> {
        let id = webview_label.strip_prefix(WINDOW_PREFIX)?;
        let is_own_document = uri.scheme_str() == Some(SCHEME)
            && uri.host() == Some(id)
            && uri.port().is_none()
            && uri.path() == "/"
            && uri.query().is_none();
        if !is_own_document {
            return None;
        }
        self.lock().get(id).cloned()
    }

    pub fn remove(&self, id: &str) {
        self.lock().remove(id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.docs.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 一次渲染结束（成功、失败、超时或 future 被丢弃）时清理：移除文档、删除临时目录、执行收尾动作（关闭窗口）。
pub struct RenderCleanup<F: FnOnce()> {
    docs: Arc<DocumentStore>,
    id: String,
    temp_dir: PathBuf,
    on_drop: Option<F>,
}

impl<F: FnOnce()> RenderCleanup<F> {
    pub fn new(docs: Arc<DocumentStore>, id: String, temp_dir: PathBuf, on_drop: F) -> Self {
        Self {
            docs,
            id,
            temp_dir,
            on_drop: Some(on_drop),
        }
    }
}

impl<F: FnOnce()> Drop for RenderCleanup<F> {
    fn drop(&mut self) {
        self.docs.remove(&self.id);
        match std::fs::remove_dir_all(&self.temp_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("删除渲染临时目录失败（{}）：{e}", self.temp_dir.display()),
        }
        if let Some(on_drop) = self.on_drop.take() {
            on_drop();
        }
    }
}

/// 纸张设置（mm）：纸张宽高（已按方向交换）和四边相同的边距。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaperMm {
    pub width: f64,
    pub height: f64,
    pub margin: f64,
}

impl PaperMm {
    pub fn from_page(page: &HtmlPage) -> Self {
        let (width, height) = match page.orientation {
            Orientation::Portrait => (page.width, page.height),
            Orientation::Landscape => (page.height, page.width),
        };
        Self {
            width: f64::from(width),
            height: f64::from(height),
            margin: f64::from(page.margin_mm),
        }
    }
}

/// 同时进行的渲染数量上限，其余排队。
pub const MAX_CONCURRENT_RENDERS: usize = 2;

/// 限制同时进行的渲染数量。
pub struct RenderLimiter {
    slots: Arc<Semaphore>,
}

impl RenderLimiter {
    pub fn new(max: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(max)),
        }
    }

    /// 等到有空位为止；返回的名额在丢弃时归还。
    pub async fn acquire(&self) -> OwnedSemaphorePermit {
        self.slots
            .clone()
            .acquire_owned()
            .await
            .expect("渲染名额的信号量不会被关闭")
    }
}

/// 一次渲染（加载完成到拿到 PDF）的时限。
pub const RENDER_TIMEOUT: Duration = Duration::from_secs(30);

/// 文档响应的内容安全策略：允许脚本和通过 http/https 加载图片、字体、样式；
/// 不允许 `file:` 等本地资源（CSP 的 `http:`/`https:` 不匹配它们）、子框架和插件。
/// 注意 Windows 上 Tauri 自己的协议也是 http 地址（`http://tauri.localhost/`、`http://ipc.localhost/`），
/// 会被 `http:` 匹配到；Linux 上它们是 `tauri:`、`ipc:`，不匹配。
/// 脚本不能自己发请求（`connect-src 'none'` 挡住 fetch、XHR、WebSocket、EventSource、
/// sendBeacon 和 `<a ping>`），也不能提交表单；页面跳转由渲染窗口的导航拦截固定在文档本身。
pub const DOCUMENT_CSP: &str = "default-src 'none'; \
script-src http: https: data: blob: 'unsafe-inline' 'unsafe-eval'; \
style-src http: https: data: blob: 'unsafe-inline'; \
img-src http: https: data: blob:; \
font-src http: https: data: blob:; \
media-src http: https: data: blob:; \
connect-src 'none'; \
worker-src blob:; \
frame-src 'none'; object-src 'none'; form-action 'none'; base-uri http: https:";

/// 自定义协议的响应：渲染窗口自己的文档（带 [`DOCUMENT_CSP`]），其余一律 404。
pub fn document_response(
    docs: &DocumentStore,
    webview_label: &str,
    request: &http::Request<Vec<u8>>,
) -> http::Response<Vec<u8>> {
    let html = (request.method() == http::Method::GET)
        .then(|| docs.serve(webview_label, request.uri()))
        .flatten();
    let builder = http::Response::builder().header(http::header::CACHE_CONTROL, "no-store");
    let response = match html {
        Some(html) => builder
            .header(http::header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(http::header::CONTENT_SECURITY_POLICY, DOCUMENT_CSP)
            .header(http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .body(html.into_bytes()),
        None => builder.status(http::StatusCode::NOT_FOUND).body(Vec::new()),
    };
    response.expect("固定的响应头总是合法的")
}

/// 把结果送进只用一次的通道；已经送过（或接收方已不在）时什么也不做。
pub fn send_once<T>(slot: &Mutex<Option<oneshot::Sender<T>>>, value: T) {
    if let Some(tx) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(value);
    }
}

/// 渲染窗口的初始地址。
pub fn blank_url() -> tauri::Url {
    "about:blank".parse().expect("about:blank 是合法地址")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn page(width: f32, height: f32, orientation: Orientation, margin_mm: f32) -> HtmlPage {
        HtmlPage {
            width,
            height,
            orientation,
            margin_mm,
        }
    }

    fn uri(url: &str) -> http::Uri {
        url.parse().unwrap()
    }

    /// 协议处理函数收到的、某个文档自己的地址。
    fn document_url(id: &str) -> String {
        format!("{SCHEME}://{id}/")
    }

    #[test]
    fn document_csp_is_pinned() {
        assert_eq!(
            DOCUMENT_CSP,
            "default-src 'none'; \
script-src http: https: data: blob: 'unsafe-inline' 'unsafe-eval'; \
style-src http: https: data: blob: 'unsafe-inline'; \
img-src http: https: data: blob:; \
font-src http: https: data: blob:; \
media-src http: https: data: blob:; \
connect-src 'none'; \
worker-src blob:; \
frame-src 'none'; object-src 'none'; form-action 'none'; base-uri http: https:"
        );
    }

    fn request(method: http::Method, url: &str) -> http::Request<Vec<u8>> {
        http::Request::builder()
            .method(method)
            .uri(url)
            .body(Vec::new())
            .unwrap()
    }

    fn header_values(response: &http::Response<Vec<u8>>) -> Vec<(String, String)> {
        response
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_string()))
            .collect()
    }

    #[test]
    fn document_response_headers_are_pinned() {
        let docs = DocumentStore::default();
        let id = docs.insert("<p>doc</p>");
        let label = window_label(&id);
        let ok = document_response(
            &docs,
            &label,
            &request(http::Method::GET, &document_url(&id)),
        );
        assert_eq!(ok.status(), http::StatusCode::OK);
        assert_eq!(ok.body(), b"<p>doc</p>");
        assert_eq!(
            header_values(&ok),
            [
                ("cache-control", "no-store"),
                ("content-type", "text/html; charset=utf-8"),
                ("content-security-policy", DOCUMENT_CSP),
                ("x-content-type-options", "nosniff"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
        );
        for (label, method) in [
            ("settings", http::Method::GET),
            (label.as_str(), http::Method::POST),
        ] {
            let missing = document_response(&docs, label, &request(method, &document_url(&id)));
            assert_eq!(missing.status(), http::StatusCode::NOT_FOUND);
            assert!(missing.body().is_empty());
            assert_eq!(
                header_values(&missing),
                [("cache-control".to_string(), "no-store".to_string())]
            );
        }
    }

    #[test]
    fn insert_returns_distinct_128_bit_hex_ids() {
        let store = DocumentStore::default();
        let a = store.insert("<p>a</p>");
        let b = store.insert("<p>a</p>");
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn serves_document_only_to_its_own_render_window() {
        let store = DocumentStore::default();
        let id = store.insert("<p>doc</p>");
        let url = uri(&document_url(&id));
        assert_eq!(
            store.serve(&window_label(&id), &url).as_deref(),
            Some("<p>doc</p>")
        );
        // 取走后不删除：可以再次加载。
        assert!(store.serve(&window_label(&id), &url).is_some());
        assert_eq!(store.serve("settings", &url), None);
        assert_eq!(store.serve("authorize-abc", &url), None);
        assert_eq!(store.serve(&format!("{WINDOW_PREFIX}other"), &url), None);
    }

    #[test]
    fn render_window_cannot_load_other_documents_or_paths() {
        let store = DocumentStore::default();
        let id = store.insert("<p>mine</p>");
        let other = store.insert("<p>other</p>");
        let label = window_label(&id);
        let serve = |url: &str| store.serve(&label, &uri(url));
        assert_eq!(serve(&document_url(&other)), None);
        assert_eq!(serve(&format!("{SCHEME}://{id}/x")), None);
        assert_eq!(serve(&format!("{SCHEME}://{id}/{id}")), None);
        assert_eq!(serve(&format!("{SCHEME}://{id}/?q=1")), None);
        assert_eq!(serve(&format!("{SCHEME}://localhost/{id}")), None);
        assert_eq!(serve(&format!("{SCHEME}://{id}:80/")), None);
        assert_eq!(serve(&format!("http://{id}/")), None);
    }

    #[test]
    fn removed_document_is_no_longer_served() {
        let store = DocumentStore::default();
        let id = store.insert("<p>doc</p>");
        store.remove(&id);
        assert_eq!(
            store.serve(&window_label(&id), &uri(&document_url(&id))),
            None
        );
    }

    #[test]
    fn cleanup_removes_document_temp_dir_and_runs_on_drop() {
        let docs = Arc::new(DocumentStore::default());
        let id = docs.insert("<p>doc</p>");
        let dir = std::env::temp_dir().join(format!("prt4web-test-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("out.pdf"), b"%PDF").unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let guard = RenderCleanup::new(docs.clone(), id.clone(), dir.clone(), move || {
            flag.store(true, Ordering::SeqCst)
        });
        assert!(!closed.load(Ordering::SeqCst));
        drop(guard);
        assert!(closed.load(Ordering::SeqCst));
        assert!(!dir.exists());
        assert_eq!(
            docs.serve(&window_label(&id), &uri(&document_url(&id))),
            None
        );
    }

    #[tokio::test]
    async fn cleanup_runs_when_the_render_future_is_dropped() {
        let docs = Arc::new(DocumentStore::default());
        let id = docs.insert("<p>doc</p>");
        let dir = std::env::temp_dir().join(format!("prt4web-test-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let (docs2, id2, dir2) = (docs.clone(), id.clone(), dir.clone());
        let render = async move {
            let _cleanup =
                RenderCleanup::new(docs2, id2, dir2, move || flag.store(true, Ordering::SeqCst));
            std::future::pending::<()>().await;
        };
        // 模拟服务端超时：丢弃尚未完成的 future。
        let timed_out = tokio::time::timeout(Duration::from_millis(20), render).await;
        assert!(timed_out.is_err());
        assert!(closed.load(Ordering::SeqCst));
        assert!(!dir.exists());
        assert_eq!(
            docs.serve(&window_label(&id), &uri(&document_url(&id))),
            None
        );
    }

    #[test]
    fn cleanup_tolerates_missing_temp_dir() {
        let docs = Arc::new(DocumentStore::default());
        let dir = std::env::temp_dir().join("prt4web-test-does-not-exist");
        drop(RenderCleanup::new(docs, "x".into(), dir, || {}));
    }

    #[test]
    fn portrait_paper_keeps_width_and_height() {
        let paper = PaperMm::from_page(&page(100.0, 150.0, Orientation::Portrait, 5.0));
        assert_eq!(
            paper,
            PaperMm {
                width: 100.0,
                height: 150.0,
                margin: 5.0
            }
        );
    }

    #[test]
    fn landscape_paper_swaps_width_and_height() {
        let paper = PaperMm::from_page(&page(100.0, 150.0, Orientation::Landscape, 0.0));
        assert_eq!(
            paper,
            PaperMm {
                width: 150.0,
                height: 100.0,
                margin: 0.0
            }
        );
    }

    #[test]
    fn paper_keeps_fractional_millimetres() {
        let paper = PaperMm::from_page(&page(76.2, 50.8, Orientation::Portrait, 2.5));
        assert!((paper.width - 76.2).abs() < 1e-4);
        assert!((paper.height - 50.8).abs() < 1e-4);
        assert!((paper.margin - 2.5).abs() < 1e-4);
    }

    #[tokio::test]
    async fn limiter_admits_two_and_queues_the_third() {
        let limiter = Arc::new(RenderLimiter::new(MAX_CONCURRENT_RENDERS));
        let first = limiter.acquire().await;
        let _second = limiter.acquire().await;
        let waiting = limiter.clone();
        let third = tokio::spawn(async move { waiting.acquire().await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!third.is_finished(), "第三个渲染应当排队");
        drop(first);
        let _third = tokio::time::timeout(Duration::from_secs(1), third)
            .await
            .expect("释放名额后第三个渲染应当开始")
            .unwrap();
    }
}
