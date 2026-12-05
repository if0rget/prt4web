//! Windows：用 WebView2 的 `PrintToPdf` 把 HTML 打印成 PDF。

use super::common::{
    blank_url, document_response, send_once, window_label, DocumentStore, PaperMm, RenderCleanup,
    RenderLimiter, MAX_CONCURRENT_RENDERS, RENDER_TIMEOUT, SCHEME,
};
use crate::paths::Dirs;
use ::windows::core::{Interface, BOOL, HSTRING, PWSTR};
use ::windows::Win32::System::Com::IStream;
use prt_core::HtmlPage;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::webview::{NewWindowResponse, PlatformWebview};
use tauri::{
    http, AppHandle, Builder, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry,
};
use tokio::sync::{mpsc, oneshot};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    BasicAuthenticationRequestedEventHandler, ClientCertificateRequestedEventHandler,
    DownloadStartingEventHandler, ExecuteScriptCompletedHandler,
    LaunchingExternalUriSchemeEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, PermissionRequestedEventHandler, PrintToPdfCompletedHandler,
    ScriptDialogOpeningEventHandler, WebResourceRequestedEventHandler,
};

/// 某个文档在网页视图里的地址。WebView2 不支持自定义协议名，wry 把 `prtdoc://<id>/`
/// 改写成 `http://prtdoc.<id>/` 交给网页视图，请求到达协议处理函数前再改回 `prtdoc://<id>/`。
/// 每份文档的主机名不同，因此各自是一个源。
pub fn document_url(id: &str) -> String {
    format!("http://{SCHEME}.{id}/")
}

/// 渲染共享的状态：待渲染文档、并发名额和渲染窗口的浏览数据目录。
struct RenderState {
    docs: Arc<DocumentStore>,
    limiter: RenderLimiter,
    web_data_dir: OnceLock<Result<PathBuf, String>>,
}

