//! Linux：用 WebKitGTK 把 HTML 打印成 PDF。

use super::common::{
    blank_url, document_response, send_once, window_label, DocumentStore, PaperMm, RenderCleanup,
    RenderLimiter, MAX_CONCURRENT_RENDERS, RENDER_TIMEOUT, SCHEME,
};
use crate::paths::Dirs;
use prt_core::HtmlPage;
use std::cell::RefCell;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Builder, Manager, WebviewUrl, WebviewWindowBuilder, Wry};
use tokio::sync::oneshot;
use webkit2gtk::{
    AuthenticationRequestExt, CookieManagerExt, FileChooserRequestExt, PermissionRequestExt,
    PrintOperationExt, SettingsExt, UserContentManagerExt, WebViewExt, WebsiteDataManagerExt,
};

/// 某个文档的地址。
pub fn document_url(id: &str) -> String {
    format!("{SCHEME}://{id}/")
}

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
                let dir = app.state::<Dirs>().cache.join("render-webview");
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
    let settings = WebViewExt::settings(view).ok_or("渲染窗口加固失败：拿不到 WebView 设置")?;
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

    #[test]
    fn document_url_puts_the_id_in_the_host() {
        // 每份文档一个源：文档之间不能读到彼此的 localStorage、Cookie 等。
        assert_eq!(document_url("abc"), "prtdoc://abc/");
    }
}
