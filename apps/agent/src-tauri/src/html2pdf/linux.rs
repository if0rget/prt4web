//! Linux：用 WebKitGTK 把 HTML 打印成 PDF。

use prt_core::{HtmlPage, Orientation};
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::http;
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Builder, Manager, WebviewUrl, WebviewWindowBuilder, Wry};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};
use webkit2gtk::{
    AuthenticationRequestExt, CookieManagerExt, FileChooserRequestExt, PermissionRequestExt,
    PrintOperationExt, SettingsExt, UserContentManagerExt, WebViewExt, WebsiteDataManagerExt,
};

/// 自定义协议名，文档地址是 `prtdoc://<id>/`（每份文档一个源，彼此读不到对方的存储）。
pub const SCHEME: &str = "prtdoc";
/// 渲染窗口标签的前缀，完整标签是 `render-<id>`。
pub const WINDOW_PREFIX: &str = "render-";

/// 某个文档对应的渲染窗口标签。
pub fn window_label(id: &str) -> String {
    format!("{WINDOW_PREFIX}{id}")
}

/// 某个文档的地址。
pub fn document_url(id: &str) -> String {
    format!("{SCHEME}://{id}/")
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
    /// （[`document_url`]，不带其他路径或参数）时才有结果。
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
/// 脚本不能自己发请求（`connect-src 'none'` 挡住 fetch、XHR、WebSocket、EventSource、
/// sendBeacon 和 `<a ping>`），也不能提交表单；页面跳转由渲染窗口的导航拦截固定在文档本身。
const DOCUMENT_CSP: &str = "default-src 'none'; \
script-src http: https: data: blob: 'unsafe-inline' 'unsafe-eval'; \
style-src http: https: data: blob: 'unsafe-inline'; \
img-src http: https: data: blob:; \
font-src http: https: data: blob:; \
media-src http: https: data: blob:; \
connect-src 'none'; \
worker-src blob:; \
frame-src 'none'; object-src 'none'; form-action 'none'; base-uri http: https:";

/// 渲染共享的状态：待渲染文档、并发名额和渲染窗口的浏览数据目录。
struct RenderState {
    docs: Arc<DocumentStore>,
    limiter: RenderLimiter,
    web_data_dir: OnceLock<Result<PathBuf, String>>,
}

impl RenderState {
    /// 渲染窗口专用的浏览数据目录（与设置、授权窗口分开）。首次使用时清空上次运行留下的数据。
    fn web_data_dir(&self, app: &AppHandle) -> Result<PathBuf, String> {
        self.web_data_dir
            .get_or_init(|| {
                let dir = app
                    .path()
                    .app_cache_dir()
                    .map_err(|e| format!("找不到缓存目录：{e}"))?
                    .join("render-webview");
                match std::fs::remove_dir_all(&dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => eprintln!("清理渲染浏览数据失败（{}）：{e}", dir.display()),
                }
                Ok(dir)
            })
            .clone()
    }
}

pub fn init(builder: Builder<Wry>) -> Builder<Wry> {
    let state = Arc::new(RenderState {
        docs: Arc::new(DocumentStore::default()),
        limiter: RenderLimiter::new(MAX_CONCURRENT_RENDERS),
        web_data_dir: OnceLock::new(),
    });
    let docs = state.docs.clone();
    builder
        .manage(state)
        .register_uri_scheme_protocol(SCHEME, move |ctx, request| {
            document_response(&docs, ctx.webview_label(), &request)
        })
}

fn document_response(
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

pub async fn html_to_pdf(app: &AppHandle, html: &str, page: &HtmlPage) -> Result<Vec<u8>, String> {
    let state = app.state::<Arc<RenderState>>().inner().clone();
    let _slot = state.limiter.acquire().await;
    let web_data_dir = state.web_data_dir(app)?;
    let rendering = render(app, &state.docs, &web_data_dir, html, page);
    match tokio::time::timeout(RENDER_TIMEOUT, rendering).await {
        Ok(result) => result,
        Err(_) => Err(format!(
            "HTML 渲染超时：{} 秒内没有完成",
            RENDER_TIMEOUT.as_secs()
        )),
    }
}

/// 在不可见的渲染窗口里加载文档，再用 WebKit 的打印接口（不弹对话框）输出到临时 PDF 文件。
/// 返回的 future 被丢弃时由 [`RenderCleanup`] 关闭窗口、删除文档和临时文件。
async fn render(
    app: &AppHandle,
    docs: &Arc<DocumentStore>,
    web_data_dir: &Path,
    html: &str,
    page: &HtmlPage,
) -> Result<Vec<u8>, String> {
    let id = docs.insert(html);
    let label = window_label(&id);
    let temp_dir = std::env::temp_dir().join(format!("prt4web-render-{id}"));
    let close_app = app.clone();
    let close_label = label.clone();
    let _cleanup = RenderCleanup::new(docs.clone(), id.clone(), temp_dir.clone(), move || {
        close_render_window(&close_app, &close_label)
    });

    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&temp_dir)
        .map_err(|e| format!("创建渲染临时目录失败：{e}"))?;
    let output = temp_dir.join("out.pdf");
    let output_uri = gtk::glib::filename_to_uri(&output, None)
        .map_err(|e| format!("临时文件路径无效：{e}"))?
        .to_string();

    let doc_url = document_url(&id);
    // 加载结果：成功（PageLoadEvent::Finished）或失败（load-failed，先于 Finished 发出），只取先到的。
    let (loaded_tx, loaded_rx) = oneshot::channel::<Result<(), String>>();
    let loaded_tx = Arc::new(Mutex::new(Some(loaded_tx)));
    let failed_tx = loaded_tx.clone();
    let page_url = doc_url.clone();
    let nav_url = doc_url.clone();
    let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(blank_url()))
        .title("prt4web 渲染")
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        // 不用 incognito：Tauri 在 Linux 上按数据目录只登记一次自定义协议，而 incognito 窗口
        // 各自新建浏览上下文，从第二个窗口起就没有 prtdoc 协议。文档之间靠各自的源隔离存储。
        .data_directory(web_data_dir.to_path_buf())
        .devtools(false)
        // 顶层页面和子框架只能停留在自己的文档上。
        .on_navigation(move |url| url.as_str() == nav_url || url.as_str() == "about:blank")
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false)
        .on_page_load(move |_, payload| {
            if payload.event() == PageLoadEvent::Finished && payload.url().as_str() == page_url {
                send_once(&loaded_tx, Ok(()));
            }
        })
        .build()
        .map_err(|e| format!("创建渲染窗口失败：{e}"))?;

    // 先装好拦截（打印对话框、alert 等），再加载文档，保证文档里的脚本运行前已经生效。
    window
        .with_webview(move |webview| {
            let view = webview.inner();
            // 加固不完整就不加载文档，直接让这次渲染失败。
            if let Err(e) = harden(&view) {
                send_once(&failed_tx, Err(e));
                return;
            }
            let failed_url = doc_url.clone();
            view.connect_load_failed(move |_, _, uri, error| {
                // 只关心文档本身；调用 load_uri 时被取消的 about:blank 不算。
                if uri == failed_url {
                    send_once(&failed_tx, Err(format!("加载文档失败：{error}")));
                }
                false
            });
            view.load_uri(&doc_url);
        })
        .map_err(|e| format!("加载文档失败：{e}"))?;
    loaded_rx
        .await
        .map_err(|_| "渲染窗口在文档加载完成前被关闭".to_string())??;

    let (done_tx, done_rx) = oneshot::channel::<Result<(), String>>();
    let paper = PaperMm::from_page(page);
    window
        .with_webview(move |webview| print_to_file(&webview.inner(), paper, &output_uri, done_tx))
        .map_err(|e| format!("开始打印失败：{e}"))?;
    done_rx
        .await
        .map_err(|_| "打印在完成前被中断".to_string())??;

    std::fs::read(&output).map_err(|e| format!("读取生成的 PDF 失败：{e}"))
}