impl RenderState {
    /// 渲染窗口专用的浏览数据目录（与设置、授权窗口分开，因此是单独的一组 WebView2 进程）。
    /// 首次使用时清空上次运行留下的数据。
    fn web_data_dir(&self, app: &AppHandle) -> Result<PathBuf, String> {
        self.web_data_dir
            .get_or_init(|| {
                let dir = app.state::<Dirs>().cache.join("render");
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
            sandboxed_document_response(&docs, ctx.webview_label(), &request)
        })
}

/// [`document_response`] 再加一条沙箱 CSP（只在 Windows 上）：沙箱化的文档（及其所有子框架）里
/// window.print() 被浏览器忽略（没有 allow-modals），表单不能提交（没有 allow-forms），也不能弹窗。
fn sandboxed_document_response(
    docs: &DocumentStore,
    webview_label: &str,
    request: &http::Request<Vec<u8>>,
) -> http::Response<Vec<u8>> {
    let mut response = document_response(docs, webview_label, request);
    if response.status().is_success() {
        response.headers_mut().append(
            http::header::CONTENT_SECURITY_POLICY,
            http::HeaderValue::from_static(DOCUMENT_SANDBOX),
        );
    }
    response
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

/// 文档响应额外带的 CSP（与 `DOCUMENT_CSP` 同时生效）。`allow-same-origin` 让文档保留自己的源
/// （localStorage 等照常可用），`allow-scripts` 让脚本运行；没有列出的能力（对话框和打印、表单、
/// 弹窗、跳转顶层页面、下载等）都被禁止，并且子框架继承这些限制。
const DOCUMENT_SANDBOX: &str = "sandbox allow-scripts allow-same-origin";

/// 渲染窗口里导航的进展（由 WebView2 的事件送出，在异步一侧判断）。
enum NavEvent {
    /// 一次没有被拦下的导航开始了。
    Started { id: u64, uri: String },
    /// 一次导航结束；失败时带 WebView2 的错误码。
    Completed { id: u64, result: Result<(), i32> },
}

/// 在不可见的渲染窗口里加载文档，再用 WebView2 的 `PrintToPdf` 输出到临时 PDF 文件。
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
    // 窗口建好后才记下配置名：只有用过的配置才需要删除。
    let created_profile = Arc::new(OnceLock::<[u8; 16]>::new());
    let close_app = app.clone();
    let close_label = label.clone();
    let close_profile = created_profile.clone();
    let _cleanup = RenderCleanup::new(docs.clone(), id.clone(), temp_dir.clone(), move || {
        close_render_window(&close_app, &close_label);
        if let Some(profile) = close_profile.get() {
            remove_profile_later(close_app, *profile);
        }
    });
    let profile = id_bytes(&id)?;

    std::fs::create_dir(&temp_dir).map_err(|e| format!("创建渲染临时目录失败：{e}"))?;
    let output = temp_dir.join("out.pdf");

    let doc_url = document_url(&id);
    let nav_url = doc_url.clone();
    let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(blank_url()))
        .title("prt4web 渲染")
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .data_directory(web_data_dir.to_path_buf())
        // 每次渲染一个单独的 WebView2 配置（profile），并开无痕模式：同时进行的渲染之间也不共享
        // Cookie、缓存和存储。配置目录在渲染结束后删除（见 remove_profile_later）。
        .incognito(true)
        .profile_identifier(profile)
        .devtools(false)
        // 顶层页面只能停留在自己的文档上（另外只允许加载文档前的检查页）。
        .on_navigation(move |url| url.as_str() == nav_url || url.as_str() == CHECK_PAGE_URL)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false)
        .build()
        .map_err(|e| format!("创建渲染窗口失败：{e}"))?;
    let _ = created_profile.set(profile);

    // 1. 加固，登记导航事件；再登记一段空脚本，借它的编号知道窗口里已有哪些注入脚本。
    let (nav_tx, mut nav_rx) = mpsc::unbounded_channel::<NavEvent>();
    let allowed_document = doc_url.clone();
    let last_script = on_webview(&window, move |webview, webview2, reply| {
        harden(webview2)?;
        block_other_documents(webview, webview2, allowed_document)?;
        watch_navigation(webview2, nav_tx)?;
        add_marker_script(webview2, reply)
    })
    .await?;

    // 2. 撤掉 Tauri 和 wry 注入的全部脚本（`__TAURI_INTERNALS__`、`window.ipc` 等），
    //    换上我们自己的 `window.print`，在检查页上确认这两点都已生效，才加载文档。
    let last_script = parse_script_id(&last_script)?;
    on_webview(&window, move |_, webview2, reply| {
        remove_scripts(webview2, last_script)?;
        add_script(webview2, DISABLE_PRINT_SCRIPT, reply)
    })
    .await?;
    on_webview(&window, move |_, webview2, reply| {
        navigate(webview2, CHECK_PAGE_URL)?;
        send_once(&reply, Ok(()));
        Ok(())
    })
    .await?;
    wait_for_load(&mut nav_rx, CHECK_PAGE_URL).await?;
    let globals = on_webview(&window, |_, webview2, reply| {
        execute_script(webview2, INJECTED_GLOBALS_CHECK, reply)
    })
    .await?;
    if globals != INJECTED_GLOBALS_ABSENT {
        return Err(format!(
            "渲染窗口加固失败：检查页上仍有 Tauri 接口或原生的 window.print（{globals}）"
        ));
    }

    // 3. 加载文档。
    let navigate_url = doc_url.clone();
    on_webview(&window, move |_, webview2, reply| {
        navigate(webview2, &navigate_url)?;
        send_once(&reply, Ok(()));
        Ok(())
    })
    .await?;
    wait_for_load(&mut nav_rx, &doc_url).await?;

    // 4. 打印。
    let paper = PaperMm::from_page(page);
    let output_path = output.clone();
    on_webview(&window, move |webview, webview2, reply| {
        print_to_pdf(webview, webview2, paper, &output_path, reply)
    })
    .await?;

    std::fs::read(&output).map_err(|e| format!("读取生成的 PDF 失败：{e}"))
}

/// 等文档 `uri` 的导航结束：成功返回 `Ok`，失败（含被拦下）返回错误。
async fn wait_for_load(
    events: &mut mpsc::UnboundedReceiver<NavEvent>,
    uri: &str,
) -> Result<(), String> {
    let mut doc_nav = None;
    loop {
        match events.recv().await {
            None => return Err("渲染窗口在文档加载完成前被关闭".to_string()),
            Some(NavEvent::Started { id, uri: started }) => {
                if doc_nav.is_none() && started == uri {
                    doc_nav = Some(id);
                }
            }
            Some(NavEvent::Completed { id, result }) => {
                if doc_nav == Some(id) {
                    return result
                        .map_err(|status| format!("加载文档失败（WebView2 错误 {status}）"));
                }
            }
        }
    }
}

type Reply<T> = Arc<Mutex<Option<oneshot::Sender<Result<T, String>>>>>;

/// 在主线程上对渲染窗口的网页视图执行 `f`，等它通过 `reply` 送回结果。
/// `f` 自己返回错误时，这个错误就是结果。不在主线程上等待任何回调。
async fn on_webview<T, F>(window: &WebviewWindow, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&PlatformWebview, &ICoreWebView2, Reply<T>) -> Result<(), String> + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    let reply: Reply<T> = Arc::new(Mutex::new(Some(tx)));
    window
        .with_webview(move |webview| {
            let result =
                core_webview(&webview).and_then(|webview2| f(&webview, &webview2, reply.clone()));
            if let Err(e) = result {
                send_once(&reply, Err(e));
            }
        })
        .map_err(|e| format!("操作渲染窗口失败：{e}"))?;
    rx.await
        .map_err(|_| "渲染窗口在操作完成前被关闭".to_string())?
}

/// 文档 id（32 位十六进制）对应的 16 字节，用作 WebView2 配置名。
fn id_bytes(id: &str) -> Result<[u8; 16], String> {
    let mut bytes = [0u8; 16];
    if id.len() != 32 {
        return Err(format!("文档 id 格式不对：{id}"));
    }
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&id[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("文档 id 格式不对：{id}"))?;
    }
    Ok(bytes)
}

fn core_webview(webview: &PlatformWebview) -> Result<ICoreWebView2, String> {
    // SAFETY: 主线程上对有效 COM 对象的调用，参数都是有效的 HSTRING / COM 对象。
    unsafe { webview.controller().CoreWebView2() }.map_err(|e| format!("拿不到 ICoreWebView2：{e}"))
}

/// 关闭渲染窗口。
fn close_render_window(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    if let Err(e) = window.destroy() {
        eprintln!("关闭渲染窗口 {label} 失败：{e}");
    }
}

/// 删除一次渲染用过的 WebView2 配置目录（每个约 0.8 MB）。WebView2 的浏览器进程在退出前一直占着
/// 用过的配置目录（实测：渲染窗口关闭后，只要还有别的渲染在进行，目录就删不掉），所以在后台
/// 按递增的间隔重试，最长 [`PROFILE_REMOVAL_GIVE_UP`]；仍删不掉的留给下次启动后首次渲染前的整体清空。
fn remove_profile_later(app: AppHandle, profile: [u8; 16]) {
    tauri::async_runtime::spawn(async move {
        let mut delay = Duration::from_millis(500);
        let mut waited = Duration::ZERO;
        loop {
            tokio::time::sleep(delay).await;
            waited += delay;
            match app.remove_profile(profile).await {
                Ok(()) => return,
                Err(e) if waited >= PROFILE_REMOVAL_GIVE_UP => {
                    eprintln!("删除渲染用的 WebView2 配置失败：{e}");
                    return;
                }
                Err(_) => delay = (delay * 2).min(Duration::from_secs(15)),
            }
        }
    });
}

/// 删除渲染用的 WebView2 配置时最多重试多久。
const PROFILE_REMOVAL_GIVE_UP: Duration = Duration::from_secs(600);