fn send_once<T>(slot: &Mutex<Option<oneshot::Sender<T>>>, value: T) {
    if let Some(tx) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(value);
    }
}

fn blank_url() -> tauri::Url {
    "about:blank".parse().expect("about:blank 是合法地址")
}

/// 关闭渲染窗口；先结束它的网页进程，避免卡死的脚本（例如死循环）残留。
fn close_render_window(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    let _ = window.with_webview(|webview| webview.inner().terminate_web_process());
    if let Err(e) = window.destroy() {
        eprintln!("关闭渲染窗口 {label} 失败：{e}");
    }
}

/// 不让文档接触 Tauri 接口，不让它弹出任何界面、申请任何权限或带上 Cookie、凭据。
/// 拿不到需要设置的对象时返回错误，调用方不应继续加载文档。
fn harden(view: &webkit2gtk::WebView) -> Result<(), String> {
    // Tauri 给每个网页注入 `__TAURI_INTERNALS__`（含调用密钥）并登记 `ipc` 消息通道。
    // 渲染窗口不在任何 capability 里，调用本来就会被拒绝；这里把注入脚本和通道都撤掉，
    // 文档里的脚本既看不到接口也拿不到调用密钥。必须在加载文档之前执行。
    let manager = view
        .user_content_manager()
        .ok_or("渲染窗口加固失败：拿不到 UserContentManager")?;
    manager.remove_all_scripts();
    manager.unregister_script_message_handler("ipc");
    // window.print()：吞掉，不弹打印对话框（PDF 由我们自己打印）。
    view.connect_print(|_, _| true);
    // alert / confirm / prompt / beforeunload：不显示，按默认答复（取消）处理。
    view.connect_script_dialog(|_, _| true);
    view.connect_permission_request(|_, request| {
        request.deny();
        true
    });
    view.connect_run_file_chooser(|_, request| {
        request.cancel();
        true
    });
    // HTTP 认证（子资源返回 401）：直接取消，不弹登录框，也不用已保存的凭据。
    view.connect_authenticate(|_, request| {
        request.cancel();
        true
    });
    // 渲染之间不共享 Cookie 和凭据：不接受 Cookie，不读写系统里保存的密码。
    let data = view
        .website_data_manager()
        .ok_or("渲染窗口加固失败：拿不到 WebsiteDataManager")?;
    data.set_persistent_credential_storage_enabled(false);
    let cookies = data
        .cookie_manager()
        .ok_or("渲染窗口加固失败：拿不到 CookieManager")?;
    cookies.set_accept_policy(webkit2gtk::CookieAcceptPolicy::Never);
    let settings =
        WebViewExt::settings(view).ok_or("渲染窗口加固失败：拿不到 WebView 设置")?;
    settings.set_javascript_can_open_windows_automatically(false);
    settings.set_allow_file_access_from_file_urls(false);
    settings.set_allow_universal_access_from_file_urls(false);
    Ok(())
}