fn hr(what: &str) -> impl Fn(::windows::core::Error) -> String + '_ {
    move |e| format!("渲染窗口加固失败：{what}：{e}")
}

/// 事件处理函数里拒绝/取消失败时记一笔（事件处理函数本身没有别的办法报告）。
fn log_failure(what: &str, result: ::windows::core::Result<()>) {
    if let Err(e) = result {
        eprintln!("渲染窗口：{what} 失败：{e}");
    }
}

/// 不让文档弹出任何界面、申请任何权限、下载、打开外部程序、出声或给宿主发消息。
/// 任何一项设置不成功都返回错误，调用方不应继续加载文档。
fn harden(webview: &ICoreWebView2) -> Result<(), String> {
    let mut token = 0i64;
    // SAFETY: 所有调用都在主线程上，作用于有效的 COM 对象；事件处理函数由 webview2-com 包装成 COM 对象。
    unsafe {
        let settings = webview.Settings().map_err(hr("Settings"))?;
        // alert / confirm / prompt / beforeunload：不显示默认对话框，改为触发 ScriptDialogOpening；
        // 下面的处理函数不调用 Accept，等于按“取消”答复。
        settings
            .SetAreDefaultScriptDialogsEnabled(false)
            .map_err(hr("AreDefaultScriptDialogsEnabled"))?;
        // 页面脚本不能用 window.chrome.webview.postMessage 给宿主发消息（Tauri 的 IPC 也走这里）。
        settings
            .SetIsWebMessageEnabled(false)
            .map_err(hr("IsWebMessageEnabled"))?;
        settings
            .SetAreHostObjectsAllowed(false)
            .map_err(hr("AreHostObjectsAllowed"))?;
        settings
            .SetAreDevToolsEnabled(false)
            .map_err(hr("AreDevToolsEnabled"))?;
        settings
            .SetAreDefaultContextMenusEnabled(false)
            .map_err(hr("AreDefaultContextMenusEnabled"))?;
        settings
            .SetIsZoomControlEnabled(false)
            .map_err(hr("IsZoomControlEnabled"))?;
        settings
            .SetIsStatusBarEnabled(false)
            .map_err(hr("IsStatusBarEnabled"))?;
        let settings3: ICoreWebView2Settings3 = settings.cast().map_err(hr("Settings3"))?;
        settings3
            .SetAreBrowserAcceleratorKeysEnabled(false)
            .map_err(hr("AreBrowserAcceleratorKeysEnabled"))?;
        let settings4: ICoreWebView2Settings4 = settings.cast().map_err(hr("Settings4"))?;
        settings4
            .SetIsPasswordAutosaveEnabled(false)
            .map_err(hr("IsPasswordAutosaveEnabled"))?;
        settings4
            .SetIsGeneralAutofillEnabled(false)
            .map_err(hr("IsGeneralAutofillEnabled"))?;

        webview
            .add_ScriptDialogOpening(
                &ScriptDialogOpeningEventHandler::create(Box::new(|_, _| Ok(()))),
                &mut token,
            )
            .map_err(hr("ScriptDialogOpening"))?;
        // 摄像头、麦克风、定位、通知、剪贴板等：一律拒绝。
        webview
            .add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        log_failure(
                            "拒绝权限请求",
                            args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY),
                        );
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("PermissionRequested"))?;
        let webview4: ICoreWebView2_4 = webview.cast().map_err(hr("ICoreWebView2_4"))?;
        webview4
            .add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        log_failure("取消下载", args.SetCancel(true));
                        log_failure("取消下载", args.SetHandled(true));
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("DownloadStarting"))?;
        // 网站要求客户端证书：取消，不弹选择框，也不用系统里的证书。
        let webview5: ICoreWebView2_5 = webview.cast().map_err(hr("ICoreWebView2_5"))?;
        webview5
            .add_ClientCertificateRequested(
                &ClientCertificateRequestedEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        log_failure("取消客户端证书请求", args.SetCancel(true));
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("ClientCertificateRequested"))?;
        // 静音：文档里的音视频不出声。
        let webview8: ICoreWebView2_8 = webview.cast().map_err(hr("ICoreWebView2_8"))?;
        webview8.SetIsMuted(true).map_err(hr("IsMuted"))?;
        // HTTP 认证（子资源返回 401）：直接取消，不弹登录框。
        let webview10: ICoreWebView2_10 = webview.cast().map_err(hr("ICoreWebView2_10"))?;
        webview10
            .add_BasicAuthenticationRequested(
                &BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        log_failure("取消 HTTP 认证", args.SetCancel(true));
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("BasicAuthenticationRequested"))?;
        // mailto:、ms-settings: 等外部协议：不启动外部程序。
        let webview18: ICoreWebView2_18 = webview.cast().map_err(hr("ICoreWebView2_18"))?;
        webview18
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        log_failure("取消外部协议", args.SetCancel(true));
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("LaunchingExternalUriScheme"))?;
    }
    Ok(())
}

/// 只能加载 `allowed` 这一个文档：其他文档请求（包括被导航拦截取消、但 WebView2 已经开始
/// 发出的那次请求）在发往网络之前直接以 403 答复。`data:` 检查页不经过网络，不受影响。
/// 过滤器用 `ICoreWebView2_22` 登记、覆盖所有请求来源（wry 也这样做，以便覆盖子框架和 Shared Worker）；
/// 运行时不支持时渲染失败。子框架实际上先被 CSP `frame-src 'none'` 挡住，这里的子框架路径没有单独验证。
/// 403 响应在登记时就建好（建不成渲染失败）；处理函数里任何一步出错都按“拦下”处理。
fn block_other_documents(
    platform: &PlatformWebview,
    webview: &ICoreWebView2,
    allowed: String,
) -> Result<(), String> {
    let mut token = 0i64;
    // SAFETY: 主线程上对有效 COM 对象的调用；处理函数由 webview2-com 包装成 COM 对象。
    unsafe {
        let forbidden = platform
            .environment()
            .CreateWebResourceResponse(
                None::<&IStream>,
                403,
                &HSTRING::from("Forbidden"),
                &HSTRING::new(),
            )
            .map_err(hr("CreateWebResourceResponse"))?;
        let webview22: ICoreWebView2_22 = webview.cast().map_err(hr("ICoreWebView2_22"))?;
        webview22
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )
            .map_err(hr("AddWebResourceRequestedFilterWithRequestSourceKinds"))?;
        webview
            .add_WebResourceRequested(
                &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    // 只有确认是别的类型的请求、或者正是本文档时才放行；读不出来就拦下。
                    let allow = (|| -> ::windows::core::Result<bool> {
                        let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                        args.ResourceContext(&mut context)?;
                        if context != COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
                            return Ok(true);
                        }
                        let mut uri = PWSTR::null();
                        args.Request()?.Uri(&mut uri)?;
                        Ok(take_pwstr(uri) == allowed)
                    })()
                    .unwrap_or(false);
                    if !allow {
                        // 设置失败时只能记一笔；这类导航同时也被导航拦截取消。
                        log_failure("拦下文档请求", args.SetResponse(&forbidden));
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("WebResourceRequested"))?;
    }
    Ok(())
}