/// GTK 文件打印机（“打印到文件”）的名字。GTK 创建它时用 `gtk30` 翻译域翻译这个名字，
/// 中文桌面上它叫“打印到文件”，按英文名找会报 “Printer not found”。
/// 这里做同样的查找；没有译文时得到的就是英文原名。
fn file_printer_name() -> String {
    gtk::glib::dgettext(Some("gtk30"), "Print to File").to_string()
}

/// 不弹对话框地把当前页面打印到 `output_uri`（`file://` 地址），结果通过 `done` 送回。
fn print_to_file(
    view: &webkit2gtk::WebView,
    paper: PaperMm,
    output_uri: &str,
    done: oneshot::Sender<Result<(), String>>,
) {
    let size = gtk::PaperSize::new_custom(
        "prt4web",
        "prt4web",
        paper.width,
        paper.height,
        gtk::Unit::Mm,
    );
    let setup = gtk::PageSetup::new();
    setup.set_orientation(gtk::PageOrientation::Portrait);
    setup.set_paper_size(&size);
    setup.set_top_margin(paper.margin, gtk::Unit::Mm);
    setup.set_bottom_margin(paper.margin, gtk::Unit::Mm);
    setup.set_left_margin(paper.margin, gtk::Unit::Mm);
    setup.set_right_margin(paper.margin, gtk::Unit::Mm);

    let settings = gtk::PrintSettings::new();
    settings.set_printer(&file_printer_name());
    settings.set(gtk::PRINT_SETTINGS_OUTPUT_FILE_FORMAT, Some("pdf"));
    settings.set(gtk::PRINT_SETTINGS_OUTPUT_URI, Some(output_uri));
    settings.set_orientation(gtk::PageOrientation::Portrait);
    settings.set_paper_size(&size);

    let operation = webkit2gtk::PrintOperation::new(view);
    operation.set_page_setup(&setup);
    operation.set_print_settings(&settings);

    // 打印完成或失败前保持 operation 存活；两个信号只取先到的一个。
    let state = Rc::new(RefCell::new(Some((done, operation.clone()))));
    let on_finished = state.clone();
    operation.connect_finished(move |_| {
        if let Some((done, _)) = on_finished.borrow_mut().take() {
            let _ = done.send(Ok(()));
        }
    });
    let on_failed = state;
    operation.connect_failed(move |_, error| {
        if let Some((done, _)) = on_failed.borrow_mut().take() {
            let _ = done.send(Err(format!("打印失败：{error}")));
        }
    });
    operation.print();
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

    #[test]
    fn document_url_puts_the_id_in_the_host() {
        // 每份文档一个源：文档之间不能读到彼此的 localStorage、Cookie 等。
        assert_eq!(document_url("abc"), "prtdoc://abc/");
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