/// 把导航的开始（没有被拦下的）和结束送到 `events`。
fn watch_navigation(
    webview: &ICoreWebView2,
    events: mpsc::UnboundedSender<NavEvent>,
) -> Result<(), String> {
    let mut token = 0i64;
    let started = events.clone();
    // SAFETY: 主线程上对有效 COM 对象的调用，参数都是有效的 HSTRING / COM 对象。
    unsafe {
        webview
            .add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut cancel = BOOL::default();
                    args.Cancel(&mut cancel)?;
                    if cancel.as_bool() {
                        return Ok(());
                    }
                    let mut id = 0u64;
                    args.NavigationId(&mut id)?;
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    let uri = take_pwstr(uri);
                    let _ = started.send(NavEvent::Started { id, uri });
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("NavigationStarting"))?;
        webview
            .add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut id = 0u64;
                    args.NavigationId(&mut id)?;
                    let mut success = BOOL::default();
                    args.IsSuccess(&mut success)?;
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                    args.WebErrorStatus(&mut status)?;
                    let result = if success.as_bool() {
                        Ok(())
                    } else {
                        Err(status.0)
                    };
                    let _ = events.send(NavEvent::Completed { id, result });
                    Ok(())
                })),
                &mut token,
            )
            .map_err(hr("NavigationCompleted"))?;
    }
    Ok(())
}

/// 加载文档前的检查页（`<!doctype html><title>check</title>`）。注入脚本在它上面照常执行
/// （实测没撤掉时在它上面能看到 `__TAURI_INTERNALS__`），用它确认撤掉之后确实没有了。
const CHECK_PAGE_URL: &str =
    "data:text/html;charset=utf-8;base64,PCFkb2N0eXBlIGh0bWw+PHRpdGxlPmNoZWNrPC90aXRsZT4=";

/// 检查页面里有没有 Tauri / wry 注入的全局对象，以及 `window.print` 是不是我们换上的空函数。
const INJECTED_GLOBALS_CHECK: &str =
    "[typeof window.__TAURI_INTERNALS__, typeof window.__TAURI__, \
typeof window.ipc, typeof window.isTauri, String(window.print)].join(' ')";
/// 全部撤掉、`print` 已换掉时 [`INJECTED_GLOBALS_CHECK`] 的结果（`ExecuteScript` 返回 JSON）。
const INJECTED_GLOBALS_ABSENT: &str =
    "\"undefined undefined undefined undefined function print() { /* prt4web */ }\"";

/// 每个文档（含子框架的文档）创建时执行：把 `window.print` 换成不可改写、不可删除的空函数，
/// 页面脚本调用它时不会弹出 Chromium 的打印界面（PDF 由宿主用 PrintToPdf 生成）。
/// 子框架另有沙箱兜底（见 [`DOCUMENT_SANDBOX`]）。
const DISABLE_PRINT_SCRIPT: &str = "Object.defineProperty(window, 'print', { \
value: function print() { /* prt4web */ }, writable: false, configurable: false });";

/// 撤掉注入脚本时最多处理的编号；超过说明编号方式和观察到的不同，直接失败，不在主线程上长时间循环。
const MAX_SCRIPT_ID: u32 = 1000;

/// 登记一段空脚本，把它的编号送回。WebView2 给同一网页视图里登记的脚本按顺序编号（实测 "1"、"2"……），
/// 这段脚本之前的编号都是 Tauri 和 wry 创建窗口时注入的。
fn add_marker_script(webview: &ICoreWebView2, reply: Reply<String>) -> Result<(), String> {
    add_script_with_id(webview, "void 0", reply)
}

/// 登记一段文档创建脚本，登记完成后送回 `Ok(())`。
fn add_script(webview: &ICoreWebView2, js: &str, reply: Reply<()>) -> Result<(), String> {
    let (tx, rx) = oneshot::channel::<Result<String, String>>();
    let id_reply: Reply<String> = Arc::new(Mutex::new(Some(tx)));
    add_script_with_id(webview, js, id_reply)?;
    tauri::async_runtime::spawn(async move {
        let result = match rx.await {
            Ok(result) => result.map(|_| ()),
            Err(_) => Err("渲染窗口加固失败：登记脚本没有完成".to_string()),
        };
        send_once(&reply, result);
    });
    Ok(())
}

/// 登记一段文档创建脚本，把 WebView2 给它的编号送回。
fn add_script_with_id(
    webview: &ICoreWebView2,
    js: &str,
    reply: Reply<String>,
) -> Result<(), String> {
    let handler =
        AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |result, id| {
            send_once(
                &reply,
                result
                    .map(|()| id)
                    .map_err(|e| format!("渲染窗口加固失败：{e}")),
            );
            Ok(())
        }));
    // SAFETY: webview 和 handler 都是有效的 COM 对象，调用在主线程上。
    unsafe { webview.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(js), &handler) }
        .map_err(hr("AddScriptToExecuteOnDocumentCreated"))
}

/// 脚本编号应当是正整数；不是时说明 WebView2 的编号方式变了，不能按编号撤掉注入脚本。
fn parse_script_id(id: &str) -> Result<u32, String> {
    id.parse::<u32>()
        .ok()
        .filter(|n| (1..=MAX_SCRIPT_ID).contains(n))
        .ok_or_else(|| format!("渲染窗口加固失败：无法识别的脚本编号 {id:?}"))
}

/// 撤掉编号 1..=`last` 的全部文档创建脚本。
fn remove_scripts(webview: &ICoreWebView2, last: u32) -> Result<(), String> {
    for n in 1..=last {
        // SAFETY: 主线程上对有效 COM 对象的调用，参数都是有效的 HSTRING / COM 对象。
        unsafe { webview.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(n.to_string())) }
            .map_err(hr("RemoveScriptToExecuteOnDocumentCreated"))?;
    }
    Ok(())
}

fn navigate(webview: &ICoreWebView2, url: &str) -> Result<(), String> {
    // SAFETY: 主线程上对有效 COM 对象的调用，参数都是有效的 HSTRING / COM 对象。
    unsafe { webview.Navigate(&HSTRING::from(url)) }.map_err(|e| format!("导航到 {url} 失败：{e}"))
}

/// 在当前页面里执行脚本，送回 JSON 形式的结果。
fn execute_script(webview: &ICoreWebView2, js: &str, reply: Reply<String>) -> Result<(), String> {
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |result, json| {
        send_once(
            &reply,
            result
                .map(|()| json)
                .map_err(|e| format!("执行检查脚本失败：{e}")),
        );
        Ok(())
    }));
    // SAFETY: 主线程上对有效 COM 对象的调用，参数都是有效的 HSTRING / COM 对象。
    unsafe { webview.ExecuteScript(&HSTRING::from(js), &handler) }
        .map_err(|e| format!("执行检查脚本失败：{e}"))
}

/// 开始把当前页面打印成 PDF 写到 `output`，结果通过 `done` 送回。
fn print_to_pdf(
    webview: &PlatformWebview,
    webview2: &ICoreWebView2,
    paper: PaperMm,
    output: &Path,
    done: Reply<()>,
) -> Result<(), String> {
    let settings = print_settings(webview, paper)?;
    let webview7: ICoreWebView2_7 = webview2
        .cast()
        .map_err(|e| format!("当前 WebView2 不支持 PrintToPdf：{e}"))?;
    let handler = PrintToPdfCompletedHandler::create(Box::new(move |result, ok| {
        let result = match result {
            Err(e) => Err(format!("打印失败：{e}")),
            Ok(()) if !ok => Err("打印失败：PrintToPdf 没有成功".to_string()),
            Ok(()) => Ok(()),
        };
        send_once(&done, result);
        Ok(())
    }));
    let path = HSTRING::from(output.as_os_str());
    // SAFETY: 主线程上对有效 COM 对象的调用，参数都是有效的 HSTRING / COM 对象。
    unsafe { webview7.PrintToPdf(&path, &settings, &handler) }
        .map_err(|e| format!("开始打印失败：{e}"))
}

/// mm → 英寸。
fn inches(mm: f64) -> f64 {
    mm / 25.4
}

/// `PrintToPdf` 的设置：纸张宽高和四边距（英寸）、纵向、打印背景、无页眉页脚、缩放 1.0。
fn print_settings(
    webview: &PlatformWebview,
    paper: PaperMm,
) -> Result<ICoreWebView2PrintSettings, String> {
    let err =
        |what: &'static str| move |e: ::windows::core::Error| format!("打印设置 {what} 失败：{e}");
    // SAFETY: 主线程上对有效 COM 对象的调用，参数都是有效的 HSTRING / COM 对象。
    unsafe {
        let env6: ICoreWebView2Environment6 = webview
            .environment()
            .cast()
            .map_err(err("ICoreWebView2Environment6"))?;
        let settings = env6
            .CreatePrintSettings()
            .map_err(err("CreatePrintSettings"))?;
        settings
            .SetOrientation(COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT)
            .map_err(err("Orientation"))?;
        settings
            .SetPageWidth(inches(paper.width))
            .map_err(err("PageWidth"))?;
        settings
            .SetPageHeight(inches(paper.height))
            .map_err(err("PageHeight"))?;
        let margin = inches(paper.margin);
        settings.SetMarginTop(margin).map_err(err("MarginTop"))?;
        settings
            .SetMarginBottom(margin)
            .map_err(err("MarginBottom"))?;
        settings.SetMarginLeft(margin).map_err(err("MarginLeft"))?;
        settings
            .SetMarginRight(margin)
            .map_err(err("MarginRight"))?;
        settings
            .SetShouldPrintBackgrounds(true)
            .map_err(err("ShouldPrintBackgrounds"))?;
        settings
            .SetShouldPrintHeaderAndFooter(false)
            .map_err(err("ShouldPrintHeaderAndFooter"))?;
        settings
            .SetShouldPrintSelectionOnly(false)
            .map_err(err("ShouldPrintSelectionOnly"))?;
        settings.SetScaleFactor(1.0).map_err(err("ScaleFactor"))?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_url_puts_the_id_in_the_host() {
        // wry 把 `prtdoc://<id>/` 改写成这个地址；每份文档的主机名不同，各自是一个源。
        assert_eq!(document_url("abc"), "http://prtdoc.abc/");
    }

    #[test]
    fn id_bytes_parses_the_document_id() {
        let docs = DocumentStore::default();
        let id = docs.insert("<p>doc</p>");
        let bytes = id_bytes(&id).unwrap();
        let back: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(back, id);
        assert!(id_bytes("abc").is_err());
        assert!(id_bytes(&"zz".repeat(16)).is_err());
    }

    #[test]
    fn script_ids_must_be_positive_integers() {
        assert_eq!(parse_script_id("12"), Ok(12));
        assert!(parse_script_id("0").is_err());
        assert_eq!(parse_script_id("1000"), Ok(1000));
        assert!(parse_script_id("1001").is_err());
        assert!(parse_script_id("").is_err());
        assert!(parse_script_id("{8E0F2B8B-0000}").is_err());
    }

    #[test]
    fn document_response_adds_the_sandbox_policy() {
        use super::super::common::DOCUMENT_CSP;
        assert_eq!(DOCUMENT_SANDBOX, "sandbox allow-scripts allow-same-origin");
        let docs = DocumentStore::default();
        let id = docs.insert("<p>doc</p>");
        let get = |uri: String| http::Request::builder().uri(uri).body(Vec::new()).unwrap();
        let ok = sandboxed_document_response(
            &docs,
            &window_label(&id),
            &get(format!("{SCHEME}://{id}/")),
        );
        assert_eq!(ok.status(), http::StatusCode::OK);
        let csp: Vec<_> = ok
            .headers()
            .get_all(http::header::CONTENT_SECURITY_POLICY)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(csp, [DOCUMENT_CSP, DOCUMENT_SANDBOX]);
        let missing =
            sandboxed_document_response(&docs, "settings", &get(format!("{SCHEME}://{id}/")));
        assert_eq!(missing.status(), http::StatusCode::NOT_FOUND);
        assert!(missing
            .headers()
            .get(http::header::CONTENT_SECURITY_POLICY)
            .is_none());
    }

    #[test]
    fn millimetres_convert_to_inches() {
        assert!((inches(25.4) - 1.0).abs() < 1e-12);
        assert!((inches(100.0) - 3.937_007_874).abs() < 1e-9);
    }
}
